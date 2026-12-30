# TRACE_SCHEMA — L0 composition trace envelope and L2 biometric metrics

**Status:** binding for `@stet/trace` (`packages/trace`) and `stet-vault::burst`. Normative terms
**MUST**, **MUST NOT**, and **SHOULD** apply. The JSON names here cross the TypeScript/Rust boundary
without renaming.

## 1. Capture boundary and lifecycle

`@stet/trace` is a zero-runtime-dependency TypeScript package. It attaches to one explicitly opted-in
editor surface at a time: a CodeMirror 6 `EditorView`, a `<textarea>`, or a DSH editor slot. It
**MUST NOT** install an OS-wide hook or take input from an unopted surface.

- Attach listens on the supplied element for `keydown`, `keyup`, `beforeinput`, `paste`, and `cut`.
  `selectionchange` is listened for at the document level but filtered to a selection that touches the
  opted-in surface. The CM6 adapter also subscribes to its transaction/undo/redo annotations; the
  textarea adapter derives explicit undo/redo from its history command.
- Attach creates a fresh `session_id`. Detach removes every listener, flushes, and closes the session.
  A new attach is a new session and starts `seq` and `batch_seq` at 1 again.
- The package performs no network I/O and opens no storage. It hands batches to a host-provided sink.
  No clipboard contents go into logs, errors, analytics, or storage by default.
- The live sensor is mounted only for the single post being composed or edited. Settled posts use
  Markdown and have no pulse listeners.

## 2. IDs, anchors, and clock

`doc_id` is the `post_id`. `node_id` is the persistent paragraph/ATX-heading anchor held by the
Automerge post; it is never a paragraph index, a DOM path, or a content hash. An adapter MUST read the
anchor from the live Automerge node field at capture time. Nodes that are not live have no fabricated
id.

A selection is represented by:

```ts
interface AnchorPoint { node_id: string; offset: number }
interface SelectionRange {
  anchor: AnchorPoint;
  head: AnchorPoint;
  collapsed: boolean;
}
```

`offset` is a zero-based JavaScript UTF-16 code-unit index into that node's projected text, matching
CodeMirror 6 and DOM offsets. A cross-node selection has different `anchor.node_id` and `head.node_id`.
For a range event the envelope's `node_id` is `range.anchor.node_id`; it is `null` only when there is no
live anchor. A key event carries the active anchor, if any.

**Clock.** The normal path is:

```text
hw_ts_us = Math.round(event.timeStamp * 1000)
```

`event.timeStamp` is the DOM High Resolution Time in milliseconds on that document's performance time
origin. The conversion MUST use one clock for the whole session. It MUST NOT use `Date.now()` and MUST
NOT replace an event timestamp with the time the slot was rendered.

If—and only if—the event's `timeStamp` is not a finite number, the handler uses
`Math.round(performance.now() * 1000)` at handler entry and records
`payload.clock_source = "performance_fallback"`. The ordinary value is `"event_timeStamp"`. Raw
`hw_ts_us` is never clamped or sorted: `seq` is the ordering authority and timestamps may be equal.

## 3. The L0 record envelope

A normalized event has exactly this base envelope. Payloads add the fields named in §4 and include
`clock_source` from §2.

```ts
interface TraceEvent {
  session_id: string;       // fresh per attach; opaque 128-bit random, hex
  doc_id: string;           // the document node id, never a display title
  node_id: string | null;   // persistent Automerge anchor at capture
  seq: number;              // integer >= 1; assigned when accepted, never reused or renumbered
  hw_ts_us: number;         // non-negative safe integer, DOM timer clock in microseconds
  kind:
    | "keydown" | "keyup" | "beforeinput"
    | "selectionchange" | "paste" | "cut"
    | "undo" | "redo"
    | "compositionstart" | "compositionupdate" | "compositionend";
  payload: TracePayload;
}
```

`seq` is assigned at acceptance, including to an event later lost to overflow; the next delivered
record therefore exposes the gap. There is no wrap. A consumer MUST treat duplicated or non-increasing
`seq` as an invalid batch.

`@stet/trace` emits batches over a ring buffer. The batch is a transport wrapper, not part of any one
event's identity:

