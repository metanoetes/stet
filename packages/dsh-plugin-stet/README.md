# @stet/dsh-plugin-stet

DeepSeek Harness GUI head for Stet. This package is a DSH bundle with a Host half and a browser
Client half. The browser never opens SQLCipher and never receives the vault key. It calls the Host's
authenticated `POST /api/stet` port; the Host spawns one `stet-vault-host` sidecar and owns the key.

## Installed surface

- `main` panel key **`stet`** (legacy composer/Essay surface) and **`stet-field`** (interactive v8 Field workspace), plus **Stet** and **Stet Field** entries in `sidebar.panellist`.
- **v8 Field workspace (`stet-field`, `POST /api/stet-v8`)** with three modes:
  1. **Field**: Collapsible causal/merge graph with `stet.trace.v1` authorship provenance badges (`traced · <N> bursts` vs baseline `signed`), per-node visibility controls (`vault_only`, `staged`, `public`), proposed arrow/node review actions (`Canonize` / `Prune` via `attest_standing`), and an inline **Quick v8 Composer** (`create_document` → `upsert_live_projection` → `settle_live_projections`).
  2. **Genesis Census**: Interactive 30-prompt onboarding across Tier 1 (*Calibration & Taste*), Tier 2 (*Foundations & Tensions*), and Tier 3 (*Inner Chamber*, `vault_only` by default), supporting **Vote** (`prefers` / `rejects`), **State**, and **Fork** response speeds.
  3. **Credo & Sync**: Render a portable **Living Credo** (`markdown` or signed `.stet.jsonl`, never exporting `vault_only` Tier 3 closures), and paste peer `.stet.jsonl` streams to **Diff Credos** (`diff_census`) or **Import Peer Slice** (`import_peer_jsonl`).
- Nested legacy posts rendered from `parent_post_id`; settled body text from node projections as Markdown.
- Reply, Prune (collapsed stub with children preserved), Cue Turn (creates an empty child post), edge
  flair pills, and Reader Mode.
- One active composer only: CodeMirror 6 with Markdown/history/line wrapping bound to an Automerge post
  document, with `@stet/pulse` attached for the live anchors and pulses. Settlement and posting use
  `createPost`; new-thread typing buffers its pulse batch until the created root supplies its id/node.
- Existing posts open in a document-tab dock and save through `updatePost` with a captured
  `base_tx_id`; stale-tab saves are rejected instead of overwriting newer text. **Inject document**
  pastes other Stet posts' text snapshots at the cursor in one undoable CM6 transaction.
- Live status keeps the burst count from the Host; a load failure shows a Retry state.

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

## Distributable binaries & MCP configuration

`@stet/dsh-plugin-stet` is publishable (`"private": false`) and resolves native binaries (`stet daemon` / `stet-vaultd` and `stet mcp` / `stet-mcp`) via `host/binary-resolver.js` in strict precedence:

1. Explicit config / env (`config.stetBin`, `STET_BIN`, `config.vaultdPath` / `config.daemonPath`, `STET_VAULTD_BIN`, `config.mcpPath`, `STET_MCP_BIN`).
2. Installed platform `optionalDependencies` (`@stet/bin-darwin-arm64`, `@stet/bin-darwin-x64`, `@stet/bin-linux-x64`, `@stet/bin-linux-arm64`, `@stet/bin-win32-x64`), scaffolded under `packages/stet-bin/` and populated via `node packages/stet-bin/stage-binaries.mjs`.
3. Plugin-bundled `bin/` directory.
4. `CARGO_TARGET_DIR` and workspace `target/{release,debug}`.
5. System `PATH`.

`cordis.patch.yml` configures both `@stet/dsh-plugin-stet` (`v8Field: true`) and `@deepseek-ai/dsh-mcp-client` (`serverName: stet`, `command: stet`, `args: ['mcp']`). Programmatic hosts can also call `buildDshMcpServerConfig()` from `@stet/dsh-plugin-stet/host/binary-resolver`.

## Build

`client.js` is generated from `src/client.js` by:

```sh
pnpm --filter @stet/dsh-plugin-stet build:client
```

Vite bundles CM6, Automerge 3.5.0 and `@stet/pulse` into one ModuleLoader envelope while React stays
the host's `require('react')`. Automerge's WASM is base64-inlined for offline use, so the bundle is
about 5.46 MB. The build prints one `import.meta` warning from an unused Automerge browser-WASM branch.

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

## Current limits

- The host side derives bursts only from L0 pulse events (no L1 text-diff stream), so characters
  inserted/deleted stay zero and repeated same-node/same-tx/pause bursts can collide under the locked
  UNIQUE constraint. Real divergence will need L1 change events tied to pulse time.
- Derived bursts only store drafts with a live node anchor. Browser route behaviour is covered by
  Host/client tests and the mocked-route UI tests; the authenticated browser route has not been driven
  end-to-end yet.
- The local human actor is a domain-separated sha256 stub, not a secp256k1 identity. Keys live in a
  0600 local key file, not an OS keychain. Prune is immediate; edge flairs are display-only; all UI
  copy is English. Reply pulses bind to the parent's existing node range, not the new child; Reader
  Mode unmounts the composer and retains only the text draft.

## Tests

```sh
node --test packages/dsh-plugin-stet/tests/*.test.mjs
node --test packages/dsh-plugin-stet/src/v8-field.test.mjs
cargo test --workspace                                 # includes the daemon/MCP/sidecar protocol gates
```
