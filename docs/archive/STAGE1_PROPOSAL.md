# Stage 1 Proposal — v8 graph core, `stet-mcp`, and the DSH head foundation

**Status:** approved 2026-12-22 and implemented; see `docs/STATUS.md` for the measured gate,
landed files and remaining cutover gaps. This document remains the design record.

Inspected on 2026-12-22 at `main` / `ca5156f`: `SPEC.md`, `docs/PROPOSAL.md`,
`docs/CORE_SCHEMA.md` (through schema v7), `docs/STATUS.md`, `docs/WP3_HOST_PORT.md`,
`crates/stet-vault/src/store/*`, the sidecar/host files, and the installed DSH bundle/API
documentation. The checkout is schema **v7** (`SCHEMA_VERSION = 7`), has no `stet-mcp` crate and
no `field`, `sim`, or `p2p` Rust modules. The uncommitted Essay work in
`packages/dsh-plugin-stet` is out of scope and will not be touched by the Stage 1 edits.

---

## 1. Cutover

The v8 graph is the only write path after the migration.

1. One transaction converts a v7 file to v8. It first renames the old graph/canonical tables to
   `v7_*`, then builds v8 tables and copies the old graph into them. Old rows are retained as an
   encrypted archive; nothing is silently pruned, rewritten, or deleted.
2. `nodes`, `arrows`, and `arrow_witnesses` are the only mutable graph tables. `live_projections`
   is the only mutable text scratchpad. There is no write to both the v7 and v8 graph.
3. `posts`, `post_nodes`, `post_edges`, `edge_votes`, and `edge_walks` cease to be read/write
   tables. `STET_METHODS` loses the old graph mutations; the v7 `stet_search` / `stet_walk` /
   `stet_context` shapes are served by one read-only adapter (see §5), not by a second store.
4. The v7 operational ledgers (`post_changes`, `post_snapshots`, `pulse_batches`, `bursts`,
   `taste_*`, `lineage_nodes`, `margin_cards`, `scaffold_runs`) remain in the encrypted file but
   their foreign keys follow the renamed `v7_*` tables. **They are archives in Stage 1, not
   write targets.** Stage 2 reattaches the biometric/lineage ledgers to v8 ids. Stage 1 therefore
   temporarily disables the v7-only Active Mode, semantic-lineage, margin-card and taste write
   surfaces; leaving those writers live over archived posts would create the forbidden second
   graph. This is the main scope cut and is called out for approval.
5. `docs/STATUS.md` will be updated after the Stage 1 gate, not before.

### Fixed vocabulary

- `AuthorRole`: `human | human_accepted_ai | bot | proxy_sim`
- `NodeKind`: `turn_user | turn_assistant | block | span | tool_run | snapshot | trace_gloss | meme | motif`
- `Visibility`: `public | staged | obfuscated | vault_only`
- `ArrowRole`: `causal | structural | compilation | associative | preference`
- Core types (18): `replies_to`, `forks_from`, `merges` (causal); `contains`, `span_of`,
  `member_of` (structural); `compiles_from`, `interprets`, `distills` (compilation);
  `tagged_with`, `aliases`, `supports`, `contradicts`, `synthesizes`, `abstracts`, `supersedes`
  (associative); `prefers`, `rejects` (preference). Open predicates are namespaced
  (`prefix:name`) and valid **only** under `associative`.

---

## 2. v8 schema

All regular tables are `STRICT`. Times are Unix epoch milliseconds. `amount` and `created_at`
checks below are intentionally stricter than the v7 checks. Immutability triggers are part of the
schema, not merely a convention.

### 2.1 DDL

