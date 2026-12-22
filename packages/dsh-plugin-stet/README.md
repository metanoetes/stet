# @stet/dsh-plugin-stet

DeepSeek Harness GUI head for Stet. This package is a DSH bundle with a Host half and a browser
Client half. The browser never opens SQLCipher and never receives the vault key. It calls the Host's
authenticated `POST /api/stet` port; the Host spawns one `stet-vault-host` sidecar and owns the key.

## Installed surface

- `main` panel key **`stet`** and a **Stet** entry in `sidebar.panellist`.
- Nested posts rendered from `parent_post_id`; settled body text from node projections as Markdown.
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

## Build

`client.js` is generated from `src/client.js` by:

```sh
pnpm --filter @stet/dsh-plugin-stet build:client
```

Vite bundles CM6, Automerge 3.5.0 and `@stet/pulse` into one ModuleLoader envelope while React stays
the host's `require('react')`. Automerge's WASM is base64-inlined for offline use, so the bundle is
about 5.46 MB. The build prints one `import.meta` warning from an unused Automerge browser-WASM branch.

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
node --test packages/dsh-plugin-stet/tests/*.test.mjs   # 94 tests
cargo test --workspace                                 # includes the sidecar binary/protocol gate
```
