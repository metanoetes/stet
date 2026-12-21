# RUNNER — deterministic Active Mode recipes and guardrails

**Status:** partial WP4. `crates/stet-vault/src/lineage/{recipe,active,runner,manual_sweep}.rs` implement the
deterministic recipe predicates, model-output validation, and in-memory G1–G4 guardrail state
machine with scripted transports. The headless ACTIVE_MODE §6 test floor is covered (including the
scripted end-to-end gate), and margin cards now have a host API plus DSH Accept/Modify/Dismiss UI;
the host `llm` wrapper and single-flight orchestrator are wired to sidecar phase RPCs after
`ingestPulse`; a post-ingest stall recheck uses conservative host elapsed time. There is no
live-provider smoke test or L1 burst facts yet; semantic lineage classification is also wired for
high-friction bursts that now carry before/after edit metadata. The
persistent `margin_cards` store exists as schema v4 (see `docs/CORE_SCHEMA.md` §4.3) and the runner
has a seed/resolution bridge to it; `activeCommitDraft` persists validated proposals.

`docs/ACTIVE_MODE.md` remains the binding contract.

## Implemented

### Recipe gates (`lineage/recipe.rs`)

- `ActiveProfile`: `summoned` (no automatic recipes), `drafting` (protected flow: only
  `loop_breaker`/`stall_bridge`, and only for `high_friction` bursts), `revising` (all five).
- `Recipe::PRECEDENCE` is exactly `undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge`.
- `RecipeContext` packages the burst snapshot, current node text/tx, lineage, and explicit local
  facts (stall-at-end, edit since burst, dismissed previous card, etc.).
- `select_recipe(context, profile)` returns at most one recipe, the first eligible in precedence.

### Model reply validation (`lineage/active.rs`)

`parse_active_reply` accepts only the two §5 wire shapes (`NO_OP` or one `CARD`). It rejects unknown
actions/fields, missing reasons, empty body/rationale, more than two sentences, missing diff for an
inline edit, a diff on a comment, an unchanged `to`, blank lines in `to`, and non-array evidence.
`validate_active_card` also checks that the target is the arbitrated node, `diff.from` is the exact
current text, and every evidence lineage/burst id is attached to the post.

### Guardrail runner (`lineage/runner.rs`)

`ActiveModeRunner` holds claims, in-flight claims, cards and post mutes for the session. It exposes:

- `claim_automatic(context)` — G2 selection plus G4 budget/cooldown/mute checks before any model call;
  one winner per burst, one in-flight claim per post, and a consumed claim is never retried even after
  `NO_OP`/failure.
- `execute_claim(claim, transport, current)` — G1 gate, validation, optional draft, G3 rechecks, then
  in-memory proposed card.
- `run_automatic(context, transport, current)` — the normal convenience path; outcome is appended to
  `runner.history`.
- `ActiveModelTransport` — scripted boundary with separate `gate` and `draft` calls.
- Host-mediated async phase API: `prepare_automatic` / `prepare_manual` / `prepare_claim`,
  `complete_gate` (returns the validated gate `CardDraft` while keeping in-flight),
  `complete_draft`, and `abort_claim`; `profile` / `set_profile` do not reset mutes or claims.
  `execute_claim` delegates to these phases so the scripted and real paths share G1–G4.

G1: gate `NO_OP`, transport error, malformed reply, or invalid card ends the attempt; the draft
transport is never called.
G2: winner selection uses the recipe precedence; `InFlight` and `AlreadyClaimed` outcomes cover the
single in-flight/consumed claim rules.
G3: `(tx_id, target_text)` is compared before the gate, after a gate CARD, and before recording a
draft card. A mismatch is `StaleTx` and records no card.
G4: 3 unresolved cards, 90,000 ms cooldown from card creation, and a session post-wide mute after a
human dismissal; profile changes do not clear the mute.

### Manual whole-work sweep (`lineage/manual_sweep.rs`)