```sql
CREATE TABLE actors (
  pubkey        TEXT PRIMARY KEY CHECK (length(pubkey) = 64 AND pubkey NOT GLOB '*[^0-9a-f]*'),
  author_role   TEXT NOT NULL CHECK (author_role IN ('human','human_accepted_ai','bot','proxy_sim')),
  key_origin    TEXT NOT NULL CHECK (key_origin IN ('root_secp256k1','derived_child','legacy_hash')),
  operator_key  TEXT REFERENCES actors(pubkey) ON DELETE RESTRICT,
  display_name  TEXT,
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK (key_origin <> 'root_secp256k1' OR (author_role = 'human' AND operator_key IS NULL)),
  CHECK (key_origin <> 'derived_child' OR operator_key IS NOT NULL)
) STRICT;
CREATE INDEX idx_actors_operator ON actors(operator_key, author_role);

CREATE TABLE live_projections (
  doc_id     TEXT NOT NULL CHECK (length(doc_id) > 0),
  block_id   TEXT NOT NULL CHECK (length(block_id) > 0),
  kind       TEXT NOT NULL CHECK (kind IN ('paragraph','heading','code')),
  content    TEXT NOT NULL,
  head_hash  TEXT NOT NULL,
  updated_at INTEGER NOT NULL CHECK (updated_at >= 0),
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
  created_at    INTEGER NOT NULL CHECK (created_at >= 0),
  CHECK ((span_start IS NULL) = (span_end IS NULL)),
  CHECK (span_start IS NULL OR (span_start >= 0 AND span_end > span_start)),
  CHECK (publish_after IS NULL OR publish_after >= created_at)
) STRICT;
CREATE INDEX idx_nodes_parent ON nodes(parent_id, created_at);
CREATE INDEX idx_nodes_vis ON nodes(visibility, publish_after);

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
  arrow_id        TEXT NOT NULL REFERENCES arrows(id) ON DELETE RESTRICT,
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
  span_start, span_end, content, created_at ON nodes
BEGIN SELECT RAISE(ABORT, 'node content and provenance are immutable'); END;

CREATE TRIGGER nodes_no_delete BEFORE DELETE ON nodes
BEGIN SELECT RAISE(ABORT, 'nodes are immutable and never deleted'); END;

CREATE TRIGGER arrows_identity_immutable
BEFORE UPDATE OF id, source_id, target_id, role, type,
  author_pubkey, valid_from, created_at ON arrows
BEGIN SELECT RAISE(ABORT, 'arrow identity and provenance are immutable'); END;

CREATE TRIGGER arrows_no_delete BEFORE DELETE ON arrows
BEGIN SELECT RAISE(ABORT, 'arrows are retained as tombstones, never deleted'); END;

```

Notes on the DDL:

- The DDL's `status DEFAULT 'canon'` matches SPEC.md, but the writer never relies on it: it
  always writes the status explicitly from the authenticated actor role (human actions produce
  `canon`; bot/proxy proposals produce `proposed`). `arrow_witnesses` are not content and may
  change `survived` when a witnessed relation is pruned; they are not immutable snapshots.
- `nodes` blocks updates to the authorship/content columns but permits the four visibility states,
  `publish_after`, and derived UI metadata to change. `arrows` similarly permits status, votes,
  weight, hit counters, validity end, and metadata, while freezing identity/provenance. This is
  required for staging, unpublishing, canonization, pruning and supersession.
- `arrows.source_id` / `target_id` deliberately have no FK: either may name a node **or an
  arrow**. The writer validates both endpoints in the same transaction. A pointer to nothing is
  rejected, and because nodes/arrows never delete, an existing pointer cannot dangle.
- `nodes_fts` is a normal FTS5 table (not external-content, not tied to a rowid that VACUUM can
  renumber). Its `id` is the node id. It holds only nodes; a query must join `nodes` and run the
  effective visibility/admission gate before returning a row. `nodes_vec` is derived and may lag
  the node commit; an absent vector simply removes that route from a candidate's fusion.
- `nodes_vec` requires sqlite-vec to be loaded before `setup_schema`/verify, just as FTS5 is
  checked before opening. This is a hard open failure, not a silent degradation. No external
  extension download happens at open time.
- A root human actor (secp256k1) is added after the migration copy. All old actors keep their
  legacy key hash; new writes use the root/derived keys. Legacy actors are not silently renamed
  to the new root. `legacy_hash` actors for bots retain their old `operator_key` relation.

### 2.2 Head identity

v7 permits a multi-head Automerge frontier. A singular `head_hash` cannot be chosen by taking one
array element without losing data. The proposed invariant is:

```text
heads      = sorted, de-duplicated Automerge head hashes (lowercase 64-hex strings)
head_hash  = SHA-256( UTF-8( heads.join("\n") + "\n" ) ) as 64 lowercase hex
# no changes / no heads: head_hash = "" and heads = []
```

`meta_json.heads` retains the actual frontier for every migrated/changed node; `head_hash` is the
stable digest used for staleness (`tx_id` remains the write-staleness anchor for the active
projection). One-head documents are a special case of this rule. If a single Automerge head hash
must be used verbatim instead, that is a small schema-level change and should be raised before
implementation.

### 2.3 v7 → v8 migration

The migration is a Rust transaction driver (`store::migration`). It runs only against
`PRAGMA user_version = 7` after the existing v1→v7 chain; it is never applied to a fresh database.
`PRAGMA foreign_keys` is turned off before the transaction, then `PRAGMA foreign_key_check` is
run before `COMMIT` and the connection returns to `foreign_keys=ON`. Any failure rolls back at
v7.

The driver reads every `post_changes` frontier, computes `heads`/`head_hash` with the one function
used by the runtime, and fills this temporary table before the copy SQL:

```sql
CREATE TEMP TABLE _v7_heads (
  post_id    TEXT PRIMARY KEY,
  tx_id      INTEGER,
  head_hash  TEXT NOT NULL,
  heads_json TEXT NOT NULL,
  changed_at INTEGER NOT NULL
) WITHOUT ROWID;
```

