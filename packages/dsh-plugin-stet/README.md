# @stet/dsh-plugin-stet

DeepSeek Harness GUI head for Stet. This package is a DSH bundle with a Host half and a browser
Client half. The browser never opens SQLCipher and never receives the vault key. It calls the Host's
authenticated `POST /api/stet` port; the Host spawns one `stet-vault-host` sidecar and owns the key.

## Installed surface

- `main` panel key **`stet`** and a **Stet** entry in `sidebar.panellist`.
- Nested posts rendered from `parent_post_id`; settled body text from node projections as Markdown.
- Reply, Prune (collapsed stub with children preserved), Cue Turn (creates an empty child post), edge
  flair pills, and Reader Mode.
- One active composer only. It sends canonical `stet.pulse.batch.v1` batches (a compact keydown/keyup
  subset) through `ingestPulse`; posting uses `createPost`. New-thread typing buffers its batch and
  binds it to the newly created root.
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

## Current WP3 constraints

- The composer is a textarea with a compact pulse capture, **not yet the full CM6 + Automerge +
  `@stet/pulse` editor stack**. It omits beforeinput/paste/undo/selection pulse kinds and ring
  backpressure. This is the main remaining WP3 gate gap.
- The host side derives bursts only from L0 pulse events (no L1 text-diff stream), so characters
  inserted/deleted stay zero and repeated same-node/same-tx/pause bursts can collide under the locked
  UNIQUE constraint. Real divergence will need L1 change events tied to pulse time.
- Derived bursts only store drafts with a live node anchor. Browser route behaviour is covered by
  Host/client tests and the mocked-route UI tests; the authenticated browser route has not been driven
  end-to-end yet.
- The local human actor is a domain-separated sha256 stub, not a secp256k1 identity. Keys live in a
  0600 local key file, not an OS keychain. Prune is immediate; edge flairs are display-only; all UI
  copy is English.

## Tests

```sh
node --test packages/dsh-plugin-stet/tests/*.test.mjs   # 23 tests
cargo test --workspace                                 # includes the sidecar binary/protocol gate
```
