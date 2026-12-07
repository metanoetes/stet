# Active Mode and default recipes — Phase 4 specification

Status: **design.** Decided 2026-12-07. Binding for Phase 4 slice B (the margin agent and mode toggle).
Companions: `docs/DECISIONS.md` (Phase 4 ruling), `docs/margin-and-modes.md` (proposal lifecycle, Modify,
staleness, cooldowns), `docs/taste-profile.md` (muted traits as negative constraints).

Sections 1–3 restate the author's text; **§4 onward fills in what the pasted draft left open** (recipe
definitions, the completion of the output schema, and how cooldowns compose with profiles). Everything
marked "chosen here" is a decision the implementer may not re-litigate without recording why.

## 1. Purpose and non-negotiable invariants

Active Mode grants the private AI permission to initiate in the margins when Layer 2 friction metrics or
explicit edit events indicate the writer is stuck, torn, or drifting.

1. **Strictly margin-only.** Active Mode never writes to the main document. Every output is either a
   single margin card (comment or inline-edit proposal anchored to `target_node_id`) or `NO_OP`.
2. **Default to silence (`NO_OP`).** Every recipe is explicitly permitted — and encouraged — to return
   `NO_OP` when the lineage shows normal drafting momentum or a self-resolved rewrite.
3. **Read the negative space first.** Never propose phrasing, metaphors or structures the author already
   tried and deleted in the block's lineage, or patterns previously dismissed (`ai_rejection`).
4. **Private local context.** Active Mode runs strictly on the author's local document, Layer 2/3 history
   and Author Taste Profile.

## 2. Mode and profile matrix

Two lightweight presets beside Summoned, so a first draft is not policed while a revision gets help:

| Mode / profile | Automatic recipes enabled | Interruption threshold |
|---|---|---|
| **Summoned** (default) | none — on demand only, including manual **Whole-Work Upgrade** | never interrupts |
| **Active — Drafting** | `stall_bridge`, `loop_breaker` | high friction threshold; protects flow |
| **Active — Revising** | `undo_fork`, `cut_check`, `loop_breaker`, `voice_drift`, `stall_bridge` | standard revision threshold |

Two consequences, both testable and both chosen here:

- **The profile gates recipes by name, not by prompt.** A Drafting session must be *unable* to run
  `undo_fork`, `cut_check` or `voice_drift` — a table lookup in the runner, so a recipe cannot be reached
  by a clever prompt.
- **The threshold is a number, not a vibe.** Drafting requires `high_friction = true` from Layer 2 *and*
  the stricter of the two thresholds; Revising fires at the standard threshold. Switching profiles
  mid-session is allowed and takes effect on the next trigger evaluation, never retroactively.

## 3. Shared system prompt

All automatic recipes share one base prompt; the runner injects the winning recipe's instructions into
`{{recipe_instructions}}`.

```
You are Stet's private margin collaborator in Active Mode.
You NEVER overwrite the document. Your output is either a single margin card (comment or inline-edit
proposal) anchored to `target_node_id`, or `NO_OP`.

## Context Provided
- Whole Document: full text with lightweight attribution markers (human vs. accepted-AI).
- Author Taste Profile: rolling summary of stylistic preferences inferred from past edits and rejections.
- Target Block (node_id): the paragraph or heading where friction was detected.
- Edit Lineage: recent Layer 3 semantic lineage and Layer 2 friction events for this block.

## Rules
1. Read the negative space first. Never suggest phrasing, metaphors or structures the author already tried
   and deleted in the lineage, or patterns they previously dismissed (ai_rejection).
2. Default to silence (NO_OP). If the edit lineage shows normal drafting momentum or a self-resolved
   rewrite, return NO_OP. Only interrupt when you have a high-signal upgrade.
3. Match the Taste Profile. Weight human-authored prose and human edits to AI suggestions above everything
   else.
4. Be concise. Margin comments: max 2 sentences. Inline-edit cards: clean diff + 1-line rationale
   explaining why it resolves the friction.

## Recipe
{{recipe_instructions}}
```

## 4. The recipes (defined here — the pasted draft named them without definitions)

Each recipe is a **trigger predicate** over local rows plus a **narrow instruction**, and each has an
explicit `NO_OP` case that is part of its contract, not an afterthought.