`heads_json` is the sorted/deduplicated JSON array; `tx_id` and `changed_at` are from the latest
change (or `NULL`/post time for a post that has no change). The SQL below is the exact copy
logic; the implementation applies the already-listed v8 DDL from §2.1 at the marked point.

```sql
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

-- The old graph is retained in the same encrypted database as a read-only archive.
ALTER TABLE actors     RENAME TO v7_actors;
ALTER TABLE posts      RENAME TO v7_posts;
ALTER TABLE post_nodes RENAME TO v7_post_nodes;
ALTER TABLE post_edges RENAME TO v7_post_edges;
ALTER TABLE edge_votes RENAME TO v7_edge_votes;
ALTER TABLE edge_walks RENAME TO v7_edge_walks;
DROP TABLE post_nodes_fts;             -- derived v7 index; rebuildable from v7_post_nodes

-- [create the v8 tables, indexes and triggers from §2.1 here]

-- Old actors: 32-byte BLOB -> lowercase hex TEXT; preserve the v7 hash as legacy_hash.
INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at)
SELECT lower(hex(pubkey)),
       CASE kind WHEN 'human' THEN 'human' ELSE 'bot' END,
       'legacy_hash',
       CASE WHEN parent_pubkey IS NULL THEN NULL ELSE lower(hex(parent_pubkey)) END,
       label,
       created_at
FROM v7_actors;

-- One immutable node per v7 post. The old current projection is flattened losslessly into the
-- content, and is also retained as structured block metadata.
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
           'blocks', COALESCE((
             SELECT json_group_array(json_object(
               'node_id', pn.node_id, 'ordinal', pn.ordinal, 'kind', pn.kind,
               'text', pn.text, 'attribution', json(pn.attribution_json), 'tx_id', pn.tx_id)
               ORDER BY pn.ordinal)
             FROM v7_post_nodes pn WHERE pn.post_id = p.post_id), json('[]'))
         )
       ),
       p.created_at
FROM v7_posts p
JOIN v7_actors a ON a.pubkey = p.author_pubkey
LEFT JOIN _v7_heads h ON h.post_id = p.post_id;

-- post_nodes is a scratchpad in v8; every current v7 block becomes a live projection.
INSERT INTO live_projections(doc_id, block_id, kind, content, head_hash, updated_at)
SELECT pn.post_id, pn.node_id,
       CASE pn.kind WHEN 'heading' THEN 'heading' ELSE 'paragraph' END,
       pn.text, h.head_hash, h.changed_at
FROM v7_post_nodes pn
JOIN _v7_heads h ON h.post_id = pn.post_id
JOIN nodes n ON n.id = pn.post_id;

-- Edge taxonomy map. The old direction is retained except for next/starts between turns, where
-- it is reversed to the canonical child -> parent replies_to direction. A reversed next that
-- duplicates an existing answers edge is omitted (the answers row is the canonical one).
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

-- A pruned v7 post has no v8 visibility value. Its causal link becomes the pruned, negative
-- arrow. ui_state is also set for the UI and for the root case, where there is no parent link.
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

-- Proposed v7 edges have no witness at v8 admission until accepted. Canon and pruned history
-- become one witness per originally asserting node, bucketed by UTC day.
INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at)
SELECT a.source_id, a.id,
       CASE WHEN a.status = 'canon' THEN 1 ELSE 0 END,
       strftime('%Y-%m-%d', a.created_at / 1000, 'unixepoch'),
       a.created_at
FROM arrows a
WHERE a.status IN ('canon','pruned')
  AND EXISTS (SELECT 1 FROM nodes n WHERE n.id = a.source_id);

INSERT INTO nodes_fts(id, content) SELECT id, content FROM nodes;

PRAGMA user_version = 8;
PRAGMA foreign_key_check;              -- driver fails and rolls back if any row is returned
COMMIT;
PRAGMA foreign_keys = ON;
```

Decisions embedded in the migration that need a quick confirmation:

- **non-vault visibility becomes `staged`, never `public`.** `publish_after` is `NULL` (no
  retroactive auto-promotion). This avoids accidentally treating a v7 exportable post as a
  P2P-publishable one. The human can flip it later.
- `visibility='pruned'` is represented by the canonical `replies_to` Arrow from the pruned node
  to its parent, with `status='pruned', weight=-1.0`. `meta_json.ui_state='pruned'` is retained
  as the UI and root-node fallback (`ui_state` is not a privacy gate). A root old-pruned post
  has no causal edge to rewrite, so the metadata fallback is the only representation available
  without inventing a tombstone node.
- `votes` is the net old `edge_votes` sum. `walk_total` is the old clickthrough count. The seed
  weight is `1 + 0.05*votes + 0.02*walks` (floor `0.01`); pruned is exactly `-1.0`.
  `canon_hits` and `ghost_hits` start at `0` because v7 has no recurrence data. All old raw
  counts and the old edge type stay in `meta_json.legacy`. The field recomputes weights later.
