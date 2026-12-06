# Stet

A local-first prose writing harness: a dark writing room, a CodeMirror 6
Markdown editor, and an append-only trace of editor-boundary actions.
The draft is lossy; the trace is not.

The authoritative product spec lives in the sibling repo:
`../zine/PRODUCT.md`. This README covers Slice 1 through Slice 6.

## What exists now (Slice 1)

- CodeMirror 6 Markdown editor, no CodeMirror history. Undo goes through
  the trace (reversal events), never through a hidden edit stack.
- Every editor-boundary action — insert, delete, replace, paste, select,
  composition — is appended to a trace as a JSON event with a monotonic
  `seq`, a clock `t`, an `origin`, and full before/after spans.
- A trace panel lists events; a scrubber replays the document at any
  point in the trace (read-only while viewing the past).

## What exists now (Slice 2a: the journal)

- A Rust append-only journal (`src-tauri/src/journal.rs`): events are
  written one per line, `flush` + `fsync` on every append. Durable or it
  fails.
- On open, the journal is loaded and validated line by line. Blank lines
  are skipped; malformed lines, unknown `origin`/`kind`, or a `seq` that
  does not strictly increase quarantines the log at the last valid event.
- A quarantined log opens read-only on the valid prefix with status
  "Journal quarantined - read only"; Return to now does not re-enable
  writing into a poisoned log (we neither append past the garbage nor
  truncate it).
- A clean log restores the session: the document is replayed from the
  trace, seq allocation continues past the restored prefix, and the
  editor is editable at the frontier.
- The reversal field serializes as `reversalOf` (camelCase wire format).

## What exists now (Slice 2a.1: the Tauri host)

- A minimal Tauri 2 desktop host behind the optional Cargo feature
  `desktop`. The default build (`cargo test`) compiles without tauri —
  no webkit, wry, or gtk.
- Tauri commands: `journal_append(ev) -> {ackedSeq}`,
  `journal_load()`, `journal_init(password)`, and
  `journal_unlock(password)`.
- The UI's `detectHost()` checks for `window.__TAURI_INTERNALS__`;
  in a plain browser it returns `false`, so Vite sessions never claim
  durability.

## What exists now (Slice 2b: journal encryption)

- One local vault per journal. A random 32-byte data key is wrapped by
  a password using Argon2id (m=8192 KiB, t=2, p=1, 16-byte salt; params
  stored in the header) with XChaCha20-Poly1305. Neither the password
  nor the data key is ever written to disk in plaintext.
- On-disk format: the first line is `STET1 ` plus a compact JSON header
  (KDF params, salt, wrapped key). Each following line is standard
  base64 of (24-byte nonce ‖ ciphertext) — an authenticated
  XChaCha20-Poly1305 envelope of the same JSON event as the plaintext
  JSONL format.
- Every append is still `flush` + `fsync`; the append is acknowledged
  only after the envelope is durable.
- Dual-mode load: a file that does not start with `STET1 ` is read as
  the old plaintext JSONL, exactly as before. A vault file loads as
  `locked: true` until `unlock(password)` succeeds; a wrong password or
  corrupt header returns `undecryptable: true` and never deletes or
  truncates the file.
- First run on the desktop host shows a tiny password field ("Create");
  a locked vault shows "Unlock". Vite never shows either, because
  `detectHost()` is false there.
- No Keychain/escrow and no password recovery in this slice: a lost
  password means the journal is unreadable.

## What exists now (Slice 3: Ghosts)

- A Ghost is a display-time projection over writer deletions, not a
  separate capture and not a second log. There is no Ghost event kind
  and no `ghost` field on events; the projection is computed from the
  immutable trace by the pure `projectGhosts` function.
- Any event whose `deleted` text is at least the threshold — default
  12 characters — is a ghost candidate: deletes, replaces, paste-overs,
  composition replaces, and reversals that remove text (undo of an
  insert) all qualify.
- If a deletion is later reversed (a `reversal` event whose
  `reversalOf` points at it), the span is alive again and the Ghost is
  omitted from the projection.
- The threshold lives in an in-memory number input in the Ghosts panel;
  it is never persisted, never written to the journal, and changing it
  re-projects the whole corpus on the current events.

## What exists now (Slice 4: inspectable context)

- A pure compiler, `src/compile.ts`
  (`compileContext(events, {maxChars})`), builds the task-specific
  context a model would be allowed to see — from the pre-processed
  trace, never from the live draft alone. The trace is the source of
  truth; the draft is lossy.
- The compiled text is two sections: `## Manuscript` (the current
  `reduceTrace` reconstruction) and `## Process` (a bounded,
  origin-aware digest: Ghosts from `projectGhosts`, recent human
  inserts, pastes). It is never a raw JSONL dump.
- Paste stays paste: a paste is one labeled unit; no fake per-character
  typing history is invented. Selects and empty composition events do
  not appear in the digest at all.
- The digest is bounded by `DEFAULT_MAX_CHARS = 4000` characters
  (overridable per call). Overflow prefers recent items and drops
  composition before paste, ghosts, or human inserts; whatever does
  not fit is omitted with an honest `omitted N` count — truncation is
  never silent.
- The side panel shows a read-only Context preview the writer inspects
  before anything would be sent, with a Refresh button; it recompiles
  from the trace whenever the trace changes. Compiling appends no
  events and dispatches nothing into the editor.

