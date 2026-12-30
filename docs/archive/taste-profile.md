# Author Taste Profile — Phase 3 specification

Status: **design only.** Decided 2026-12-06. No part of this is built in Phase 1.
Binding additions to `SPEC.md` §2.2, §4 Layer 3, and §6 Phase 3. Implementation questions route
through `docs/DECISIONS.md`; the storage conventions follow `docs/PROPOSAL.md` §2 (STRICT tables,
integer ms, BLOBs with length CHECKs).

## 1. What the profile is

A profile is a small, human-readable set of **claims about how this author writes**, derived from
Layer 3 lineage nodes, plus rules the author writes by hand. It is not a summary of the manuscript and
it is not a chat log. Its only consumers are:

1. the Main Writing Agent's context (positive traits + Author Rules), and
2. the Layer 3 extractor (negative constraints, so it stops re-deriving what the author rejected).

The profile is **never** an input to Layer 1 or Layer 2, and never a reason to delete anything.

## 2. Structured traits

A trait is one prose sentence plus the evidence that produced it. Evidence is a list of `lineage_id`s
and `tx` ranges — pointers into history, never copies of it.

| state | meaning | in Main Agent context | sent to Layer 3 |
|---|---|---|---|
| `active` | inferred and currently trusted | yes | nothing |
| `pinned` | the author has ratified it; inference may not silently retire it | yes, first | nothing |
| `muted` | the author rejects it | **no** | **yes, as a negative constraint** |

- A **muted** trait is the interesting case: it is excluded from the Main Agent's context *and*
  passed to the Layer 3 worker as an explicit "do not conclude this" instruction. Muting is therefore
  self-correcting — the extractor stops regenerating what the author has already refused.
- Muting is not deletion. The row stays, with `muted_ms` set; unmuting clears it. Every trait keeps
  its `evidence_json` forever, so "why does the app think this about me?" is always answerable.
- **Manual Author Rules** are a separate kind: author-written, never inferred, never auto-retired,
  ordered by `priority`. They outrank inferred traits and are trivially editable
  ("never use the word 'suddenly'", "third person only", "no em-dashes").
- Cap: at most 40 active+pinned inferred traits and 40 rules in the assembled context; overflow drops
  the oldest `active` traits first, `pinned` and rules last. Truncation is counted and shown
  (`omitted N`), never silent.

## 3. Non-destructive watermark resets

A reset is a **timestamp watermark**, not a delete:

- `global_reset_at` — traits observed at or before this instant stop being active, everywhere.
- `doc_reset_at` — the same, scoped to one document.

The **effective profile** at any moment is a pure function:

```
effective(settings, traits, rules, now) =
    traits  where  observed_ms > reset_at(scope(trait))
            and state != 'muted'
    ranked by (state == 'pinned') desc, weight desc
  + rules where retired_ms is null or retired_ms > reset_at
```

Consequences that are the whole point of the design:

- Reset never touches `l1_events`, `l2_bursts`, `l3_lineage`, `am_changes`, or `nodes`. Smart Replay,
  Ghost View, and every per-paragraph lineage stay intact and still show the evidence the old traits
  cited.
- Reset is reversible in the only sense that matters: setting the watermark back re-activates the
  traits that still satisfy the predicate. Nothing is lost because nothing was destroyed.
- New traits observed after the watermark accumulate normally; the profile is empty-but-live, not
  disabled.
- `taste_profile` (the old single-blob table in PROPOSAL §2) is **superseded** by structured traits.
  It may keep existing as a versioned snapshot for cheap context assembly, but the traits are the
  source of truth and any snapshot must be rebuildable from them.

## 4. Per-document scoping

Each document has a scope, held on `docs` (`taste_scope`):

| `taste_scope` | assembly reads | effect |
|---|---|---|
| `global` | global traits + rules, then document overrides | default; a book and its essays share a voice |
| `document_only` | document traits + rules only | an experiment, or a voice the author does not want leaking |
| `excluded` | nothing | this document contributes no traits and receives no profile; extraction is skipped |

`excluded` is also the privacy valve: a document sent under it produces no Layer 3 output at all, so
nothing about it can reach the profile. It must be settable before the first keystroke and revocable.