- Unknown old edge types become `associative:legacy:unmapped`; `echoes` / `depends_on` become
  `associative:legacy:echoes` / `legacy:depends_on`. The original string is in metadata.
- `nodes_fts` and `nodes_vec` are populated after the copy. FTS is synchronous in the migration;
  vectors are filled by the background embed worker after the DB is open (or during an explicit
  rebuild). No embedding/LLM call is in the migration transaction or write queue.
- `post_tool_events` and `dpo_pairs` are empty v8 ledgers at migration; v7 had no
  lossless equivalent (the old `margin_cards`/taste rows remain archived).

The migration gate will assert the source and destination counts, `user_version`, foreign keys,
all enum/role/type mappings, the pruned branch, the vault-only subtree, every old `post_changes`
heads array (as `meta_json.heads`), and the exact encrypted restart reload.

---

## 3. Rust boundaries

```text
crates/stet-vault/src/
  lib.rs                    pub mod burst, field, lineage, sim, p2p, store
  store/
    mod.rs                  public store surface; visibility gate re-export
    schema.rs               SCHEMA_VERSION=8, V8_DDL, verify_schema, version checks
    migration.rs            v7→v8 driver; archive copy SQL; counts/integrity checks
    model.rs                v8 DTOs/enums + old shapes only where a read adapter needs them
    identity.rs             root seed/phrase, secp256k1 keys, derived children, signing
    actors.rs               actor/provenance reads and root/child creation
    nodes.rs                node insert, node immutability, span/lifecycle invariants
    arrows.rs               taxonomy/cycle/endpoint/status checks, votes/weights, supersession
    projections.rs          live_projections read/write, settle → immutable node(s)
    witness.rs              per-node witnesses, session-day spread counters
    visibility.rs           recursive privacy inheritance, staged→public, prune/admission
    fts.rs                  nodes_fts sync/rebuild
    vec.rs                  384-d sqlite-vec index, explicit insert/delete/rebuild, KNN
    tool_events.rs          post_tool_events
    dpo.rs                  dpo_pairs
    vault.rs                Vault facade over the one writer and reader actor
    queries.rs/writer.rs    v7 machinery reworked around nodes/doc ids; one writer channel
    legacy_dsh.rs           thin read-only adapter for old stet_search/stet_walk/context steps
  field/
    mod.rs                  search_field/walk_arrows orchestration and public DTOs
    candidates.rs           three entry routes (BM25, vector, meme/tag)
    rrf.rs                  pure RRF fusion + confidence + abstention
    ppr.rs                  pure weighted Personalized PageRank
    context.rs              stable causal prefix + fenced tail assembly
    subgraph.rs             local per-node subgraph reconstruction
    embed.rs                EmbeddingProvider + local 384-d model binding / test embedder
  burst/                    existing pure L2 analyzer, unchanged by Stage 1
  lineage/                  existing pure L3 parsers/analysis; reattached to v8 ids in Stage 2
  sim/mod.rs                Stage 3 boundary trait; inert in Stage 1
  p2p/mod.rs                Stage 4 sync trait boundary; inert, no network in Stage 1

crates/stet-mcp/
  Cargo.toml               separate binary; no rusqlite/SQLCipher dependency
  src/main.rs              stdio transport lifecycle; stdout is protocol only
  src/server.rs            MCP initialize / tools/list / tools/call, error mapping
  src/tools.rs             the nine tool definitions + JSON schemas
  src/ipc.rs               thin client for the local vault socket; no vault/key ownership
  src/result.rs            bounded Node/Arrow/provenance DTOs; never leaks raw meta or L0
  tests/stdio.rs           real subprocess handshake + tool calls against a temp daemon
```

Some boundaries that matter more than the file count:

- **`field` never opens SQLite.** It consumes a read snapshot of typed `FieldGraph` rows returned
  by `store::field_view` and runs ranked fusion/PPR in pure Rust. SQLite’s FTS/KNN candidate
  queries remain in `store::{fts,vec}` behind a port. This makes RRF/PPR deterministic and unit-
  testable without a database or model.
- **`store` is the single writer.** All v8 writes go through the existing dedicated writer channel
  and `DurableAck` after commit. The only synchronous additions inside a node transaction are
  local SQLite index writes (FTS) and local signing. Vector generation is an out-of-transaction
  worker keyed by `nodes_vec` presence. A slow embedder/model can never delay `DurableAck`.
- **Key identity is not v7's SHA-256 convenience actor.** `ensure_root_identity` runs once on
  first open: 24-word BIP-39 phrase → seed → secp256k1 root (BIP-340 signing). The phrase is kept
  inside the SQLCipher file in a one-row internal identity table and has one explicit
  export/reveal method for Settings. No first-launch UI, OS Keychain call or log. Tests inject an
  ephemeral seed/key. Derived child keys use `HMAC-SHA256(root_seed, "stet/child/v1\0" ||
  operator || "\0" || role || "\0" || label || "\0" || smallest-unused-index)`; the index is not
  a secret and the actor's stored `operator_key` records the link. `root`/child/legacy provenance
  and signatures remain distinguishable on nodes, arrows and proposals.
