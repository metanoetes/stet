# ACTIVE_MODE — DSH-first recipes, profiles, and runner guardrails

**Status:** binding for WP3/WP4. Revised 2026-12-20. Supersedes the pre-core-first `docs/active-mode.md`
and the older cooldown wording in `docs/margin-and-modes.md`.

Active Mode lets Stet propose a margin card when deterministic Layer 2 signals show the writer is
stuck, looping, cutting, or drifting. It never writes a post body. Every model result is either
`NO_OP` or one margin card; the DSH plugin presents cards and only a human Accept/Modify can enter text
into the post.

**Implementation status (partial WP4):** the deterministic recipe predicates, §5 reply validation, and
in-memory G1–G4 guardrail runner are implemented in `crates/stet-vault/src/lineage/{recipe,active,runner}.rs`
(`docs/RUNNER.md`); schema v4 and `Vault::{add,list,count,resolve}_margin_card*` persist card rows
(`docs/CORE_SCHEMA.md` §4.3). The resumable manual sweep engine is in
`crates/stet-vault/src/lineage/manual_sweep.rs`. The DSH host `llm` wrapper and orchestrator are
wired to sidecar phase RPCs after `ingestPulse`; the margin-card UI and human resolution workflow
exist, and the header exposes the Summoned / Drafting / Revising profile selector. The host stall
recheck path is implemented, and the host lineage orchestrator classifies high-friction bursts. A
live-provider smoke test, L1 burst facts, and manual-summon wiring remain. This note does not relax
any rule below.

## 1. Invariants

1. **Margin only.** A card is a comment or an inline-edit proposal anchored to `target_node_id`. There
   is no automatic main-text write, no tool that appends text, and no agent-authored body change.
2. **Default to silence.** Every recipe has an explicit `NO_OP` predicate and outcome. Absence of
   adequate evidence, an unavailable cheap gate, malformed output, or uncertainty means `NO_OP`.
3. **Read the negative space first.** Do not re-propose abandoned wording or patterns previously
   dismissed. `ai_rejection`, pruned posts, pruned bot edges, and human edits to AI turns are evidence.
4. **Read the positive voice too.** Raw diction, direct style choices, and the author's explicit
   style rules are first-class evidence. A full-corpus pass rebuilds the profile on a routine basis;
   `docs/TASTE.md` is binding. Explicit rules are pinned and are never rewritten by inference.
5. **Private local context.** A `vault_only` post or any of its causal descendants never enters an
   Active Mode model call, card, or taste extraction. The refusal happens in the vault before payload
   construction, not in the UI.

## 2. Profiles

The canonical values are `summoned`, `drafting`, and `revising`. UI labels may add "Active —".

| Profile | Automatic recipes | Trigger level | Manual actions |
|---|---|---|---|
| **Summoned** (default) | none | never interrupts | Summon a turn; `whole_work_upgrade` |
| **Drafting** | `loop_breaker`, `stall_bridge` | protected-flow: the burst must be `high_friction = true` and meet the stricter recipe threshold | Summoned actions |
| **Revising** | all five | standard thresholds | Summoned actions |

The profile gates by **name**, in a table lookup in `stet-vault` before any prompt is built. A Drafting
session cannot reach `undo_fork`, `cut_check`, or `voice_drift` through prompt wording. Switching
Drafting → Revising takes effect on the next evaluation and never re-opens a muted post, changes a
cooldown, or retroactively scores an old burst.

## 3. Priority-ordered recipes

The automatic order is exact and binding:

```text
undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge
```

Each recipe is a deterministic local predicate plus a narrow instruction. The model may return
`NO_OP`; the runner will not skip the winner and try a lower recipe for the same burst.

| Recipe | Fires on local evidence | May propose | Must return `NO_OP` when |
|---|---|---|---|
| **`undo_fork`** | a lineage node on this post/node is `abandoned_branch`, its after-state is non-empty, and later edits on the same node exist | restore or merge the abandoned phrasing as one inline-edit card | a later `structural_cut` shows the branch was cut deliberately, or there is no differing abandoned text |
| **`cut_check`** | a single burst deleted **more than** `big_delete_chars` (default 20) and nothing was inserted after that delete | one comment: what the cut removed that a reader may still need | the paragraph itself was deleted, or the author has already restored from that cut (a later move/paste names the cut node as parent) |
| **`loop_breaker`** | `rewrite_count >= 3` on the same post/node in the trailing `rewrite_window_us` | one alternative structure for the sentence being rewritten, naming the loop | the rewrites are converging (each later version is strictly shorter and the newest is within 15% of the current text), or the rewrite count is below 3 |
| **`voice_drift`** | the last three lineage nodes on this post are `tone_shift` away from the profile, or a muted trait would predict the drift | one comment naming the drift with one quoted example | the effective profile is unreadable, the drift is toward a *pinned* trait, or there are fewer than three such nodes |
| **`stall_bridge`** | the last burst on the node closed as `pause` and the author has stopped for at least 20 s since `t_end_hw_us`, with no edit since (including an open burst) | one bridge sentence or transition into the next paragraph | the stall is at the very end, the previous card on this post was dismissed, or a `stall_bridge` card already exists on this node this session |

`stall_bridge` measures silence **after** the burst closes. L2's `pause_us` (3–5 s, default 4 s) closes
there, so a value inside a burst can never reach the 20 s recipe threshold. `loop_breaker` precedes
`voice_drift` now; the earlier ordering is retired.

