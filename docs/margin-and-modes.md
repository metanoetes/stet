# Margin proposals and AI modes — Phase 4 specification

> **Superseded for Active Mode — 2026-12-20.** `docs/ACTIVE_MODE.md` is now the binding spec for
> recipe order, profiles, the 3-card budget, 90 s cooldown, post-dismissal mute, and the other three
> runner guardrails. This file is historical context for the old document-centric implementation.

Status: **design only.** Decided 2026-12-06. Nothing here is built in Phase 1.
Companions: `docs/DECISIONS.md` (rulings), `docs/taste-profile.md` (Phase 3), `docs/PROPOSAL.md` §2
(the `proposals` DDL this depends on).

Three gaps are closed here, because leaving them undefined forces a Phase 4 implementer to invent
semantics under time pressure: **Modify**, **staleness**, and **Active-mode cooldowns**.

---

## 1. Lineage links are Phase 1, not Phase 4 (recorded here because Ghost View depends on both)

Press `Enter` and one paragraph becomes two; press `Backspace` at a paragraph start and two become one.
This is constant prose editing, not an edge case. If the split/merge lineage is not written at edit
time, Ghost View shows nothing for one half of every split paragraph — which silently breaks the
product's central claim.

The storage already exists, so this is a wiring obligation and a test obligation, not a migration:

| where | column | meaning |
|---|---|---|
| `nodes` (SQLite) | `parent_id` | the paragraph this one was split from, or moved from on a cut/paste |
| `nodes` | `end_kind` = `'merged'` + `merged_into` + `end_tx` | this paragraph was absorbed into another |
| `nodes` | `end_kind` = `'deleted'` + `end_tx` | this paragraph was destroyed |
| Automerge doc | `Anchor.parent` | same relation, carried with the document |
| Automerge doc | `Anchor.end = { kind, into }` | same, and authoritative once written |

