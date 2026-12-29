# @stet/dsh-draft

Right-panel traced writing studio for DeepSeek Harness (DSH):
- Native per-session `sidebarRight` `Draft` tab (`CodeMirror 6` + `Automerge 3.5.0` + `@stet/trace`)
- Atomic Markdown disk mirror (`POST /api/stet-essay`)
- Foreground `stet_composition` agent editing tools + `<stet_composition>` runtime context
- Live `◈ Map` burst drawer, Ghost Replay scrubber, and Unified Margin Attachment Rail

Composes cleanly with `@stet/dsh-core` (via Cordis `stetHost`), `@stet/dsh-console` (via `draft-bridge`), and optional `@stet/dsh-cjk` (via `cjk-bridge`).

## Build & Test

```sh
pnpm --filter @stet/dsh-draft build:client
pnpm --filter @stet/dsh-draft test
```
