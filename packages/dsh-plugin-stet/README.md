# @stet/dsh-plugin-stet

Sole GUI & DeepSeek Harness (DSH) head for Stet `v8`. This package is a DSH bundle with a Host half
and a browser Client half. The browser never opens SQLCipher and never receives the vault key: it calls
the Host's authenticated `POST /api/stet-field` port (with `POST /api/stet` retained only when
`v8Field: false`), and the Host connects to the local `stet-vaultd` (`stet daemon`) Unix-socket daemon
which owns `<profile>/stet/vault.db` and `vault.key`.

## Installed surface (`v8` default)

- **Surface 1 — Always-Split Left Column (`src/v8-palette.js`):** Head 1-off Prompter above the
  vault-global **Essay Palette** (`mountV8EssayEditor`: single active vendored CodeMirror 6 +
  Automerge 3.5.0 + `@stet/trace` editor, debounced `save_essay_draft` persisting `automerge_doc`
  binary + DAG heads, live `ingest_trace` L0→L2 burst compilation, Active Mode profile selector
  [`Summoned` | `Drafting` | `Revising`], live `◈ Map` 2D Burst & Semantic Graph drawer, inline
  `margin_card_proposals`, `↑ Quote` / `📎 Attach` seam bridge, optional `.md` disk mirror via
  `POST /api/stet-essay`, and non-destructive Edition `Commit` / `settle_edition`).
- **Surface 2 — 4-Tab Field Console (`src/v8-console.js`):**
  1. **Field & Arrows** — DAG thread tree, Reader Mode, arrow canonize/prune/vote, provenance badges.
  2. **Burst & Semantic Map (`src/v8-burst-map.js`)** — Interactive 2D SVG map of L2 burst `snapshot`
     nodes, surviving `canon` vs. negative-space `ghost` `#meme` hubs, `dpo_pairs`, and Edition blocks.
  3. **Genesis Census v1** — 30 deterministic JCS prompts with direct answer drafting & graph linking.
  4. **Credo & `.stet.jsonl` Wire** — `Reanalyze Voice` (Taste Profile), Living Credo export, and peer
     `.stet.jsonl` verification/diff.
- **DSH Agent Tools (`host/v8-tools.js`, `host/composition-tools.js`):**
  - Automatic `<stet_collisions>` context hook on `turn/start` (3-way RRF + bi-temporal PPR).
  - Read/proposal tools: `stet_search`, `stet_walk`, `stet_context`, `stet_propose_margin_card`,
    `stet_propose_arrow`, `stet_taste_profile`, `stet_cognitive_profile`.
  - Explicit human-directed composition tools (`stet_composition_*`), tracked in
    `local_meta_json.agent_blocks` and signed on settle by the derived `human_accepted_ai` child actor.

## Host port

`Host` registers `POST /api/stet` with `auth: 'required'`. Envelope:
`{ "method", "params" }` → `{ "ok": true, "value" }` or `{ "ok": false, "error": { "code", "message" } }`.

Methods: `ping`, `state`, `createPost`, `cueTurn`, `prunePost`, `ingestPulse`. The exact shapes are in
[`docs/WP3_HOST_PORT.md`](../../docs/WP3_HOST_PORT.md). `state` carries posts, current nodes, edges and
burst rows. The Host creates or reuses a local human actor; it never accepts an author from the browser.

By default the vault is `<profile>/stet/vault.db` and the key is a generated 32-byte file with mode
0600 in the same directory (never a response or argv). Overrides: config `vaultPath`, `keyPath`,
`vaultKeyHex`, `sidecarPath`, `profileDir`; env `STET_VAULT_DB`, `STET_VAULT_KEY_HEX`,
`STET_VAULT_HOST_BIN`. The sidecar binary is built at `target/debug/stet-vault-host` for the workspace
install (not committed); a packaged host should build or carry it.

## DSH turn import