```ts
interface TraceBatch {
  schema: "stet.trace.batch.v1";
  session_id: string;
  doc_id: string;
  batch_seq: number;        // 1, 2, ... per session
  adapter: "codemirror6" | "textarea" | "dsh-slot" | "tauri-webview";
  flushed_at_hw_us: number; // handler clock at flush; not an event timestamp
  close_reason: "threshold" | "interval" | "blur" | "manual" | "detach";
  events: TraceEvent[];
  dropped: Array<{ from_seq: number; to_seq: number; count: number }>;
}
```

Default ring settings are `ring_capacity = 4096` records, `flush_threshold = 128` records, and
`flush_interval_us = 250_000`. Flush occurs at the threshold, when the oldest buffered event is 250 ms
old, on explicit `flush()`, on blur, and on detach. The interval is driven by `performance.now()`, never
by `Date.now()`.

**Overflow is explicit.** Before accepting a new record at capacity, the sensor flushes. If the sink
still has not accepted the batch, the oldest contiguous range is evicted and recorded in `dropped` on
the next delivered batch; no retained record is renumbered and no gap is silent. A sink that returns
backpressure does not make the browser UI block on storage.

The observer and capture listener are best-effort and `passive` where the platform allows it. The
immutable value is the accepted record: there is no later rewrite of `hw_ts_us`, `seq`, or a captured
key field.

## 4. Payloads by kind

`clock_source` is required on every payload:

```ts
type ClockSource = "event_timeStamp" | "performance_fallback";
interface ModifierState { alt: boolean; ctrl: boolean; meta: boolean; shift: boolean }
```

### Keyboard timing

```ts
// keydown
{
  clock_source: ClockSource;
  key: string; code: string; repeat: boolean; is_composing: boolean;
  modifiers: ModifierState; typing_key: boolean;
  flight_us: number | null; rollover: boolean;
}
// keyup
{
  clock_source: ClockSource;
  key: string; code: string; is_composing: boolean;
  modifiers: ModifierState; typing_key: boolean;
  dwell_us: number | null;
}
```

A **typing key** is a key event that is not composing, is not a modifier, has `key.length === 1`, and
has no Ctrl, Meta, or Alt modifier held (`Shift` is allowed). Every key is captured, but only typing keys
enter the dwell/flight distribution.

- `dwell_us` is the keyup minus the matching latest non-repeat typing keydown for the same physical
  `code`, in microseconds. It is `null` if there is no matching keydown. It MUST be non-negative.
- For consecutive non-repeat typing keydowns on a session, `flight_us` is this keydown minus the
  previous typing key's matching keyup, signed. A rollover keydown precedes that keyup, so its
  `flight_us` is negative and `rollover` is true. If the prior key is still held when the batch seals,
  `flight_us` is `null` and `rollover` is true; a later derived pass may fill the delta but MUST NOT
  rewrite the accepted timestamps. A repeat keydown is captured with `repeat: true`, is excluded from
  timing, and never overwrites a held key.
- The first typing keydown after attach, after a composition ends, or after a focus break has
  `flight_us = null`. Pairing is by physical `code`, not by the character printed.
- A held key is removed on its keyup, blur, detach, or composition start. All of those are timing
  breaks; the next typing keydown gets a null flight rather than a cross-break delta.

### Editor and text events

```ts
// beforeinput
{
  clock_source: ClockSource;
  input_type: string;            // DOM InputEvent.inputType
  data: string | null;           // typed text only; never the whole document
  is_composing: boolean;
  range: SelectionRange | null;
}
// selectionchange
{ clock_source: ClockSource; range: SelectionRange | null }
// paste / cut
{
  clock_source: ClockSource;
  range: SelectionRange | null;
  byte_length: number;           // UTF-8 bytes of the transferred text
  line_count: number;
  text?: string;                 // present ONLY when capture_clipboard_text was opted in
}
```

`text` MUST be absent—not `null`, empty, or hashed—in the default configuration. `byte_length` and
`line_count` are always enough for structural burst closing. DOM's selection text and clipboard data
are read only after the opt-in check.

Explicit undo and redo are first-class kinds and are emitted once per user action, never once for both a
beforeinput and a command annotation. `cause` records which surface observed it:

```ts
// undo / redo
{
  clock_source: ClockSource;
  cause: "keyboard" | "command" | "toolbar" | "unknown";
  range: SelectionRange | null;
}
// compositionstart / compositionupdate / compositionend
{
  clock_source: ClockSource;
  data: string;                  // current composition text; not clipboard contents
  range: SelectionRange | null;
}
```

