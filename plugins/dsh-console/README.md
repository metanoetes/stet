# @stet/dsh-console

Lightweight Stet Console for DeepSeek Harness (DSH) — **zero CodeMirror, zero Automerge WASM** — with **two entry points**:

1. **Left Sidebar Menu (`Stet` → Main View):** Opens the full 4-tab Stet Console:
   - **Memome · Radial Hasse** — concentric Radial Hasse Astrolabe, focus cone, epigenetic flag controls, Subconscious Crawler Inbox triage, and chronology shifts
   - **Field & Arrows** — collapse-safe DAG thread tree and associative arrow curation
   - **Genesis Census v1** — 30 RFC 8785 JCS content-addressed onboarding prompts
   - **Credo & `.stet.jsonl` Wire** — Living Credo export, role-based Model Routing, and peer slice diffing
2. **Thread Right Side Panel (`Subgraph` header button or `+ → Stet subgraph`):** Opens a scoped **Thread Breakdown & Context Subgraph** tab (`stet-thread`) for the active conversation thread:
   - Interactive 4-band SVG subgraph of the thread's **Prompts (`P1..Pn`)**, **Bound Draft & settled blocks**, **Active `#meme` hubs** (including negative-space ghost cuts), and **1–2 hop Vault Context Collisions** (`walk_arrows` with `Context` / `Tensions` / `Lineage` / `Bridges` lenses)
   - Dedicated `Subgraph`, `Prompts`, `Draft` (with optional compact Burst Trajectory), and `Context` breakdown views using strictly bounded RPCs (zero full-vault `field_state` dumps)
   - Direct bridges to **Open Draft** (when `@stet/dsh-draft` is loaded) and **Full Console ↗** (main view)

Works standalone alongside `@stet/dsh-core` (even without `@stet/dsh-draft` installed). When `@stet/dsh-draft` is loaded, "Open in Draft" automatically bridges straight into the right panel.

## Build & Test

```sh
pnpm --filter @stet/dsh-console build:client
pnpm --filter @stet/dsh-console test
```