- **Visibility is a store-level gate, not a UI filter.** `visibility.rs` computes the effective
  visibility closure from a node's own visibility plus `parent_id` and the causal/structural
  ancestry arrows. The closure deliberately ignores arrow status/validity for privacy: pruning
  or superseding can never turn a vault-only descendant public. The rank is
  `vault_only > obfuscated > staged > public`; all exports, FTS searches, PPR seeds, subgraph
  reads, MCP reads, proposal writes and LLM-dispatch reads call that one gate. `vault_only` never
  appears in any agent-facing DTO; query/errors do not reveal whether an id exists. Pruned nodes
  (`ui_state='pruned'` or pruned causal link) are excluded from agent retrieval but retained for
  the local UI stub. A failed gate query fails the whole read closed.
- **Bi-temporal PPR.** The active edge set at `as_of` is
  `valid_from <= as_of AND (valid_until IS NULL OR valid_until > as_of)`, `status <> 'pruned'`,
  `weight > 0`; a fresh query uses `as_of = now`. PPR treats each surviving arrow as an
  undirected weighted conductance (its canonical direction is kept for display/provenance; the
  new `walk_arrows` contract has no direction argument). `alpha=0.85`, deterministic power
  iteration from a uniform seed distribution, convergence/iteration cap, lexical tie-break.
  `min_score` is an absolute Personalized-PageRank mass floor. If no node passes, the result is
  empty and `abstained=true`; there is no BFS fallback and no injection.
- **RRF entry.** BM25 (`nodes_fts`, Porter+unicode61), 384-d cosine KNN (`nodes_vec`), and
  active meme-tag matches are three independent ranked lists. Fuse with `K=60` and weights
  BM25 `1.0`, vector `1.0`, meme `0.75`; `score` is the weighted reciprocal-rank sum normalized
  to `[0,1]` by the best possible active-route score. Raw per-route rank and similarity are
  returned. `min_score` is applied to this fused confidence (default `0.20`); no candidate over
  the floor yields an empty result with `abstained=true`. Scores are query-relative, like the
  current BM25 normalization.
- **Context fencing** stays in `field/context.rs`: deterministic causal prefix from root, then
  no more than one `<self_context visibility="...">` and `<slice_context ... trust="untrusted_peer">`
  tail. Content is escaped before embedding; slice text never feeds taste or personalization.
  Stage 1 implements and tests the library boundary; it does not auto-inject a prompt.
- `sim`, `p2p`, and the old Active Mode ledgers are deliberately not wired in Stage 1. Their
  modules start as documented boundary traits/stubs; they do not expose fake profiles or network
  behavior.

---

## 4. `stet-mcp`

`stet-mcp` is a new Rust binary in the workspace. Stdout carries MCP JSON-RPC only; diagnostics go
to stderr. It uses the installed DSH-compatible MCP SDK/transport; no DSH-private imports. On
every call it validates the MCP schema, then sends a whitelisted method over the local socket to
the one `stet-vaultd` process. It **never opens SQLCipher, never reads the key, never talks to the
internet**, and has no human-decision methods (Accept, visibility flips, canonize/prune, delete).

### 4.1 Common definitions

```json
{
  "$defs": {
    "nodeKind": {
      "enum": ["turn_user","turn_assistant","block","span","tool_run","snapshot",
               "trace_gloss","meme","motif"]
    },
    "arrowRole": {
      "enum": ["causal","structural","compilation","associative","preference"]
    },
    "arrowType": {
      "type": "string",
      "maxLength": 128,
      "pattern": "^(replies_to|forks_from|merges|contains|span_of|member_of|compiles_from|interprets|distills|tagged_with|aliases|supports|contradicts|synthesizes|abstracts|supersedes|prefers|rejects|[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*)$"
    },
    "node": {
      "type": "object",
      "required": ["id","kind","author_pubkey","author_role","content","visibility","created_at"],
      "properties": {
        "id": {"type":"string"},
        "kind": {"$ref":"#/$defs/nodeKind"},
        "author_pubkey": {"type":"string"},
        "author_role": {"enum":["human","human_accepted_ai","bot","proxy_sim"]},
        "parent_id": {"type":["string","null"]},
        "span_start": {"type":["integer","null"]},
        "span_end": {"type":["integer","null"]},
        "content": {"type":"string"},
        "visibility": {"enum":["public","staged","obfuscated"]},
        "publish_after": {"type":["integer","null"]},
        "created_at": {"type":"integer"}
      }
    }
  }
}
```

The public DTO omits `meta_json`, keys, raw L0, and vault-only nodes. An arrow DTO exposes
`id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, author_pubkey,
status, valid_from, valid_until, created_at`; `meta_json` is returned as an allowlisted rationale
only, not as arbitrary internal metadata.