IME composition events and any keydown/keyup with `is_composing = true` are captured for ordering but do
not produce typing-key dwell/flight samples. Composition end closes a timing segment; it does not erase
the raw events already buffered.

The CM6 adapter stores a small local cut/paste register by node id and text hash while the surface is
alive, so an internal move keeps its source node identity even when the clipboard round-trips through
another application. The register holds no clipboard payload unless the author opted into clipboard text
capture; otherwise it holds only an opaque hash and byte/line counts. Entries expire at detach.

## 5. L2 — DiffSnapshot and deterministic burst rules

`stet-vault::burst` fuses L0 batches with the Layer 1 diff stream. It is pure: ordered inputs, stored
thresholds, and a `now_hw_us` are the only inputs. No LLM, network, random source, or wall clock is on
that path. `burst_id` is assigned by the store after the deterministic result; it is not an input to the
calculation.

Default thresholds (all values are stored with the snapshot; changing defaults never changes history):

| name | default | rule |
|---|---:|---|
| `pause_us` | 8_000_000 | close when the gap is **strictly greater**; allowed range 3_000_000–15_000_000 |
| `big_delete_chars` | 20 | one delete closes when **strictly greater** than 20 characters |
| `rewrite_window_us` | 600_000_000 | trailing window for same-node rewrite/oscillation counts |
| `stall_gap_us` | 1_500_000 | an internal gap at or above this is a stall gap |
| `rhythm_break_floor_us` | 500_000 | minimum flight threshold for a rhythm break |
| `rhythm_break_factor` | 2 | multiplier of the burst's positive-flight median |
| `high_friction_min_chars_inserted` | 40 | minimum insertions for the ratio rule |
| `high_friction_del_ins_ratio` | 0.5 | delete/insert threshold for the ratio rule |
| `high_friction_rewrite_count` | 3 | rewrite count that is high friction |
| `high_friction_oscillations` | 2 | undo/redo oscillation count that is high friction |
| `high_friction_rhythm_breaks` | 3 | rhythm-break count that is high friction |
| `high_friction_stall_gaps` | 2 | stall-gap count that is high friction |

### Closing precedence

For a new event on an open burst, check in this order:

1. `pause`: event time minus the previous burst-event time is **greater than** `pause_us`.
2. `node_jump`: the event's `node_id` differs from the open burst's node.
3. The incoming structural event closes the **new** burst it belongs to: `ai_resolution`,
   then `enter`, then `paste`, then `big_delete`, then `undo`.

`ai_resolution` is an AI-card accept or dismiss. `enter` is a paragraph split / ATX-heading change.
`paste` means a block paste: `line_count > 1` (a single-line paste stays in the burst). `big_delete` is
a Layer 1 delete or paste replacement whose deleted character count is strictly greater than 20.
`undo` is an explicit undo record, not an ordinary text change that happens to reverse text. `redo` does
not itself close. An undo that arrives after a pause closes the prior burst as `pause` first.

A closed burst includes the event at `tx_last`; the next event starts the next burst. `t_end_hw_us` is
the last event's timestamp, never the clock at which the worker noticed the idle gap. Rebuilding from
all inputs MUST equal the incremental rows.

### Character and edit metrics

- `chars_inserted` and `chars_deleted` come from the Layer 1 text diffs in `[tx_first, tx_last]`, counted
  in Unicode scalar values (not UTF-8 bytes, not UTF-16 units). `del_ins_ratio` is
  `chars_deleted / chars_inserted` when `chars_inserted > 0`, otherwise `null`.
- A **revision burst** has both `chars_deleted > 0` and `chars_inserted > 0`.
  `rewrite_count` is the number of revision bursts on the same post and `node_id` whose
  `t_end_hw_us` lies in `[t_end_hw_us - rewrite_window_us, t_end_hw_us]`, including the current
  burst when it is a revision.
- `undo_count` and `redo_count` count the explicit records in the burst. `undo_redo_oscillations` is
  the number of direction changes (`undo` → `redo` or `redo` → `undo`) in the node's ordered
  undo/redo history in the same trailing rewrite window, including the current record. Repeating the
  same direction does not count.

### Biometric summaries