## What exists now (Slice 5: BYOK proposals)

- Model text is a **proposal**, never a draft. Send compiles the
  context from the trace via `compileContext(events)` — never the live
  draft — and the reply is shown in a read-only proposal panel in the
  side panel, not in the editor.
- **Stet** applies the proposal as exactly one `origin: model`,
  `kind: replace` event covering the whole prior manuscript
  (`deleted` = prior `reduceTrace`, `inserted` = proposal text).
  Stetting is an explicit decision to let that text stand as the
  manuscript. Status stays **In memory** until the journal acks the
  append; there is no "Saved".
- **Discard** is not an event: it hides the proposal and appends
  nothing.
- A proposal carries the `baseSeq` it was compiled against. If the
  writer typed after it was made, stetting refuses (a visible "stale"
  error) and appends nothing; the writer can Discard. `stetProposal`
  in `src/proposal.ts` is pure and never mutates the events array.
- Send is enabled only when the writer has typed a non-empty key AND a
  non-empty endpoint into in-memory fields. The key input is
  password-style with `autocomplete="off"`; it is never persisted,
  never written to the trace, the journal, localStorage, a status
  message, or the console. Endpoint and model id are in-memory only
  too, with no defaults.
- `src/byok.ts` is a tiny OpenAI-compatible `fetch` to a
  chat/completions endpoint the writer types in full; no default host
  or vendor URL is ever invented. Failures are visible errors — no
  fake success.
- Tests inject a fake `complete(context)` into `createStet`; no test
  performs any network call.

## What exists now (Slice 6: My voice)

- `src/voice.ts` exports the pure `myVoice(events)`: the manuscript
  reconstructed by applying the trace with every `origin === "model"`
  event skipped. Human, system, import, external, undo, and redo
  events still apply. If the writer typed "hello" and then stetted a
  model replace to "world", My voice reads "hello". It never mutates
  the input.
- A compact in-memory **Writer prompt** textarea sits in the BYOK
  block (`autocomplete="off"`). When Send actually fires the request
  (after the frontier/quarantine guards), the writer-typed prompt is
  pushed onto an in-memory list; the model reply never is. Empty or
  whitespace-only prompts are not pushed. The prompt is recorded for
  My voice only — it is never sent, persisted, or journaled.
- The side panel has a read-only **My voice** section: a `pre`
  showing `myVoice(events)` (not a second editor, not contenteditable)
  and an ordered list of the prompts the writer actually typed.
  Prompts live only in memory for the session; the journal keeps the
  events, not the prompts.
- The Stet button now refuses when not at the frontier, quarantined,
  or read-only — the same guard Send already had — with a visible
  error in the shared `byokError` element. It does not replaceDoc,
  does not push an event, and does not hide the proposal. There is no
  model replace while scrubbing the past.

## Hosts: how the app runs

- **Vite dev server** (`npm run dev`) — the app runs entirely in the
  browser and everything is in memory: refresh loses the trace, no
  "Local" status, no journal on disk, no password field.
- **`cargo test`** (`npm run journal-test`) — the journal itself
  (append, load, quarantine, encrypt/unlock roundtrip, wrong password,
  malformed envelope) is exercised through the Rust library's own tests
  against temp files. It runs without the `desktop` feature; tauri is
  never compiled.
- **Tauri window** (`npm run tauri dev`) — a desktop window where the
  journal commands write to and read from a real encrypted journal file
  on local disk; only here does status read "Local".
  The journal file is the app data directory's `journal.jsonl`
  (platform app-data dir, e.g. `~/Library/Application Support/us.chiasm.stet`
  on macOS, `%APPDATA%\us.chiasm.stet` on Windows,
  `~/.local/share/us.chiasm.stet` on Linux). If the app data directory
  cannot be resolved, it falls back to `temp_dir/stet-dev.jsonl`.

## Status model

- **In memory** — events exist only in the running editor. This is the
  only state in a browser/Vite session, and it is the state right after
  a stet until the journal acks.
- **Local** — shown only when the journal has acknowledged a durable
  append covering the newest event.
- **Journal quarantined - read only** — corrupt tail; the valid prefix
  is restored read-only.
- **Journal undecryptable - read only** — wrong password or corrupt
  header; the file is kept and an empty read-only draft opens.
- There is deliberately no **Saved** status. Nothing is uploaded,
  synced, or shared anywhere.

## Non-goals (still)

- No social, sharing, or cloud features.
- No Compare/Share.
- No Keychain/escrow and no password-recovery path in this slice.
- BYOK fields are in-memory only this slice: the key, endpoint, and
  model id are never persisted.

## Run

    npm install
    npm run dev          # Vite dev server (in-memory only)
    npm test             # vitest (trace, replay, editor, ghosts, compile, proposal, voice)
    npm run journal-test # cargo test (journal append/load/quarantine/encryption, no tauri)
    npm run tauri dev    # Tauri window (encrypted journal on local disk)

Requires Rust for `journal-test` and the Tauri window.

Default ghost threshold: 12 deleted characters (`DEFAULT_MIN_CHARS`), in-memory only.

Default digest bound: 4000 characters (`DEFAULT_MAX_CHARS`), overflow
omitted with an honest count.