### 4.2 Tool input schemas

All top-level objects have `additionalProperties:false`.

```json
{
  "search_field": {
    "type":"object","required":["query"],"additionalProperties":false,
    "properties":{
      "query":{"type":"string","minLength":1,"maxLength":4096},
      "slice_id":{"type":"string","default":"solo"},
      "kinds":{"type":"array","minItems":1,"maxItems":9,"uniqueItems":true,
               "items":{"$ref":"#/$defs/nodeKind"}},
      "as_of":{"type":"integer","minimum":0},
      "min_score":{"type":"number","minimum":0,"maximum":1,"default":0.20},
      "limit":{"type":"integer","minimum":1,"maximum":100,"default":10}
    }
  },
  "walk_arrows": {
    "type":"object","required":["seed_ids"],"additionalProperties":false,
    "properties":{
      "seed_ids":{"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,
                  "items":{"type":"string","minLength":1}},
      "roles":{"type":"array","uniqueItems":true,"items":{"$ref":"#/$defs/arrowRole"}},
      "types":{"type":"array","maxItems":64,"uniqueItems":true,"items":{"$ref":"#/$defs/arrowType"}},
      "slice_id":{"type":"string","default":"solo"},
      "as_of":{"type":"integer","minimum":0},
      "min_score":{"type":"number","minimum":0,"maximum":1,"default":0.01},
      "limit":{"type":"integer","minimum":1,"maximum":100,"default":30}
    }
  },
  "get_node_subgraph": {
    "type":"object","required":["content_node_id"],"additionalProperties":false,
    "properties":{"content_node_id":{"type":"string","minLength":1}}
  },
  "replay_node_lineage": {
    "type":"object","required":["doc_id","block_id"],"additionalProperties":false,
    "properties":{"doc_id":{"type":"string","minLength":1},"block_id":{"type":"string","minLength":1}}
  },
  "get_recent_friction_events": {
    "type":"object","required":["doc_id"],"additionalProperties":false,
    "properties":{"doc_id":{"type":"string","minLength":1},
                  "limit":{"type":"integer","minimum":1,"maximum":100,"default":20}}
  },
  "get_taste_profile": {"type":"object","additionalProperties":false,"properties":{}},
  "get_cognitive_profile": {
    "type":"object","required":["scope"],"additionalProperties":false,
    "properties":{
      "scope":{"enum":["self","peer"]},
      "pubkey":{"type":"string","pattern":"^[0-9a-f]{64}$"}
    }
  },
  "propose_margin_card": {
    "type":"object","required":["node_id","target_block_id","anchor_tx_id","action","rationale","body"],
    "additionalProperties":false,
    "properties":{
      "node_id":{"type":"string","minLength":1},
      "target_block_id":{"type":"string","minLength":1},
      "anchor_tx_id":{"type":"integer","minimum":1},
      "action":{"enum":["COMMENT","INLINE_EDIT"]},
      "rationale":{"type":"string","minLength":1,"maxLength":2048},
      "body":{"type":"string","minLength":1,"maxLength":16384}
    }
  },
  "propose_arrow": {
    "type":"object","required":["source_id","target_id","role","type","rationale"],
    "additionalProperties":false,
    "properties":{
      "source_id":{"type":"string","minLength":1},
      "target_id":{"type":"string","minLength":1},
      "role":{"$ref":"#/$defs/arrowRole"},
      "type":{"$ref":"#/$defs/arrowType"},
      "rationale":{"type":"string","minLength":1,"maxLength":2048}
    }
  }
}
```

Semantics:

- `slice_id` in Stage 1 accepts only `"solo"` (or omitted). Other values fail
  `slice_unavailable`; they are never silently mapped to solo. `as_of` is inclusive at
  `valid_from` and exclusive at `valid_until`; node creation also obeys it.
- `search_field` returns `items:[{node, score, confidence, routes:{bm25:{rank,similarity}, vector:
  {rank,similarity}, meme:{rank,similarity}}}]`, plus `abstained`, `slice_id`, `as_of`, `limit`,
  and `floor`. Empty and below-floor are different states; `abstained:true` is explicit.
- `walk_arrows` returns `nodes` (same node DTO plus PPR score and seed distance when known),
  `arrows` followed, `paths` from a seed, and witness provenance
  `{content_node_id, arrow_id, session_day, survived}`. It returns `abstained:true` and an empty
  list when no seed survives or no mass clears the floor. Seeds that are missing/private are
  counted as dropped, never resolved to a different node.
- `get_node_subgraph` returns the node plus its directional incoming/outgoing arrows and all
  witnesses; it applies the same visibility/admission gate and refuses arrow-endpoints exposed
  only as unresolved ids.
