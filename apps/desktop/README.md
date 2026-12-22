# `@stet/desktop` — Tier 1 `Stet.app` Runtime Supervisor & Desktop Shell

`@stet/desktop` powers **Tier 1 (`Stet.app`)** of the Stet distribution ladder (`docs/PROTOCOL.md` §1 & §4.3): a zero-terminal, double-clickable desktop experience that boots non-technical users straight into **Genesis Census v1**, the v8 Field, Essay writing mode, and Living Credo export/diff — while sharing the exact same encrypted SQLCipher vault (`vault.db`) and Unix domain socket (`vault.sock`) as `@stet/dsh-plugin-stet` (Tier 2) and `stet mcp` (Tier 3).

Built entirely on Node.js `>=20` built-in `node:*` modules with **zero external npm runtime dependencies**.

---

## Architecture

```text
                       Stet.app (Tauri v2 WebView / System Browser)
                                           │
                      http://127.0.0.1:<ephemeralPort>/?token=<32B>
                 (exchanged into HttpOnly; SameSite=Strict cookie + URL scrubbed)
                                           │
                         ┌─────────────────┴─────────────────┐
                         ▼                                   ▼
            Mode 1: Embedded DSH Runtime        Mode 2: Standalone LocalWebHost
          (pinned DSH + @stet/dsh-plugin-stet)     (built into @stet/desktop)
                         │                                   │
                         ├───────────────┬───────────────────┘
                         │               │
             POST /api/stet-v8    POST /api/stet-essay
                         │               │
                         ▼               ▼
                   vault.sock     Native File Bridge
             (stet daemon /       (atomic .md & .stet.jsonl,
              stet-vaultd)         SHA-256 expectedHash,
                   │               CRLF preservation,
                   ▼               OS file dialogs)
        <appDataDir>/vault/
        ├── vault.db   (SQLCipher v8)
        ├── vault.key  (0600, 32-byte hex)
        └── vault.sock (owner-only IPC)
```

### Key Modules

| File | Responsibility |
|---|---|
| `src/supervisor.mjs` | `DesktopSupervisor`: OS AppData bootstrap (`0700` `vault/`, `0600` `vault.key`), `stet` / `stet-vaultd` & `dsh` binary discovery, dual-runtime boot (Mode 1 `dsh` / Mode 2 `standalone`), health checks, `0600` lockfile, signal traps, and `SIGTERM` -> `SIGKILL` teardown. |
| `src/local-web-host.mjs` | Loopback-only (`127.0.0.1`) authenticated HTTP server serving `desktop-shell.html`, `/api/stet-v8` Unix-socket JSON-RPC proxy (closed UI allowlist), and `/api/stet-essay`. |
| `src/native-bridge.mjs` | Atomic local Markdown & `.stet.jsonl` bridge (`read`, `write`, `create`, `write_credo`, `pick_open`, `pick_save`, `list_workspace`, `list_recent`) with 8 MiB cap, SHA-256 optimistic concurrency (`file_changed`), CRLF preservation, and `~/Documents/Stet` workspace initialization. |
| `src/genesis-census.mjs` | Deterministic content-addressed **Genesis Census v1** (30 prompts across Tier 1 `staged`, Tier 2 `staged`, and Tier 3 `vault_only`), RFC 8785 (JCS) canonicalizer, `.stet.jsonl` / `Credo.md` public exporter, and `<slice_context trust="untrusted_peer">` Peer Credo diff engine. |
| `src/desktop-shell.html` | Self-contained desktop studio UI: first-launch Genesis Census v1 onboarding (Vote / State / Fork + `stet.trace.v1` pulse commitments), Field DAG browser, Essay file editor, and Living Credo export/diff. |
| `src/cli.mjs` | CLI launcher (`stet-desktop [--port 0] [--open] [--app-data <dir>] [--standalone] [--json]`). |
| `tauri.desktop.conf.json` | Tauri v2 bundler configuration (`productName: "Stet"`, `identifier: "us.chiasm.stet"`, `1200x820`, strict loopback CSP, `externalBin` sidecar). |
| `scripts/bundle-desktop.mjs` | Stages `stet` binary + target-triple sidecar, `@stet/dsh-plugin-stet`, desktop supervisor, and optional license-gated pinned DSH runtime into `dist-bundle/` with SHA-256 `bundle-manifest.json`. |

---

## Security Boundaries

1. **Key isolation:** `vault.key` (`0o600` inside `0o700` `vault/`) is passed to `stet daemon` / `stet-vaultd` **only** via child process environment (`STET_VAULT_KEY_HEX`), never in `argv`, URLs, logs, HTTP responses, or `supervisor.lock.json`.
2. **Loopback & Per-Launch Auth:** The HTTP host refuses non-loopback bind addresses, generates a fresh 32-byte cryptographic token per launch, exchanges `?token=` into an `HttpOnly; SameSite=Strict` cookie, immediately scrubs `?token=` from browser history via `history.replaceState`, and enforces constant-time token checks + same-origin `Origin` validation on all `POST` endpoints.
3. **Closed RPC Allowlist:** `/api/stet-v8` enforces a strict local-UI method allowlist (`export_recovery_phrase` and `shutdown` are unreachable over HTTP).
4. **Hard Privacy Closure:** `.stet.jsonl` and `Credo.md` exports include strictly `visibility = public` records, stripping Tier 3 `vault_only` nodes, `staged` drafts, and any arrow touching a non-public endpoint. Peer slices are evaluated under `<slice_context trust="untrusted_peer">`.

---

## Usage

```bash
# Run unit & integration test suite (pure Node >= 20)
node --test apps/desktop/tests/*.test.mjs

# Launch Stet Desktop locally (auto-opens browser)
node apps/desktop/src/cli.mjs --open

# Stage Tauri v2 desktop bundle & verify SHA-256 manifest
node apps/desktop/scripts/bundle-desktop.mjs --allow-missing-bin

# Stage with a pinned DSH bundle (enforces DSH license & exact version pin gate)
node apps/desktop/scripts/bundle-desktop.mjs \
  --with-dsh \
  --dsh-dir /path/to/pinned-dsh \
  --dsh-version 0.3.0-rc.4 \
  --confirm-dsh-license
```