`whole_work_upgrade` is a **manual** Summoned sweep, not a recipe that an automatic trigger can fire.
It walks the post's nodes in document order, may use all five recipe predicates because the human
explicitly requested the sweep (profile gating applies to automatic dispatch only), produces at most
one card per node and at most `whole_work_cap = 5` cards, and is cancellable mid-sweep with already
created cards left in place. It passes every guardrail below. While its cards are unresolved, the
3-card budget can stop the sweep earlier; resolving cards lets an explicitly resumed sweep continue.

## 4. The four deterministic runner guardrails

These are enforced in Stet before and after any model work. The model is never trusted to enforce them.

### G1 — `NO_OP` cheap gatekeeper

1. Evaluate the profile table and deterministic recipe predicates locally. If nothing eligible fires,
   record `NO_OP` and make no model call.
2. If a candidate exists, call the configured cheap/local **gate** with a bounded, redacted evidence
   slice. It must return the output schema in §5. `NO_OP`, a timeout, a transport failure, an
   unreadable reply, or a validator rejection ends the attempt with no card. No frontier/draft call is
   made.
3. Only a valid `CARD` verdict at the gate may wake the stronger drafting pass. The draft result is
   validated again before a card row exists.

Thus an expensive model is never woken by an uncorroborated deterministic trigger. A NO_OP is a
successful, cheap outcome, not a failed request to retry.

### G2 — Single-winner burst arbitration

For each arbitration opportunity the runner sorts the eligible recipe names by the §3 precedence,
takes exactly the first, and atomically claims it for that burst/tick. No second recipe and no second
parallel dispatch may run for the same burst, even if the first returns `NO_OP`, fails, or is slow.
There is at most one in-flight arbitration per post at a time. The claim records `burst_id`,
`recipe`, `tx_id`, and the profile; a repeated tick sees the claim instead of starting another call.

### G3 — In-flight `tx_id` staleness drop

A dispatch captures `base_tx_id` (the post's current Layer 1 committed transaction) and the exact
target-node text. Compare both immediately before sending and again immediately before persisting a
card. If the post's `tx_id` advanced, a newer change exists, or the node text differs, the result is
dropped as `stale_tx`: no card, no retry against the moved text, no partial edit. Staleness is computed
from the current row and text; it is never stored as a flag. This closes the race where a human types
while the model is in flight.

### G4 — 3-card budget / 90 s cooldown / post-dismissal mute

All three are mandatory and may reject before the gate model is called:

- **3-card budget:** at most 3 unresolved bot-authored cards (`status = proposed`) may exist on a post.
  A fourth candidate is refused with `over_budget`.
- **90 s cooldown:** after any bot card is created on a post, no further automatic card on that post for
  90,000 ms. The interval is measured from the committed card row, not from the request start.
- **Post-dismissal mute:** a human Dismiss on any bot card mutes automatic proposals for that entire
  post for the rest of the session. This is in runner memory, is never stored in the CRDT, is not
  reset by switching profiles, and does not delete history. The dismissal is still written to the
  negative-space taste evidence. An explicit manual summon is allowed, but it is not automatic.

The session ends on app restart. Dismissal does not flush the author's text or clear a `vault_only`
flag.

## 5. Output contract and validation

The only model outputs are these two JSON objects (one object, no prose wrapper):

```json
{ "action": "NO_OP", "reason": "<one sentence>" }
```

```json
{
  "action": "CARD",
  "card": {
    "kind": "comment" | "inline_edit",
    "target_node_id": "n_…",
    "body": "<comment text, at most two sentences>",
    "diff": { "from": "<exact current node text>", "to": "<proposed node text>" },
    "rationale": "<one line: why this resolves the friction>",
    "evidence": { "lineage_ids": ["l_…"], "burst_ids": [17] }
  }
}
```

`diff` is required only for `inline_edit`; a comment carries a body and no text to apply. A card that
fails validation becomes a failed attempt with its reason recorded and is never shown. Reject before
rendering: an unknown action; `NO_OP` without a reason; an empty body/rationale; a body over two
sentences; a target not in the post; a target other than the one arbitration selected; an inline diff
whose `from` is not exactly the current node text or whose `to` is unchanged or contains a blank line;
evidence ids that do not exist or are not attached to this post; or a second card in one reply.

The strict authorship boundary is unchanged after validation: a card is a row with status `proposed`.
Only the human's Accept or Modify produces the new human-authored Automerge change and provenance.
The separate semantic-lineage classification reply contract is in `docs/LINEAGE.md`.

## 6. WP3/WP4 test floor

Before the Active Mode gate is green, headless tests (with a scripted transport, never a real model)
must prove:

- the profile table lets Drafting reach only `loop_breaker`/`stall_bridge`, by driving the runner;
- the exact precedence `undo_fork > cut_check > loop_breaker > voice_drift > stall_bridge`, with all
  five armed and exactly one winner;
- a single-winner `NO_OP` consumes the burst (no lower recipe dispatch, no retry loop);
- the gatekeeper makes zero draft calls on `NO_OP`, error, timeout, and malformed replies;
- a write during an in-flight draft makes the result a `stale_tx` drop, with both `tx_id` and text
  checks covered;
- at most 3 unresolved cards per post, a 90 s cooldown from the committed row, and a post-wide mute
  after one dismissal, including after a profile switch;
- one fire case and the explicit `NO_OP` case for every recipe, plus the manual sweep's 5-card cap and
  mid-sweep cancel; and
- a lively 200-operation drafting script yields zero cards.

The end-to-end gate also types real synthetic L2 bursts, gets one gated margin card, drops a stale
result, records the taste update, and proves every persisted body change is human-authored.
