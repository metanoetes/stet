# LINEAGE — semantic classification contract

**Status:** WP4 slice implemented in `crates/stet-vault/src/lineage/node.rs` + v3 storage. The
deterministic runner/guardrails that decide when to call a model are the next WP4 slice.

Semantic lineage is evidence about a high-friction burst. It is not post text, not a card, and never
a write path for prose. The five closed kinds are the ones in `docs/ACTIVE_MODE.md`:

- `tone_shift`
- `abandoned_branch`
- `ai_rejection`
- `structural_cut`
- `refinement`

## Request boundary

`LineageRequest` carries a bounded evidence slice for one burst:

```text
post_id, node_id, burst_id, tx_id,
before_text, after_text,
burst_json   # stet.burst.v1 snapshot JSON
```

The caller is responsible for privacy (no `vault_only` subtree) and bounded/redacted evidence. The
store enforces the privacy/ownership checks again on the resulting row.

## Reply boundary

The provider returns exactly one JSON object, with no prose wrapper.

Classification:

```json
{
  "action": "lineage",
  "kind": "refinement",
  "summary": "Kept the meaning and tightened the sentence.",
  "detail": {"before_words": 18}
}
```

Declined classification (no lineage row is stored):

```json
{ "action": "NO_OP", "reason": "The burst has too little context." }
```

`detail` is optional; it may be a JSON object or a JSON string containing an object. Unknown fields,
unknown kinds, an empty summary, an empty `NO_OP` reason, mixed actions, or malformed detail fail
closed. A failed reply is never turned into a lineage row or a card.

`lineage_node_from_reply` is the only conversion from reply to `NewLineageNode`. It copies the
request's node/burst/tx and the bounded before/after text; it cannot modify a post body. A `NO_OP`
returns `None`.

## Storage

Schema v3 adds immutable `lineage_nodes` rows:

```text
lineage_id, post_id, node_id, burst_id, tx_id, kind,
before_text, after_text, summary, detail_json, created_at
```

`Vault::add_lineage_node` verifies that post, burst, and tx exist and belong together, and refuses the
recursive `vault_only` closure. `Vault::list_lineage_nodes(post_id)` also applies the privacy gate.
Rows never update or delete (`lineage_nodes_no_update` / `lineage_nodes_no_delete` triggers).

`LineageModel` is the transport trait; tests use a scripted implementation. There is no live model
transport, runner, arbitration, card, or taste feedback loop in this slice yet. Those are measured by
the WP4 gate in `docs/ACTIVE_MODE.md` and remain open.