- `propose_arrow` always writes `status='proposed'`, `weight=1.0`, via the local derived
  `bot` actor and cannot supply an author. It validates endpoints in `nodes ∪ arrows`, the strict
  role/type table, causal/structural/compilation acyclicity, and refuses `vault_only`. It cannot
  canonize, prune or supersede.
- `propose_margin_card` is proposal-only and stores no body change. `node_id` is the settled
  anchor, `target_block_id` is the live projection block, and `anchor_tx_id` must equal its
  current head's write anchor. A stale anchor returns `stale_anchor`. A bot/derived author is
  forced; `INLINE_EDIT.body` is the proposed replacement for the anchored block and never the
  block's new content.
- `get_cognitive_profile(scope='peer')` requires `pubkey`; `scope='self'` must omit it. Every
  claim that eventually returns must cite node/motif ids and metrics; no profile is returned
  before the Stage 3 profiler exists.
- Output is JSON text in MCP `content` plus structured content. Tool error results use
  `{code, message}` and no stack traces/vault detail.

### 4.3 Stage ownership

Stage 1 implements and exposes `search_field`, `walk_arrows`, `get_node_subgraph`, and
`propose_arrow`, plus the read-only legacy shape adapter. The remaining schemas are frozen here
but their tools stay unregistered until their owning stage has a green implementation test:
`propose_margin_card` / lineage replay (Stage 2), `get_recent_friction_events` (Stage 2),
`get_taste_profile` (Stage 2), `get_cognitive_profile` (Stage 3). This avoids returning empty
profiles that look like evidence. The server advertises capabilities only for tools it actually
registers.

### 4.4 Legacy tool compatibility

The old `stet_search`, `stet_walk`, and `stet_context` names are kept for the existing DSH
session prompts through one `store::legacy_dsh` read-only adapter. It exposes no writers and no
second SQL schema: it runs the new gated search/PPR/context functions and reshapes their results
into the old field names (`post_id` = node id, `node_id` from legacy metadata where it exists).
New tools are the contracts; the old names are removed after the Stage 1 gate and no new data
should depend on them.

---

## 5. `dsh-plugin-stet` bundle and IPC boundary

The existing package already has the right DSH shape: `package.json` has
`dsh.bundle.patch -> ./cordis.patch.yml`; `cordis.patch.yml` inserts the package id; `dsh.client`
is `platform: web`, `immediately: true`, with the layout/sidebar injections; `client.js` is the
registered Client factory; `index.js` exports `apply(ctx, config)`. This stays unchanged in
shape (package version/content aside).

### 5.1 Trust boundary

```text
Browser (DSH client)
   │  POST /api/stet, DSH authenticated web route, same-origin, JSON envelope
   ▼
dsh-plugin-stet Host (Node, apply(ctx))  ── owns no SQLCipher connection
   │  newline-delimited UDS JSON-RPC, same uid, socket 0600 inside 0700 vault dir
   ▼
stet-vaultd (Rust; the only Vault/key owner, existing single writer)
   ▲
   │  same socket, whitelisted read/propose methods only
stet-mcp (Rust stdio MCP; no key, no SQLite)
   ▲
   │  MCP stdio
DSH @deepseek-ai/dsh-mcp-client (serverName: stet)
```

- The socket is per vault at `<vaultPath dir>/vault.sock`, owner-only. The plugin Host, not the
  browser, resolves the vault/key path. No key or SQLCipher connection crosses into the browser.
- The plugin Host may ensure the daemon exists (advisory lock; no duplicate writer). `stet-mcp`
  only connects; if the daemon is absent its tool calls return `vault_unavailable` rather than
  directly opening the DB. A config-only DSH bundle can start the existing
  `@deepseek-ai/dsh-mcp-client` for zero-GUI use by running `stet-vaultd` as part of its own
  supervisor. The exact vendor config (`serverName: stet`, `transport: stdio`, explicit
  `command`, no secret in `args`) is configuration, not plugin code.
- IPC methods are grouped and checked twice: the Host route's `STET_METHODS` allowlist and the
  daemon's method table. Browser-callable methods are local human/UI operations and the safe
  read tools. Host-only methods (settlement, visibility changes, card decisions, model phase
  calls) are never callable through the browser allowlist. `stet-mcp` has its own hardcoded
  whitelist and cannot call any human-decision method.
- The daemon owns the one `Vault`. The browser-facing Host route continues to return the
  existing `{ok:true,value}` / `{ok:false,error}` envelope with `auth:'required'`; the v7
  Host methods are replaced by v8 names rather than left writing to archived posts.
- Local UI-only read methods (for example `fieldState`) may include `vault_only` content because
  they are the human's own view; every agent-facing method uses the gate. `state` is never the
  agent tool surface.

### 5.2 UI foundation and tools

- `dsh-plugin-stet` stops registering duplicate `ctx.tools` graph definitions once `stet-mcp` is
  configured. The agent path is the MCP `mcp__stet__*` tools; the GUI path is `/api/stet`.
  `ctx.llm` is not touched by a keystroke/edit write chain and is unused by Stage 1's core;
  `ctx.sessions` import, when retained, writes v8 `turn_user`/`turn_assistant` nodes and
  `causal.replies_to` arrows rather than v7 posts.
