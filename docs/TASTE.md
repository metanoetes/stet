# TASTE — Author Taste Profile and full-corpus reanalysis

**Status:** binding for WP4. The deterministic foundation is implemented in
`crates/stet-vault/src/lineage/taste.rs`; schema v2 is specified in `docs/CORE_SCHEMA.md`.

## 1. What the profile is

The Author Taste Profile is a versioned, citation-backed description of how the author actually
writes. It is **not** just a record of corrections. Negative evidence (cuts, rejections, abandoned
branches) is one input; positive authored diction and explicit style direction are first-class.

There are four evidence streams:

1. **Explicit rules (`taste_rules`)** — the author's own directions: “short sentences”, “avoid em
   dashes”, “British spelling”, etc. Rules are pinned. Corpus statistics and model inference never
   rewrite or remove them; only the author toggles/text-edits them.
2. **Raw diction (`taste_evidence.kind = 'diction'`)** — terms, phrases, collocations and vocabulary
   the author uses. Raw evidence includes a bounded quote and node/tx citation, not only an LLM
   summary. Counts are evidence of usage, not automatic bans.
3. **Direct style choices (`kind = 'style'`)** — sentence length/rhythm, punctuation, sentence form,
   pronoun stance, contractions, lexical diversity, headings. Direct choices are measured from
   authored prose rather than inferred only from what was deleted.
4. **Revision/rejection/acceptance evidence** — `'revision'`, `'rejection'`, `'acceptance'`.
   Negative space stays useful, but an unmodified accepted AI sentence is weak provenance for the
   author's own diction; it must be labeled `origin = 'ai'` (or `human_adopted` only when actually
   adopted/modified). AI, quoted and imported text never becomes raw positive voice by default.

Evidence has a scope — `global`, `project` (the post board value), or `document` (post id) — and a
provenance class: `human`, `human_adopted`, `ai`, `quoted`, `imported`. Profile claims must be
traceable to evidence.

## 2. Deterministic full-corpus scan

`lineage::taste::analyze_taste` is pure: no model, network, clock, or random source. Given every
eligible node plus the active rules and evidence ledger it produces `stet.taste.profile.v1`:

- corpus counters and `sha256:<hex>` **corpus watermark** over the stable-sorted documents
  (`post_id, node_id, tx_id, kind, text, attribution_json`);
- raw diction: top non-stopword terms and repeated bigrams with count, document count, and first
  cited example (`post_id`, `node_id`, `tx_id`, quote);
- direct style: sentence count, mean/median words per sentence, short/long sentence ratios, question
  and exclamation ratios, contractions/first/second-person rates, lexical diversity, heading count,
  and punctuation rates per 1,000 words (em/en dash, semicolon, colon, ellipsis, parentheses,
  question/exclamation marks);
- `evidence_summary` counts by evidence kind + polarity;
- active explicit rules copied verbatim, sorted only for deterministic output.

`Vault::load_taste_corpus(scope, scope_ref)` is the scanner input. It returns **all current non-pruned
post nodes outside the recursive `vault_only` closure**, ordered by post/ordinal/node. `project`
matches `posts.board`; `document` matches one post id; `global` includes every board. Pruned bodies
remain negative evidence through their own evidence rows; they are not positive voice samples.

## 3. Routine reanalysis

Reanalysis is a whole-corpus operation, not just the last burst:

- on startup if the current corpus watermark differs from the latest snapshot;
- after enough new authored changes or an idle period;
- at a slow fixed cadence (for example daily);
- on explicit **Reanalyze my voice**.

Every pass scans the full eligible corpus. The model layer must not receive the whole corpus in one
prompt: deterministic scans cover every node, then a bounded representative/citation digest may be
used for optional model synthesis. Negative evidence stays in the ledger; a full pass derives a new
snapshot instead of erasing history.

Each `taste_snapshots` row is immutable and carries a snapshot id, scope, schema,
`algorithm_version`, corpus watermark, `profile_json`, and `created_at`. The `(scope, scope_ref,
corpus_watermark, algorithm_version)` tuple is unique, so repeating a pass with unchanged content is
idempotent. `latest_taste_snapshot(scope, scope_ref)` is the current profile.

**Implemented scheduling policy (WP4):** `lineage::reanalysis::decide_taste_reanalysis` is a pure,
clock-injected due check with defaults of 5 minutes (`min_interval_ms`) for a changed watermark and
24 hours (`max_age_ms`) for an unchanged-corpus re-check. A missing snapshot or a
schema/algorithm-version change is immediately due; `manual = true` selects the explicit reason.
`Vault::reanalyze_taste_if_due` computes the current watermark, applies the policy, runs the
full-corpus analyzer, stores a due snapshot, and returns `None` when not due. Because snapshots are
immutable by content identity, an unchanged daily/manual re-check returns the existing snapshot
instead of inserting a duplicate. The DSH host calls `reanalyzeTaste` shortly after startup and
every five minutes (unref'd timers, overlap-suppressed, disposed with the plugin effect). The
**Reanalyze my voice** header button calls the same method with `manual: true`.

## 4. Storage (schema v2–v4)

`taste_rules` stores explicit directions with author pubkey, scope, polarity, instruction, active
flag and timestamps. The store requires a stored human actor and validates scope/polarity.

`taste_evidence` is append-only. It stores a stable evidence id, kind, polarity, scope, subject,
arbitrary valid-JSON detail, optional post/node/tx citation, origin, and observation time. When a
citation is present all three of post/node/tx are required; the store verifies that the tx belongs to
the post, the node is in that post's current projection, and no `vault_only` ancestor applies.

`taste_snapshots` is immutable. Its schema/algorithm/watermark columns must agree with the parsed
`profile_json`.

Schema `user_version` is now **2**. A v1 vault is migrated in one transaction by adding the taste
tables and bumping the version; all WP2 core tables and rows are untouched. The migration and all
taste invariants are covered by `crates/stet-vault/tests/taste_store.rs`.

## 5. WP4 gate requirements still to come

This document specifies the taste input half. The semantic-lineage record/parser/storage slice is
specified in `docs/LINEAGE.md`. Still required for the full WP4 gate:

- semantic lineage model dispatch on high-friction bursts (the scripted `LineageModel` boundary and
  immutable storage exist; no automatic worker is wired yet);
- `voice_drift` comparison against effective scoped rules/tendencies;
- the four Active Mode runner guardrails and the recipe precedence;
- margin-card rows and the human Accept/Modify path;
- an end-to-end typing → L2 → L3 → taste → gated card plus stale-tx drop test.

Explicit rules can conflict with observed usage; the profile reports both. An inference never
deletes or silently inverts an explicit rule. The runtime guardrail wording is in
`docs/ACTIVE_MODE.md`.