`ManualSweep` + `run_manual_sweep` walk ordered node contexts for an explicit
`whole_work_upgrade` request. `claim_manual`/`run_manual_candidate` skip profile gating and the
post-wide dismissal mute (the human explicitly asked), while still using the same claim, in-flight,
budget, cooldown, validation and stale checks. The sweep tracks processed `(post_id, node_id)` pairs,
creates at most one card per node and at most `WHOLE_WORK_CAP = 5` cards. On a full 3-card budget it
returns `BudgetPaused` with `next_index` at the blocked node; after cards are resolved, calling again
resumes from that index. `should_cancel` is checked before and after each node and returns
`Cancelled` with already-created card ids left in the runner.

### Persistent-card bridge (`lineage/runner.rs`)

- `observe_persistent_card(external_id, post_id, created_at_ms, unresolved)` seeds unresolved counts
  and the 90-second cooldown from stored rows. It is idempotent per external id and does not turn an
  old dismissed row into a current-session mute.
- `link_persistent_card(local_id, external_id)` attaches the stored `margin_cards.card_id` after a
  proposal is persisted. `card_draft(local_id)` exposes the validated `CardDraft` for that write.
- `mark_persistent_card_resolved(external_id, dismissed)` syncs a human Accept/Modify/Dismiss result
  back to the runner; dismissal adds the post-wide session mute.

The bridge is tested with a real in-memory `Vault`: 3 stored unresolved cards seed `OverBudget`;
stored dismissal syncs mute; a fresh session gets cooldown but not the old mute. The runner still
does not call `Vault::add_margin_card` automatically. The host exposes `state.cards` plus
`acceptMarginCard`/`dismissMarginCard`, the DSH client renders proposed cards and human review controls,
and the scripted host and jsdom tests cover the Accepted/Modified/Dismissed paths.

The scripted end-to-end gate (`crates/stet-vault/tests/wp4_gate.rs`) covers a stored synthetic L2
burst → parsed `abandoned_branch` lineage → `undo_fork` selection → gate/draft → one stored card,
plus a stale gate result dropped and a human-authored acceptance change with taste evidence.

## Scripted test coverage

`cargo test -p stet-vault --lib lineage::runner` covers gate-no-draft on NO_OP/error/malformed replies,
single-winner consumption/no retry, stale tx and text changes during gate/draft, budget/cooldown/mute
including a profile switch, and a 200-context lively Drafting run with no high-friction bursts producing
zero cards. The manual-sweep tests cover the budget pause/resume, 5-card cap, one-card-per-node and
cancel-after-first-card path. Phase tests cover stale drops before gate/after gate/after draft,
gate NO_OP/error/malformed no-draft, double-claim prevention, and abort keeping a consumed claim.
A Vault-backed bridge test covers seeding from stored cards, cooldown
and session-local mute. `lineage::recipe` covers the profile table, all-five precedence and a fire/no-fire case
for every recipe. `lineage::active` covers the output shape and context validation.

## Known gaps before the WP4 gate

- The manual sweep engine is implemented; the user-facing manual-summon control (and association
  with a document/burst list) is not wired to the DSH UI yet.
- The runner's claim/card ledger remains in memory with a seed/sync bridge to stored rows. Automatic
  proposal persistence and the host `llm` wrapper/orchestrator are wired through the sidecar phase
  RPCs and post-`ingestPulse` trigger; no live-provider smoke test exists yet.
- Host burst derivation is L0-only, so cut/loop trigger facts are not reachable from composer pulses
  yet. A stalled non-final node can now be rechecked once 20 s after storage. Live lineage
  classification is wired for high-friction bursts with the new before/after metadata.
- Reanalysis is wired through the Host startup/five-minute loop and the **Reanalyze my voice**
  control (policy-gated; unchanged content returns the existing immutable snapshot).
- Drafting adds the `high_friction` protected-flow gate; the binding doc does not give separate numeric
  "stricter" thresholds, so no invented values were added.
- `cut_check` uses a conservative aggregate proxy (`chars_deleted > big_delete_chars` and
  `chars_inserted == 0`) because the L2 snapshot does not retain per-delete ordering; "restored from
  cut" is an explicit context fact.
- `loop_breaker` convergence is a deterministic latest-length heuristic supplied by the caller; the
  full rewrite history is not reconstructed here.
- The voice_drift muted-trait predicate needs at least three lineage nodes, matching the "must NO_OP
  when fewer than three" clause.
