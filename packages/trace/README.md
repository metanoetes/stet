# @stet/trace

Zero-dependency L0 biometric composition trace sensor plus the vendored CodeMirror 6 ↔ Automerge 3.5.0
anchor boundary. The exact envelope and timing contract is [docs/TRACE_SCHEMA.md](../../docs/TRACE_SCHEMA.md).

The sensor attaches only to an explicitly opted-in editor surface and never runs OS-wide. `TraceSession`
captures keydown/keyup timing, beforeinput, selection, paste/cut, IME composition and explicit undo/redo;
it emits `stet.trace.batch.v1` batches through a host sink. It never opens storage or the network.

```ts
import { TraceSession } from "@stet/trace";

const session = new TraceSession({
  docId: docId,
  adapter: "textarea",
  sink: (batch) => {
    // hand the batch to the vault host port (`ingest_trace`); return false for backpressure
    return true;
  },
  getRange: () => currentAnchorRange,
}).attach(textarea);

// later: session.detach()
```

The zero-dependency root entry (`@stet/trace`) stays free of CodeMirror/Automerge imports. The CM6 +
Automerge boundary is available from the explicit subpaths (`@stet/trace/codemirror`,
`/codemirror-trace`, `/stet-codemirror-trace`):

- `createStetEditor` / `attachStetEditor`: a real CodeMirror 6 editor with the vendored Automerge 3.5.0
  sync, `saveDoc` / `getDocHeads` CRDT helpers, and paragraph/heading/code anchor planning. Call
  `ensureReady()` once before any Automerge work.
- `attachCodemirrorTrace`: attaches the L0 DOM sensor to a CodeMirror view and adds explicit undo/redo
  from CM transaction annotations (never a duplicate beforeinput record).
- `attachTraceToStetEditor`: the combined entrypoint. The sensor reads the live Automerge-backed node id
  and UTF-16 offset through `editor.selectionAnchors()` at capture time.

```sh
pnpm exec vitest run packages/trace/tests
pnpm exec tsc --noEmit
```