| recipe | fires when (local, no model needed) | may propose | must return NO_OP when |
|---|---|---|---|
| `stall_bridge` | last burst on the node closed with `pause`, the author has been **stopped ≥ 20 s since it closed**, and no edit since (including an edit whose burst is still open). Layer 2's own `stall_ms` is a gap *inside* a burst and can never reach 20 s — a longer gap closes the burst first (`docs/PHASE4-NOTES.md` § *Findings*) | a bridge sentence or transition into the next paragraph, as one card | the stall is at the very end of the document, or the previous card on this node was dismissed, or the node already has a `stall_bridge` card this session |
| `loop_breaker` | `rewrite_count ≥ 3` on the node inside the trailing window | one alternative structure for the sentence being rewritten, with the loop named | the rewrites are converging (each version strictly shorter and the latest is within 15 % of the current text — i.e. it self-resolved) |
| `undo_fork` | an earlier Layer 3 lineage node on this node is classified `abandoned_branch` and its `after_state` scored higher on the block's own later edits | the abandoned phrasing as a proposal to restore or merge | the abandoned branch was abandoned *because* the author cut it deliberately (a `structural_cut` in the same lineage chain) |
| `cut_check` | a single burst deleted more than `big_delete_chars` and nothing was inserted after it | one comment: what the cut removed that a reader may still need (setup, referent, callback) | the cut is inside a paragraph that was itself deleted, or the author has already restored from that cut (a `move` node with this parent) |
| `voice_drift` | the last 3 lineage nodes on the document are `tone_shift` away from the profile, or a muted trait would predict the drift | one comment naming the drift with **one** quoted example | the taste profile cannot be read, or the drift is toward a *pinned* trait (pinned wins) |

Recipe precedence when several fire on one pass: `undo_fork` > `cut_check` > `voice_drift` >
`loop_breaker` > `stall_bridge` — most-specific evidence first. **At most one card per node per pass**, and
at most one card per pass overall (chosen here: a margin that produces two cards at once reads as an
agent out of control, which is exactly the failure Active Mode exists to avoid).

`Whole-Work Upgrade` (Summoned only) is a manual sweep: the author selects it from a menu, it walks the
document's paragraphs in order with the same recipes allowed by the *current* profile, and it may produce
**at most one card per paragraph and never more than `whole_work_cap` (default 5) cards**. It never runs
automatically, and it must be cancellable mid-sweep with the cards already produced left in place.

## 5. Output schema (completed)

The pasted draft was cut off mid-schema. This is the whole contract; the validator, not the prompt, is
what makes it true:

```json
{ "action": "NO_OP", "reason": "<one sentence>" }
```
```json
{ "action": "CARD",
  "card": {
    "kind": "comment" | "inline_edit",
    "target_node_id": "n_...",
    "body": "<comment text, max 2 sentences>",
    "diff": { "from": "<exact current paragraph text>", "to": "<proposed text>" },
    "rationale": "<one line: why this resolves the friction>",
    "evidence": { "lineage_ids": [1, 2], "burst_ids": [7] }
  } }
```

Rejected by the validator, not by retry-with-a-sermon:

- an `action` other than the two above; `NO_OP` without a `reason`;
- a `target_node_id` that is not in the document (or is not the node the trigger named — the card is
  anchored to the friction, not wherever the model felt like);
- `inline_edit` without a `diff`, or a `diff.from` that is not **exactly** the current paragraph text
  (the staleness rule from `docs/margin-and-modes.md` §3, applied at creation time);
- a `body` over two sentences, or an empty `rationale`;
- `evidence` that cites a `lineage_id` or `burst_id` the app cannot show the author — unverifiable
  evidence is a lie with extra steps;
- a **second** card in one pass (see §4 precedence).

A rejected card is a `failed` job with the reason recorded, exactly like a rejected lineage extraction. It
never becomes a card the author sees.

## 6. How cooldowns compose with profiles

`docs/margin-and-modes.md` §4 already sets per-node 20 min, per-document 6/hour, one dismissal silences the
node for the session and two silence the document. Active Mode adds:

- a profile does not reset cooldowns; switching Drafting → Revising does not re-open a silenced node;
- `Whole-Work Upgrade` counts against the per-document budget (it is capped separately at 5, but the
  hourly budget still applies);
- every card names its trigger (recipe name, `node_id`, the burst or lineage id that fired it) and offers
  one action to mute that recipe for the document for the session — silence must be one click, not a
  settings hunt.

## 7. Exit criteria when 4B is built

- `modes::profile_gates_recipes_by_name` — a Drafting pass can never reach `undo_fork`/`cut_check`/
  `voice_drift`, asserted by driving the runner, not by reading the prompt.
- `modes::one_card_per_pass_and_precedence` — three triggers armed on one node produce exactly one card,
  and it is the highest-precedence recipe's.
- `modes::no_op_is_the_default` — a lively drafting session (no stall, no loop, converging rewrites)
  produces zero cards over a seeded 200-op script.
- one test per recipe: fires on its predicate, and returns `NO_OP` on the case in the table's last column.
- `modes::validator_rejects_the_six_illegal_shapes` — each item in §5 rejected with a typed error.
- `modes::cooldowns_survive_profile_switch` and `modes::dismissal_silences_the_recipe_for_the_document`.
- `whole_work::caps_at_five_and_is_cancellable` — a sweep over 40 paragraphs yields ≤ 5 cards, and a cancel
  leaves the produced cards in place.
- Acceptance path is 4A's: any card that becomes a proposal still cannot be accepted while stale, and the
  applied change is always human-authored.