The Host half listens to `ctx.on('session/event')` (`host/dsh-import.js`). On every `turn/end` of a
non-subagent session it reads the turn's own events, extracts the human prompt (`user/message`
events with `source.kind === 'user'`; injected context is excluded) and the visible response text
across the tool-loop steps, and hands both to the Host-only `importDshTurn` RPC. Imports are
serialized per session, failures are logged with the store's code, and `config.dshImportEnabled =
false` removes the hook. Imported posts live on board `dsh`: the browser keeps that board out of
the main Stet thread, the taste corpus excludes it by default, and `agentState` still returns it so
the DSH read tools can find it.

## Build

`client.js` is generated from `src/client.js` by:

```sh
pnpm --filter @stet/dsh-plugin-stet build:client
```

Vite bundles CM6, Automerge 3.5.0 and `@stet/trace` into one ModuleLoader envelope while React stays
the host's `require('react')`. Automerge's WASM is base64-inlined for offline use, so the bundle is
about 5.5 MB. The build prints one `import.meta` warning from an unused Automerge browser-WASM branch.

## Essay mode

Essay mode edits a Markdown **file in place** in the DSH composer column while Stet records the editing trace.
It is a composer *takeover*, not a chat draft.

- **Entry.** The small **✎ Essay** button (`#stet-essay`, left of the composer tool row, per session) enters the
  mode. It reuses the last essay path remembered in `localStorage` (`dsh.stetEssay.lastPath`); if none is
  remembered it asks for an **absolute** path to a `.md`/`.markdown` file with `window.prompt`. The path is
  remembered only after the file opened successfully. If the remembered file is missing, the panel offers
  **Choose another file…**.
- **One Stet post per path.** `dsh.stetEssay.postByPath` maps the path to a post. The first open creates one
  root post from the file text; later opens reuse it (never a post per open). The editor is the same live
  CodeMirror 6 + Automerge + `@stet/pulse` composer as the document tabs, with keystroke pulses ingested into the
  post.
- **File ↔ post conflict rule.** On open the **file is the source of truth**: if the file still hashes to what
  this app last wrote, the post's text is loaded; if the file's sha256 differs (it was edited outside the app,
  or no hash was recorded yet), the file text is loaded and first written into the post as a new change against
  the post's current tx, so Stet keeps both versions and nothing on disk is overwritten. A notice says so.
- **Save.** The built-in **Save** appends a Stet change (`updatePost` against the captured `base_tx_id`;
  `stale_base` is shown and never retried) and then writes the file through the authenticated
  `POST /api/stet-essay` bridge: `{method:'write', params:{path, text, expectedHash}}`. The write is atomic
  (temp file in the same directory, renamed) and refused with `file_changed` if the file's sha256 no longer
  matches the hash read at open — an edit made outside the app is never silently clobbered. The Stet change is
  kept; the panel says the file was **not** written; reopen the mode to load the file (which then wins, see
  above). Save never clears the editor, its selection or undo history. A Stet-only save (file write failed)
  still asks for confirmation before Close. CRLF/CR files open in the editor as LF (CodeMirror's normal form)
  without looking edited, and Save restores the line endings the file was read with. Read and write are capped
  at 8 MiB.
- **Ask for feedback…** is a separate instruction field and **Request feedback** button. It is enabled only while
  the editor text equals the fully saved snapshot and no file-write conflict remains (otherwise it asks you to
  Save first), so the agent sees a real Stet tx. The prompt (built by `buildFeedbackPrompt` in
  `src/essay-model.js`) contains the optional focus, the essay
  title/path, the post id and `tx_id`, the full snapshot text, and an explicit *feedback only — do not edit the
  essay, the file, or the Stet post* boundary. It is sent through the session client
  (`ctx.sessions.binding(sessionId).session.prompt([...], 'queue')`), never through the chat composer; only the
  instruction field is cleared, and only after success. The editor stays mounted.
- **Leaving.** **Close essay** (or the composer's Cancel) returns to the stock composer; unsaved edits are
  confirmed before being discarded. Closing unpublishes the session's pending interaction. The normal chat
  draft is never read or written by Essay mode.
- **Reload / session switch.** Essay mode is memory-only (a `uiSession` pending interaction with precedence
  `-1`, below approvals and questions, elected through `conversation.composer` with chain priority `0`), so a
  page reload exits the mode; saved edits survive in the file and in Stet. Switching sessions and coming back,
  or a higher-precedence approval/question taking the column for a moment, keeps the open essay and its unsaved
  text until you close it or the plugin is disposed.

The file bridge's Host half is `host/essay-file.js` (`read` → `{path, text, sha256, size, mtimeMs}`); the
browser-side model is `src/essay-model.js` and the UI `src/essay-ui.js`.

## DSH Compatibility

`engines.dsh` is minor-locked (`^0.3.0-rc.4`) so same-minor RC/patch fixes apply automatically while
cross-minor breaking releases (e.g. `0.4.0`) require an explicit smoke test and lockstep bump across
`@stet/dsh-plugin-stet` and sibling `/Users/peterwei/wokshop/dsh/*` companion bundles. See
[`docs/DSH_COMPATIBILITY.md`](../../docs/DSH_COMPATIBILITY.md) for the full policy, seam checklist,
and upgrade ritual.

```sh
pnpm --filter @stet/dsh-plugin-stet check:dsh-compat
```

## Tests

```sh
node --test packages/dsh-plugin-stet/tests/*.test.mjs
cargo test -p stet-vault
```
