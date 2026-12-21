# @stet/pulse

WP1 implementation. Zero-dependency L0 biometric keystroke sensor plus the small CM6 ↔ Automerge anchor
boundary. The exact envelope and timing contract is [docs/PULSE_SCHEMA.md](../../docs/PULSE_SCHEMA.md).

The sensor attaches only to an explicitly opted-in editor surface and never runs OS-wide. `PulseSession`
captures keydown/keyup timing, beforeinput, selection, paste/cut, IME composition and explicit undo/redo;
it emits `stet.pulse.batch.v1` batches through a host sink. It never opens storage or the network.

```ts
import { PulseSession } from "@stet/pulse";

const session = new PulseSession({
  docId: postId,
  adapter: "textarea",
  sink: (batch) => {
    // hand the batch to the vault host port; return false for backpressure
    return true;
  },
  getRange: () => currentAnchorRange,
}).attach(textarea);

// later: session.detach()
```

The zero-dependency root entry (`@stet/pulse`) stays free of CodeMirror/Automerge imports. The CM6 +
Automerge boundary is available from the explicit subpaths (`@stet/pulse/codemirror`,
`/codemirror-pulse`, `/stet-codemirror-pulse`):

- `createStetEditor` / `attachStetEditor`: a real CodeMirror 6 editor with the vendored Automerge 3.5.0
  sync and paragraph/ATX-heading anchor planning. Call `ensureReady()` once before any Automerge work.
  Anchors use Automerge `ImmutableString` values for node ids, enums and cursors; the anchor record has
  an explicit `id` in addition to its map key so the id itself is proven as an LWW value across merge.
- `attachCodemirrorPulse`: attaches the L0 DOM sensor to a CodeMirror view and adds explicit undo/redo
  from CM transaction annotations (never a duplicate beforeinput record).
- `attachPulseToStetEditor`: the combined entrypoint. The sensor reads the live Automerge-backed node id
  and UTF-16 offset through `editor.selectionAnchors()` at capture time.

```ts
await ensureReady();
const editor = createStetEditor({ doc: initDoc(postId) }, { extensions: history() });
const pulse = attachPulseToStetEditor(editor, { docId: postId, sink });
// editor.selectionAnchors(), editor.pull(), editor.detach(); pulse.session.detach()
```

Tests use synthetic timestamps for dwell/flight/rollover, paste privacy, opt-in clipboard text, IME
composition, undo/redo, ring thresholds and overflow gaps, plus real Automerge WASM for anchor split,
merge, undo and `ImmutableString` merge semantics. Run:

```sh
pnpm exec vitest run packages/pulse/tests
pnpm exec tsc --noEmit
```
