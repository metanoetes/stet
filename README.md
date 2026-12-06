# Stet

A local-first writing instrument. The draft is lossy; the trace is not.

You type prose into a Markdown editor. Every edit is recorded — including what you **deleted**,
what you cut, and what you rewrote — as a paragraph-anchored event log that never leaves the device.
The point is the negative space of writing: the sentences that were tried and abandoned are the ones
that carry the author's intent, and a normal editor throws them away.

Nothing is uploaded, synced, or shared. There is no account. The identity is generated silently on
first launch and the database is encrypted at rest.

## Status: Phases 1–2 complete, Phase 3 in progress (slice A of C)

Phase 1 is the instrumented editor plus the durable local store. Phase 2 is Layer 2 — the deterministic
burst chunker and the replay scrubber. Phase 3 adds the AI layers in three slices: **A (model access +
Settings) is done**, B (lineage extraction + taste profile) and C (Ghost View + L3 timeline) are next.

What works today:

- **Prose editor** — CodeMirror 6, Markdown, a prose theme, gutter dots on anchored paragraphs.
  Enter makes a paragraph break; Shift-Enter is a soft break.
- **Paragraph identity with lineage** — every paragraph has a persistent `node_id`. Split one with
  Enter and the tail records `parent_id` in the *same* Automerge change as the edit; backspace-join
  records `merged_into`; a whole-paragraph delete records `deleted` and is never confused with a merge.
  A cut and paste inside the session is a `move` with a parent.
- **Lossless Layer 1 events** — every change, plus the paragraph verdicts, appended to an encrypted
  SQLite index through a single-writer queue. An acknowledgement means *committed under
  `synchronous=FULL`*, and the badge will not say "Saved to this device" until it has one.
- **Deterministic bursts (Layer 2)** — raw edits grouped into bursts by pause, paragraph jump, Enter,
  paste, big delete or a proposal resolution, with friction metrics (delete:insert ratio, rewrite count,
  stall). Rebuilding them from `l1_events` alone must reproduce the incremental rows exactly; that is a
  test, as is the absence of any LLM or network code on the path.
- **Replay scrubber** — a bottom timeline with keystroke and burst zoom levels, high-friction marks, and
  read-only replay of any past point in the session. Returning to the frontier appends nothing.
- **Settings with model access** — AI is **off until you turn it on**. Local-first: Ollama on loopback
  with the installed-model list probed from `/api/tags`; OpenAI-compatible, Anthropic and Gemini available
  in the same panel with your own key. Keys go to the OS keychain, no command ever returns one to the
  renderer, and the default `cargo test` build links no HTTP client at all. Recovery-phrase export lives
  here, behind a confirm — never on first launch.
- **Silent identity** — BIP39 entropy sealed with XChaCha20-Poly1305 under a key held in the OS
  keychain, from which a NIP-06 root keypair (human) and a child keypair (default AI agent) derive.
  No prompt on first launch, no key UI. The recovery phrase is exportable from Settings only.
- **SQLCipher at rest** — the database will not open without its key and fails closed rather than
  falling back to plaintext.
- **Honest status** — `In memory`, `Saved to this device`, `Journal quarantined`, `Journal
  undecryptable`. There is deliberately no state between the first two, and the browser dev server can
  never reach the second.

The one path Phase 1 has not exercised: the real macOS Keychain and a rendered WebView window. Every
durability claim is proven with an injected key and an in-memory keystore instead.

## Run it

    npm install
    npm test                 # 188 tests, 19 files (pure logic, editor, lineage, storage)
    npm run journal-test     # 28 unit + 1 integration test, no webview compiled
    npm run dev              # browser only: in-memory, badge reads "In memory"
    npm run tauri dev        # desktop window, encrypted database on disk

`npm run build` type-checks (TypeScript 7) and builds the front end; `npm run tauri build -- --debug`
builds the desktop binary.

## Architecture: three layers

    Layer 1   immutable event log        Automerge change DAG + append-only SQLite index
    Layer 2   deterministic bursts       edit grouping by pause / jump / structure, zero LLM cost
    Layer 3   semantic lineages          async, cheap model, compresses bursts into "what became what"

Phase 1 builds Layer 1, Phase 2 builds Layer 2. Layer 3 is specified and unimplemented.

The split that matters: **the CRDT holds the document; SQLite holds the private apparatus.** Anything in
the merge structure replicates to every future collaborator and cannot be un-shared, so history,
lineages, margin threads and the author's profile stay local, behind typed commands. The document itself
carries only text, paragraph identity, and a minimal "this span came from an AI suggestion" mark.

## Invariants the code enforces

- **No agent ever writes the document.** The AI holds no Automerge actor; `assertNoAgentAuthors` fails
  closed on a change it cannot attribute.
- **Append-only is a trigger, not a convention** — `UPDATE`/`DELETE` on the event and change tables abort
  in SQLite.
- **Durability cannot be faked** — `DurableAck` is branded so it is constructible in exactly one module;
  the browser adapter physically cannot produce one (two `@ts-expect-error` tests prove forging fails).
- **Lineage is written at edit time**, because delete-versus-merge cannot be recovered afterwards: a
  deleted paragraph's cursor resolves onto its neighbour and *looks* like a merge.
- **The profile never deletes history** — resets and mutes are watermarks and states (Phase 3 spec).

## Documents

| file | what it is |
|---|---|
| `SPEC.md` | the product spec, authoritative |
| `docs/DECISIONS.md` | the binding rulings: 12 architecture calls, 3 guardrails, Phase 3/4 semantics |
| `docs/PROPOSAL.md` | the approved architecture: directory layout, SQLite DDL, Automerge schema, compatibility findings |
| `docs/PHASE1-NOTES.md` | what each slice actually did, with real commands and exit codes — including what failed |
| `docs/PHASE2-NOTES.md` | Layer 2: the chunker's ambiguity rulings, why every burst is reproducible, and what Phase 3 consumes |
| `docs/taste-profile.md` | Phase 3: structured traits, non-destructive resets, per-document scoping |
| `docs/margin-and-modes.md` | Phase 4: Modify semantics, staleness, Active-mode cooldowns |
| `docs/binding-provenance.md` | why the CodeMirror binding is original rather than a vendor, and the file-by-file comparison |

## Development conventions

- Pure logic is pure: `src/core/**` and `src-tauri/src/core/**` take no DOM, no Tauri, no network, and no
  clock — `now` is a parameter. That is the part that gets fuzzed.
- `cargo test` compiles no webview (`tauri` is behind a `desktop` feature), and no test reaches the OS
  keychain.
- Tests that can be faked are refused: the schema tests assert *rejections*, the fuzzes are seeded and
  printed, and the mutation that would make each one pass vacuously was checked by hand.