Phase 1 requirements (enforced by S4's tests, not by intention):

1. A split writes `born='split'`, `parent_id=<source>` and a fresh witness cursor **in the same
   Automerge change as the edit** — one change, not two.
2. Backspace-join writes `end_kind='merged'`, `merged_into=<survivor>`, `end_tx` in that same change.
3. A whole-paragraph delete writes `end_kind='deleted'`. It must never be recorded as a merge: the
   index API cannot see tombstones, so a deleted paragraph's witness resolves onto its neighbour and
   *looks* like a merge. The verdict is written at edit time and is authoritative from then on.
4. A lineage walk — `node → parent_id`, `node → merged_into`, repeated — from any paragraph resolves
   to the set of paragraphs that carry its text now. Ghost View is exactly this walk plus the Layer 3
   nodes that reference it, and it must be non-empty for **both** halves of a split paragraph.
5. A cut/paste inside the session mints `born='move', parent_id=<cut source>`; a paste from another
   app mints a fresh node (decision #11).

---

## 2. Modify — semantics

`Modify` exists in the spec next to `modified_ai_suggestion`, so it needs a definition. The rule:
**the author edits the proposal, never the document.**

A proposal card has three editable surfaces, and only one of them touches text:

| action | what the human does | what lands in the document |
|---|---|---|
| **Accept** | nothing | `proposed_text`, verbatim |
| **Modify** | edits the proposal text inside the card, then applies | `final_text` — the author's edited version |
| **Dismiss** | nothing | nothing |

On `Modify`:

- `resolution = 'modified'`; `final_text` is required, must differ from `proposed_text`, and is what
  the single applied change inserts (SQLite already enforces this pair of CHECKs).
- The applied change is **authored by the human** and carries the `ai` mark (value = the proposal id) plus
  the `ai_modified` mark (value `"1"`) on the same span. Two scalar marks, not one object: measured on
  Automerge 3.5.0, a non-scalar mark value is rejected at runtime with `Invalid mark value`. Invariant 1
  is untouched: no agent actor ever writes.
- `accepted_change_hash` points at the human's change, so provenance is "the author accepted AI text
  and then rewrote this much of it."
- Two diffs are worth keeping, and both come from data already stored: `before_text → proposed_text`
  (what the model wanted) and `proposed_text → final_text` (what the author corrected). The second is
  the **highest-weight Layer 3 signal in the whole system** (SPEC §4: weight human edits *to* AI
  proposals highest) — it is the only place the author's taste is stated by negation against a
  concrete alternative. Do not collapse the two diffs into one.
- `Dismiss` and `Modify` are both evidence; `Dismiss` is `ai_rejection` (negative), `Modify` is
  `modified_ai_suggestion` (positive, high weight).

## 3. Staleness — the race that corrupts text

LLM calls are slow and the human keeps typing. A proposal computed at time *T* can be wrong by the
time the author clicks Accept, and accepting a stale diff scrambles the paragraph.

A proposal is stored with `base_heads` — the Automerge heads at compute time. It is **stale** when
either condition holds:

1. current document heads ≠ `base_heads` (anything changed anywhere, including the other peer), or
2. the text of the anchored `node_id` is no longer the `before_text` the proposal was computed
   against — heads can match while the paragraph itself was split, merged or moved.

Rules:

- A stale proposal **cannot** be accepted or modified. The card shows a visible "stale" state with
  one action: *recompute*. Refusing silently or accepting anyway are both wrong.
- **Do not auto-rebase.** Rebasing applies a diff computed against old text to new text, which is how
  an acceptance inserts the wrong sentence into the wrong paragraph. Recompute instead — a new
  proposal with fresh `base_heads`.
- The staleness check and the apply must happen **inside the same Automerge change callback**, with
  no `await` between the check and the write. Otherwise the check is a TOCTOU decoration.
- Staleness is computed, not stored: `resolution IS NULL AND (heads differ OR node text differs)`.
  If a Phase 4 implementation wants to record when it was first noticed, that is an `ALTER TABLE
  proposals ADD COLUMN stale_ms INTEGER` — the table is ALTER-able by design, like `docs`.

## 4. Modes, and the cooldowns that make Active mode tolerable

- **Summoned (default):** silent background logging; the AI acts only when invoked on a selection or
  a paragraph, or through a comment.
- **Active:** may originate a proposal in the margin *only* when Layer 2 reports a friction trigger,
  and still strictly margin-only — it never touches the document.

Active mode fails as a feature if it nags. A writer stuck on one sentence generates a 3–5 s burst
boundary every few seconds, so a naive trigger fires repeatedly on the same paragraph while the author
is already working on it. Cooldowns are therefore part of the feature, not tuning:

| rule | default | purpose |
|---|---|---|
| per-node cooldown | 20 min | a nudge on a paragraph buys that paragraph 20 minutes of quiet |
| per-document nudge budget | 6 / hour | a hard ceiling per document regardless of nodes |
| one dismissal = node quiet | rest of session | the clearest signal possible: the author does not want help here |
| two dismissals = document quiet | rest of session | stop before the feature becomes an adversary |
| every nudge names its trigger | always | the card shows the friction event (`node_id`, burst id, what fired) and how to turn Active off |

- Cooldown state is **in-memory** in Phase 4 (a reload resets it) and must never enter the CRDT.
  Persisting it later is an additive change to local SQLite.
- A nudge's dismissal writes an `ai_rejection` L1/L3 event, which is what feeds the negative
  constraints in `docs/taste-profile.md` §2. Nagging and the taste profile are the same feedback
  loop viewed from two ends.
- Active mode is per-document and revocable mid-session; flipping it off never deletes anything
  already in the margin.

## 5. Exit criteria when Phase 4 is built

- `proposals::accept_refuses_stale_heads` — doc changed after compute → Accept errors, document text
  unchanged, card shows stale.
- `proposals::accept_refuses_moved_node` — heads unchanged is impossible in practice, but simulate it:
  the node's text differs from `before_text` → refuse.
- `proposals::modify_records_both_diffs` — `final_text` differs from `proposed_text`, both diffs are
  derivable, the applied change is human-authored, the `ai` mark says `modified: true`.
- `proposals::check_and_apply_are_one_change` — no change can be inserted between the staleness check
  and the write (assert change count and heads).
- `modes::cooldown_per_node_and_budget` — 3 friction bursts on one node in 60 s produce exactly one
  nudge; the 7th nudge attempt in an hour on one document produces none.
- `modes::two_dismissals_silence_the_document` — the session-level rule, asserted.
- `lineage::ghost_view_survives_split_and_merge` — split a paragraph, merge it back, delete one half:
  the lineage walk resolves at every step and Ghost View is non-empty for both halves (this test
  belongs to Phase 1's S4, listed here because it is the reason the lineage exists).
