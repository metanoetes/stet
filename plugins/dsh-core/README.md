# @stet/dsh-core

Host-only Stet engine plugin for DeepSeek Harness (DSH) — **0 KB browser bundle**.

Owns:
- Single `stet-vaultd` daemon lifecycle & authenticated `POST /api/stet-v8` route
- Passive DSH turn capture (`host/dsh-import.js`)
- `<stet_collisions>` turn injection & `stet_field` agent read/proposal tools (`host/v8-ontology.js`)
- Background semantic embedding backfill (`host/v8-embedder.js`)
- G1–G4 Active Mode orchestration & role-based model routing (`host/active-orchestrator.js`, `host/active-llm.js`)

Provides Cordis service `stetHost` so optional sibling plugins (`@stet/dsh-draft`, `@stet/dsh-console`, `@stet/dsh-focus-monitor`, `@stet/dsh-cjk`) compose cleanly without duplicating daemons.

Works standalone in DSH Web, TUI, and headless profiles.

## Test

```sh
pnpm --filter @stet/dsh-core test
```