Dwell and flight samples use only typing keys whose needed keydown/keyup pair is in the same burst;
a cross-burst pair is excluded rather than guessed. Each summary is
`{ n, min_us, p50_us, p95_us, max_us }`. Percentiles are nearest-rank on ascending samples:
`p = sorted[ceil(p/100 × n) - 1]`. When n is 0, `min_us`, `p50_us`, `p95_us`, and `max_us` are null.

- **dwell**: keyup minus its matching keydown.
- **flight**: for adjacent non-repeat typing keydowns in a burst, the later keydown minus the earlier
  key's matching keyup. It is signed: a value below zero is a rollover. `rollover_count` counts those
  negative/overlapping flights; `rollover_rate = rollover_count / flight.n`, or `null` when `flight.n = 0`.
- **rhythm_breaks** counts non-rollover flight samples strictly greater than
  `max(rhythm_break_floor_us, rhythm_break_factor × median positive flight in the burst)`.
- **stall_gaps** counts gaps between adjacent captured L0 events in the burst that are at least
  `stall_gap_us` (the closing pause is not an internal gap). `max_gap_us` is the largest such adjacent
  gap, or 0 when fewer than two events exist.

`high_friction` is true when any of these holds, using the stored threshold values:

```text
(chars_inserted >= high_friction_min_chars_inserted and del_ins_ratio >= high_friction_del_ins_ratio)
or rewrite_count >= high_friction_rewrite_count
or undo_redo_oscillations >= high_friction_oscillations
or rhythm_breaks >= high_friction_rhythm_breaks
or stall_gaps >= high_friction_stall_gaps
```

### The committed DiffSnapshot shape

```json
{
  "schema": "stet.burst.v1",
  "burst_id": 17,
  "post_id": "p_…",
  "node_id": "n_…",
  "tx_first": 101,
  "tx_last": 104,
  "t_start_hw_us": 8421000,
  "t_end_hw_us": 9532000,
  "close_reason": "pause",
  "chars_inserted": 22,
  "chars_deleted": 9,
  "del_ins_ratio": 0.4090909090909091,
  "rewrite_count": 1,
  "undo_count": 0,
  "redo_count": 0,
  "undo_redo_oscillations": 0,
  "dwell": { "n": 12, "min_us": 48120, "p50_us": 70200, "p95_us": 121400, "max_us": 151000 },
  "flight": { "n": 11, "min_us": 83100, "p50_us": 148000, "p95_us": 302000, "max_us": 302000 },
  "rollover_count": 0,
  "rollover_rate": 0,
  "rhythm_breaks": 0,
  "stall_gaps": 0,
  "max_gap_us": 410000,
  "high_friction": false,
  "thresholds": { "pause_us": 4000000, "big_delete_chars": 20, "rewrite_window_us": 600000000,
    "stall_gap_us": 1500000, "rhythm_break_floor_us": 500000, "rhythm_break_factor": 2,
    "high_friction_min_chars_inserted": 40, "high_friction_del_ins_ratio": 0.5,
    "high_friction_rewrite_count": 3, "high_friction_oscillations": 2,
    "high_friction_rhythm_breaks": 3, "high_friction_stall_gaps": 2 }
}
```

`burst_id` and `thresholds` are injected by the store; the pure chunker returns every other field plus
the thresholds it used. Persisted rows are immutable. Re-running the chunker with the same ordered
inputs and stored thresholds MUST reproduce the same object apart from the store-assigned id.

## 6. WP1/WP2 test floor

WP1's Vitest suite uses synthetic timestamps and covers at least: a normal dwell; a positive flight; a
negative flight plus `rollover: true` when the next keydown precedes the previous keyup; repeat keys;
shift-modified typing; paste with `byte_length` and no text by default; opt-in clipboard text; explicit
undo/redo; IME composition exclusion; ring flush thresholds and an explicit overflow gap; the same
answer from same inputs; and an anchor surviving a split/merge/undo. It also proves that an id or enum
round-tripped through an Automerge merge is an `ImmutableString`, not a re-created plain string.

WP2's `cargo test` covers every closing trigger and every metric above with a seeded fixture, including
pause/node-jump precedence, strict `>` boundaries, a cross-burst pair excluded from distribution,
nearest-rank percentiles, zero-input nulls, rebuild equality, and zero LLM/network references in the
burst path.