## 5. Schema (Phase 3 migration — not Phase 1)

```sql
-- Phase 3 only. docs already accepts these in one ALTER (see §7).
ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global'
  CHECK (taste_scope IN ('global','document_only','excluded'));
ALTER TABLE docs ADD COLUMN taste_reset_at INTEGER;          -- doc_reset_at; NULL = never reset

CREATE TABLE taste_settings (                                 -- exactly one global row + one per document
  scope        TEXT NOT NULL CHECK (scope IN ('global','document')),
  doc_id       TEXT REFERENCES docs(doc_id),
  reset_at_ms  INTEGER,                                       -- global_reset_at / doc_reset_at
  updated_ms   INTEGER NOT NULL,
  PRIMARY KEY (scope, doc_id),
  CHECK ((scope = 'document') = (doc_id IS NOT NULL))
) STRICT;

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
```

Notes:
- `muted` is a *state*, not a filter value on `evidence_json`: muting must survive re-extraction.
- Nothing here has a foreign key to `l3_lineage` that cascades. Deleting lineage would orphan traits,
  so lineage is never deleted — same rule as Layer 1.
- `taste_traits.observed_ms` is the only field watermarks compare against. Do not compare `tx`.

## 6. Context assembly (pure, testable, no clock)

```ts
composeTasteContext(settings, traits, rules, scopeOfDoc, nowMs) ->
  { positive: string[],      // pinned, then active (by weight), then rules by priority
    negative: string[],      // muted statements, as "do not conclude: ..."
    omitted: number }
```

- `nowMs` is a parameter. No `Date.now()` inside; the function is pure and fuzzed.
- `negative` is passed **only** to the Layer 3 extractor prompt. The Main Agent never receives muted
  traits in any form — not as a caveat, not as "avoid".
- **Invariant test:** for any trait set, `composeTasteContext` is monotone in resets —
  raising a watermark can only shrink `positive`, and muting a trait can only move it from `positive`
  to `negative`, never lose the `evidence_json` behind it.

## 7. What Phase 1 must guarantee (and nothing more)

Phase 1 builds the instrumented editor, the SQLCipher store, silent BIP39/NIP-06 keys, L1 events and
anchors. It does **not** build `taste_traits`, `taste_settings`, `author_rules`, any taste UI, or any
extraction.

The single forward-compatibility requirement is on the `docs` table from `docs/PROPOSAL.md` §2:

```sql
CREATE TABLE docs (
  doc_id     TEXT PRIMARY KEY CHECK (length(doc_id) = 32),
  title      TEXT NOT NULL DEFAULT '',
  created_ms INTEGER NOT NULL
) STRICT;
```

It must stay **ALTER-able** by the Phase 3 migration above. That means:

1. no `WITHOUT ROWID` on `docs` (ADD COLUMN still works, but the rowid assumption is worth avoiding);
2. no view or trigger on `docs` that would need rewriting when the columns appear;
3. a Phase 1 test that applies `0001_init.sql`, then a throwaway
   `ALTER TABLE docs ADD COLUMN taste_scope TEXT NOT NULL DEFAULT 'global'`,
   then asserts an existing row reads `'global'` — proving the future migration will not need a table
   rebuild. Keep it as `store::docs_accepts_taste_columns_future_migration`.

That test is the whole Phase 1 obligation to Phase 3. Nothing else about taste enters Phase 1.

## 8. Exit criteria when Phase 3 is actually built

- `npm test` — `composeTasteContext` unit tests (priority order, overflow honesty, purity), plus the
  monotone-under-reset invariant fuzz.
- `cargo test` — `taste::reset_is_watermark_not_delete`: after a global reset, `l1_events`,
  `l2_bursts` and `l3_lineage` row counts are unchanged and Ghost View still resolves the evidence.
- `taste::muted_excluded_from_context_and_sent_to_extractor` — one assertion on the assembled context,
  one on the extractor payload.
- `taste::scope_excluded_blocks_extraction` — an `excluded` document produces no `l3_jobs` row.
- A migration test: `0001` → `0003` on a populated database loses no rows and needs no table rebuild.