- The Reddit-shaped view is fed by a new `fieldState` Host read assembled from `nodes`, `arrows`,
  effective visibility and live projections. The client builds collapsible branches from causal
  children, shows merge pills for multi-parent `merges`, associative backlink flairs, pruned
  collapse stubs, and Reader Mode. The client does not derive privacy from what it happens to
  receive; the Host supplies only the appropriate local projection.
- The single active composer continues to mount CM6 + Automerge 3.5.0 + `@stet/pulse` only for
  the active projection. The existing vendored CM6/Automerge binding from `@stet/pulse` is
  reused; ids/enums/cursors remain `ImmutableString`, live blocks come from `live_projections`,
  and settlement mints immutable `nodes` with the `head_hash` rule in §2.2. Settled rows render
  as lightweight Markdown. Dismissal/Accept still cannot directly mutate human text: Accept
  creates a human-authored change; a bot proposal remains a card.
- No changes are made to `src/essay-*.js`, `host/essay-file.js`, or the outstanding essay test
  files; the new thread-view work is added around them.

---

## 6. Verification gate

No Stage 2 work starts until all of these are green and committed.

| Gate | Headless test (new unless noted) |
|---|---|
| v7→v8 migration | `crates/stet-vault/tests/v8_migration.rs`: real v7 fixture with all edge types, pruned/vault-only/canon/open/collapsed, multi-head changes, block projections, actor blob ids, votes/walks; then count/content/enum assertions, archive immutability, `user_version=8`, FK check |
| encrypted restart | reopen the migrated SQLCipher file with the same injected key after close; wrong/no key fails; all copied rows and `head_hash` values reload byte-for-byte |
| causal DAG | insert/reparent/canonize tests for `causal` `replies_to`/`forks_from`/`merges`, plus high-order arrows; cycle rejected even across arrows; associative cycles accepted |
| vault-only isolation | recursive inheritance through parent/causal/structural links, including after pruning/archiving; FTS cannot bypass it; `search_field`, `walk_arrows`, `get_node_subgraph`, `propose_*`, MCP output and LLM-facing context all omit it; errors do not enumerate it |
| RRF + sqlite-vec | real `sqlite-vec` extension on a temp DB + deterministic test 384-d embedder; three ranked routes, weighted RRF, exact top-k, route ranks, `as_of`/prune/weight filtering, `limit`; no vectors → BM25/meme still works |
| PPR + abstention | hand-computable weighted graph (damping, normalization, convergence, tie order), excluded negative/pruned/invalid-until edges, seed floors, empty result + `abstained:true`; no BFS fallback |
| write-chain non-blocking | a deliberately blocked/failing embedder cannot delay `DurableAck` or change the committed row; no model/network call in the node/arrow transaction; slow FTS/vec rebuild is a background path |
| identity | injected ephemeral seed creates exactly one root; BIP-39 export only through explicit method/file; derived child keys are deterministic, role/operator distinct; legacy hashes preserved; no OS Keychain prompt |
| `stet-mcp` | spawn binary over stdio: initialize, tools/list contains only registered Stage 1 tools, valid calls, schema rejection, no vault_only leak, no key/db access, daemon down → `vault_unavailable`; legacy read adapters |
| plugin head | bundle manifest/apply load without `tools` service; route auth/same-origin/envelope; Reddit tree/collapse/merge/backlink/pruned stub/Reader Mode; only one CM6 editor is mounted; ImmutableString anchors/head_hash round-trip; `live_projections` → settle → node |

Commands: `cargo test --workspace`, `cargo fmt --all -- --check`,
`cargo clippy -p stet-vault -p stet-mcp --all-targets -- -D warnings`,
`pnpm exec tsc --noEmit`, `pnpm -r test`, and the new Vitest files
(`pnpm exec vitest run`, with the UI pure model added to the Vitest include list). No claimed
visual/browser evidence will substitute for these checks.

---

## 7. Approval points

Please confirm or amend these choices before code:

1. Stage 1 freezes the v7-only Active Mode/lineage/margin/taste ledgers as archive; Stage 2
   reattaches them to v8 ids. (This is the least reversible cutover decision.)
2. `head_hash` is the canonical digest of the sorted Automerge heads, not an arbitrary single
   head; `meta_json.heads` keeps the lossless frontier.
3. Old non-vault nodes migrate to `staged` with no retroactive auto-publish; old pruned state uses
   a pruned causal arrow and `ui_state='pruned'` for the root fallback.
4. The per-route weights (`BM25 1.0 / vector 1.0 / meme 0.75`), RRF `K=60`, abstention floor
   `0.20`, and PPR `alpha=0.85` are initial constants, exercised by tests and easy to tune
   without schema changes.
