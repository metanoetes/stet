# dsh-stet — Stet as a DeepSeek Harness module

> **Legacy / Superseded (2026-12-29).** This directory is the retired pre-v7 trace-only DSH
> integration (`engines.dsh: ">=0.2.0 <0.3.0"`), retained only as historical reference. The active
> Stet v8 DSH GUI & agent plugin lives at [`packages/dsh-plugin-stet`](../../packages/dsh-plugin-stet)
> (`@stet/dsh-plugin-stet`). See [`docs/DSH_COMPATIBILITY.md`](../../docs/DSH_COMPATIBILITY.md) for
> the active DSH compatibility policy.

Stet is a local-first writing instrument: every edit, deletion, split and AI rejection is recorded as a
paragraph-anchored trace. This module exposes that trace to a DeepSeek Harness (`dsh`) agent as six read-only
tools, so the agent can read the *negative space* of the draft — what was deleted, where the author stalled,
what they already refused — instead of a flat snapshot.

Stet stays the instrument. **No tool here writes the document.** Stet's own invariant holds:
the AI holds no Automerge actor, and anything the agent wants changed has to become a margin proposal the
author accepts.

## Tools

| tool | answers |
|---|---|
| `stet_status` | is a trace available, for which document, how much history (paragraphs, bursts, lineages, proposals, taste) |
| `stet_document` | the draft with paragraph anchors (`n_…`) and a per-paragraph history tag; optional `nodeId` |
| `stet_lineage` | Layer 3: what a paragraph was, what it became, inferred intent, AI involvement (accepted/modified/rejected) |
| `stet_bursts` | Layer 2 friction: chars in/out, del:ins ratio, rewrites, stall; high-friction first |
| `stet_taste` | the Author Taste Profile: traits, muted traits, binding author rules |
| `stet_proposals` | the margin: proposals already made and the author's verdict, including the text they rewrote |

## Install

```sh
# from this directory
dsh plugin --profile stet add .          # creates the profile if needed
dsh --profile stet --dump-config | grep -A2 'dsh-stet'
dsh --profile stet                        # boots the Web UI with the module loaded
```

A profile created this way starts from `@deepseek-ai/dsh-base`, which has no UI. To get the Web UI plus the
module, build the profile from the shipped web template first:

```sh
dsh --profile stet --from-default-profile web --dump-config >/dev/null
dsh plugin --profile stet add .
dsh --profile stet
```

Config (a row in the profile's `cordis.patch.yml`, or `--patch` overlay):

```yaml
- id: stet
  name: dsh-stet
  config:
    tracePath: ''      # empty: STET_TRACE, else <app data dir>/trace/current.json
    maxChars: 24000    # cap on stet_document output
```

## The trace file (`stet.trace/1`)

Written by Stet, read here. A snapshot, not a live connection — re-export to refresh.

```json
{
  "format": "stet.trace/1",
  "exported_ms": 1796619600000,
  "doc": { "doc_id": "32 hex", "title": "", "created_ms": 0 },
  "paragraphs": [{ "node_id": "n_…", "text": "", "born_kind": "init|split|paste|move|repair",
                   "born_tx": 1, "parent_id": null, "end_kind": null, "merged_into": null,
                   "friction": { "bursts": 0, "high_friction_bursts": 0, "chars_ins": 0,
                                 "chars_del": 0, "max_stall_ms": 0 },
                   "lineage_ids": [] }],
  "bursts":   [{ "node_id": "n_…", "tx_first": 0, "tx_last": 0, "close_reason": "pause|…",
                 "chars_ins": 0, "chars_del": 0, "del_ins_ratio": 0.9, "rewrite_count": 0,
                 "stall_ms": 0, "high_friction": 1 }],
  "lineages": [{ "node_id": "n_…", "classification": "tone_shift|abandoned_branch|ai_rejection|structural_cut|refinement",
                 "before_state": "", "after_state": "", "inferred_intent": "",
                 "ai_involvement": "none|accepted_ai_suggestion|modified_ai_suggestion|rejected_ai_suggestion" }],
  "proposals":[{ "node_id": "n_…", "before_text": "", "proposed_text": "",
                 "resolution": "accepted|modified|dismissed|null", "final_text": null }],
  "taste":    { "profile_md": "", "traits": [{ "scope": "global|doc", "statement": "", "state": "" }],
                "rules": [{ "text": "" }] },
  "identity": { "human_pubkey": "…", "agent_pubkey": "…" }
}
```

Naming matches Stet's own DTOs (`BurstDto`, `LineageMilestoneDto`, `taste_*`, `proposals`) so the exporter is a
projection, not a translation. Unknown fields are ignored; missing collections read as empty.

`test/fixtures/trace.json` is a realistic sample used by the tests.

## Status

- Module: six tools, 17 tests (`pnpm test`), installs into a `dsh` profile and activates there (a bad config
  makes the launcher print `stet (dsh-stet): ValidationError`; a good one boots silently).
- Not yet built, Stet side: the export itself. Stet writes `stet.trace/1` from the live document — the draft
  text and paragraph anchors exist only in the webview, and the trace rows are behind SQLCipher, so the export
  has to come from the app (a `trace_write` Tauri command plus one button), not from this Node process.
- Not built, deliberately: proposals written *from* the harness. That needs a Stet-side inbox or loopback
  endpoint, and it must go through `proposal_create` so the authorship boundary stays enforced.

## Tests

```sh
pnpm install && pnpm test
```
