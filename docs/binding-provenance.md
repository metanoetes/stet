# CodeMirror ⟷ Automerge binding: provenance and the upstream comparison

Decided 2026-12-06. Closes decision #1 in `docs/DECISIONS.md`, which said **vendor** the ~80-line
adapter from `@automerge/automerge-codemirror@0.2.0`. The delivered file is **not a vendor**, and this
note records why, what upstream actually does, and why the differences are kept.

## What happened

1. S3 could not read the 0.2.0 source: unpacking the packed tarball needed `tar` or a `node` script,
   both auto-declined in print mode; fetching the files from unpkg was also denied. The agent refused
   to fake a MIT header over code it had not read, and flagged the gap instead of papering over it.
2. The orchestrator then unpacked the tarball
   (`node_modules/.cache/amcm-pack/automerge-automerge-codemirror-0.2.0.tgz`) and read all of it.
3. **Nothing was copied.** `src/automerge/cmBinding.ts` remains an original implementation, now known
   to be equivalent in role and stricter in behaviour. No upstream copyright line is claimed.

## Upstream 0.2.0, measured

156 lines of JS across `plugin.js` (51), `amToCodemirror.js` (85), `codeMirrorToAm.js` (18), and two
1-line re-exports. `license: MIT`. The PROPOSAL's "five small files, ~80 lines" was close; the real
split matters for the comparison:

- `plugin.js` — a `ViewPlugin` over an **automerge-repo `DocHandle`** (`handle.on("change")`,
  `handle.change(...)`, `handle.doc()`). It keeps `reconciledHeads` and suppresses echo with an
  `Annotation` (`reconcileAnnotationType`).
- `codeMirrorToAm.js` — CM → AM: every non-reconcile transaction's `iterChanges` spliced into the doc
  **inside one `handle.change()`**. This is the part that made vendoring attractive: one change, so
  extra ops could ride along.
- `amToCodemirror.js` — AM → CM: one `view.dispatch` **per patch**, each with its own `ChangeSet`;
  `put` on a string field replaces the **entire document**; non-string `put` is silently ignored.

## The differences, and why they are kept

| | upstream 0.2.0 | Stet (`cmBinding.ts`) | why |
|---|---|---|---|
| dependency surface | automerge-repo `DocHandle` | plain `Doc` in a `{ doc }` box | no repo/storage adapter in Phase 1 (PROPOSAL §4.2) |
| module | `@automerge/automerge` | `@automerge/automerge/slim` | one WASM instance, explicit `initializeWasm` |
| extra ops per edit | possible only by owning `handle.change` | **`onChange(d, patches, tr)` runs inside the same change** | the atomic-anchor requirement (S4 depends on it) |
| local edit while remote unpulled | not handled (applies at current heads) | `changeAt(doc, synced, edit)` | CM positions refer to `synced`, not to unsynced heads |
| remote → CM | one dispatch per patch | patches composed into **one** `ChangeSet` | one transaction per pull; no intermediate states |
| full-document `put` | replaces doc silently | detected, triggers an explicit resync | a silent whole-doc replace is how text appears to teleport |
| surrogate pairs | not considered | `assertPairSafe` refuses an edit that splits a pair | measured: Automerge snaps such an index onto the wrong character |
| echo suppression | `Annotation` | `Annotation` (`fromAutomerge`) | same approach; it is the right one |

## Verdict

Keep the original implementation. It is exercised by 8 seeds × 250 steps of interleaved local/remote
edits holding `CM text == body` after every step, plus the multi-change, unicode and hook-abort cases.
The one unexercised line was `attach(ref, view)` (no DOM in the repo); S4 removes that gap by adding a
DOM environment and unskipping it — a test that runs is the only reason to prefer upstream code.

If a future maintainer diff's this against 0.2.0 and copies anything across, add the upstream MIT
header at that moment, alongside "vendored from @automerge/automerge-codemirror@0.2.0".
