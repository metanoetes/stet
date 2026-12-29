# DeepSeek Harness (`dsh`) Compatibility Policy & Upgrade Ritual

## Verified Baseline

| Field | Value |
| --- | --- |
| Primary GUI bundle | `@stet/dsh-plugin-stet` (`packages/dsh-plugin-stet/package.json`) |
| Declared `engines.dsh` | `^0.3.0-rc.4` (allows `>=0.3.0-rc.4 <0.4.0-0`, prereleases included) |
| Last verified `dsh` runtime | `0.3.0-rc.4` |
| Companion local bundles (lockstep) | sibling `/Users/peterwei/wokshop/dsh/*` bundles linked in `~/.dsh/profiles/web/package.json` |
| Legacy prototype (frozen) | `integrations/dsh` (`dsh-stet`, `>=0.2.0 <0.3.0` — retired pre-v7 trace-only module) |

## Policy: Minor-Locked Range + Deliberate Minor Bumps

DeepSeek Harness (`@deepseek-ai/dsh`) is pre-1.0 and iterates rapidly with breaking UI, DOM,
React, slot, and Cordis service changes across minor release cycles. At profile install and boot,
`@deepseek-ai/dsh-app-boot` enforces `engines.dsh` alone (ignoring `@deepseek-ai/dsh*` peer ranges
whenever `engines.dsh` is present) using `semver.satisfies(runtimeVersion, range, { includePrerelease: true })`.

Stet follows four binding rules:

1. **Stay minor-locked on pre-1.0 DSH (`^0.3.0-rc.4` → `^0.3.0` → `^0.4.0`).**
   - Under `0.x` caret SemVer, `^0.3.0-rc.4` accepts same-minor RC and patch updates (`0.3.0-rc.5`,
     `0.3.0`, `0.3.1`) while **refusing cross-minor upgrades (`0.4.0-rc.1`, `0.4.0`)** until we
     explicitly test and opt in.
   - **Never** widen `engines.dsh` to an unbounded range (`>=0.3.0`, `*`) or cross-minor range
     (`>=0.3.0 <0.5.0`), and **never** use `workspace:` specifiers in `engines.dsh` (DSH rejects
     them as incompatible).
   - **Never** hard-pin forever to a bare exact RC (`0.3.0-rc.4`); exact pins block same-minor
     bugfixes, model-catalog (`pi-ai`) refreshes, and auth fixes without meaningfully reducing risk.
2. **Keep `engines.dsh` as the sole compatibility contract.**
   - Do not add `@deepseek-ai/dsh*` entries to `dependencies` or `peerDependencies` of
     `@stet/dsh-plugin-stet`.
   - Enforced automatically by `packages/dsh-plugin-stet/tests/dsh-compat.test.mjs` (runs in
     `verify_stet.py` Gate 3c).
3. **Bump `@stet/dsh-plugin-stet` and all local companion bundles in lockstep.**
   - Companion bundles (`@local/dsh-chat-columns`, `@local/dsh-stet-brand`,
     `@local/dsh-agent-mentions`, `@local/dsh-focus-monitor`, `@local/dsh-page-composer`,
     `@local/dsh-thread-bridge`, `@local/dsh-turn-threads`) share DOM selectors, `--dsw-*` tokens,
     and slot contracts with `@stet/dsh-plugin-stet`. Keep their `engines.dsh` identical.
   - Verify lockstep status at any time:
     ```sh
     pnpm --filter @stet/dsh-plugin-stet check:dsh-compat
     ```
4. **Keep the vault and core engine strictly DSH-agnostic.**
   - `stet-vaultd`, `stet-mcp`, and `stet-cli` must never depend on DSH runtime packages or
     schemas. A DSH UI regression can affect only the browser/plugin head, never the SQLCipher
     vault or headless MCP/CLI hosts.

---

## DSH Seam Checklist (Audit on Every Minor Bump)

### 1. Host Seams (`packages/dsh-plugin-stet/index.js`, `host/*.js`)

| Seam | Files | What to verify |
| --- | --- | --- |
| `webServer.register` | `index.js`, `host/route.js`, `host/v8-route.js`, `host/essay-file.js`, `host/cjk-route.js` | Exact routes (`/api/stet-v8`, `/api/stet-essay`, `/api/stet-cjk`, legacy `/api/stet`) mount with `auth: 'required'` and cleanly unregister on `ctx.effect` dispose. |
| `tools.register` | `index.js`, `host/composition-tools.js`, `host/arrow-tools.js` | `stet_composition` and `stet_field` register across active presets and dispose cleanly. |
| `systemPrompt.{section,context}` | `host/composition-tools.js` | `stet:composition` section/context and `stet:collisions` context inject without interpolating user prose. |
| `ctx.on('agent/pre-step')` | `host/composition-tools.js` | Pre-step hook (`{ prepend: true }`) receives `payload.messages`, `payload.modelSelection`, and session ID (`extractSessionIdFromExec`), and awaits `next()`. |
| `ctx.on('session/event')` | `host/dsh-import.js` | `{ global: true }` listener sees `turn/end`, `session.id`, `session.header` (`origin`, `delegationDepth`, `parentSession`), `session.inheritedEventCount`, `session.readEvents(from, to)`, `user/message` (`data.source.kind === 'user'`), and `assistant/message` (`data.message.content`). |
| `llm.prepareCall` + `agentDefaultModel` | `host/active-llm.js`, `index.js` | `llm.listProviders()`, `llm.prepareCall(callConfig, signal)` → `{ config, stream }`, `text-delta` / `finish` chunks, and `agentDefaultModel.currentSelection()`. |
| `profileContext` | `index.js` | `ctx.get('profileContext')?.dir` still resolves the profile directory for default vault placement. |

### 2. Browser Client & Slot Seams (`src/client.js`, `src/plugin.js`, `src/v8-palette.js`)

| Seam | Files | What to verify |
| --- | --- | --- |
| Module loader & shared React | `src/client.js`, `vite.client.config.mjs` | `window.__ModuleLoader__.load({ id, factory(require) })` resolves host `react` and lazy `react-dom` on the same React major as `stet/package.json` (currently React 19). |
| `sidebarRight` / `sidebarRightTabs` | `src/plugin.js`, `src/v8-palette.js` | `sidebarRightTabs.register`, `sidebarRight.registerCloseHandler`, `tabsIn`, `openTabIn`, `isExpanded`, `toggleExpanded`, `focus`, `mounted.getSnapshot()`, and `layout.selectPanel`. |
| UI Slots | `src/plugin.js`, `src/v8-palette.js` | `main`, `sidebar.panellist`, `sidebar.right.pane.tab`, `sidebar.right.pane.tab.title`, `conversation.session.header.actions`; fallback slots `conversation.chat.aside`, `conversation.input.overlay`, `conversation.input.left`, `conversation.composer` + `uiSession.registerPendingInteraction`. |
| Client `dsh.client.inject` list | `package.json` | `@deepseek-ai/dsh-client-ui-{layout,sidebar,sidebar-right,conversation,session}` still exist and export expected services. |

### 3. Styling, DOM & Companion Bundle Seams

| Seam | Files | What to verify |
| --- | --- | --- |
| `--dsw-*` CSS tokens | `src/plugin.js`, `src/v8-palette.js`, `dsh-stet-brand/client.js` | `--dsw-alias-*`, `--dsw-specific-*`, `--dsw-radius-*`, `--dsw-font-mono`, `--dsh-frame-top-clearance`, and `body[data-ds-dark-theme]`. |
| DOM data attributes | `src/v8-palette.js`, `dsh-chat-columns/client.js`, `dsh-stet-brand/client.js`, `dsh-focus-monitor/client.js` | `[data-composer-input]`, `[data-composer-seat]`, `[data-composer-card]`, `[data-stet-workbench-host]`, `[data-conversation-scroll]`, `[data-chat-turn]`, `[data-platform="darwin"]`. |

---

## Deliberate Minor-Upgrade Ritual (e.g. `0.3.x` → `0.4.0`)

Do **not** chase `-alpha.N` releases. Wait for a stable minor release (or late RC when a feature
is specifically needed), then run this 5-step sequence:

1. **Inspect upstream breaking guides first.**
   Read the newly installed DSH package's bundled upgrade guide (next to the `dsh` binary in
   `@deepseek-ai/dsh/docs/upgrade-guide/README.md`) and cross-check every entry since the last
   verified version against the Seam Checklist above.
2. **Test in an isolated profile without editing manifests yet.**
   Use DSH's exact-version exemption escape hatch to boot `@stet/dsh-plugin-stet` (and companion
   bundles) against the candidate DSH runtime:
   ```sh
   dsh --profile web-upgrade-test --from-default-profile web --dump-config >/dev/null
   # Grant profile-local exact-version exemptions in compatibility.json via:
   #   dsh plugin --profile web-upgrade-test allow-version ...
   ```
3. **Run Stet's full verification suite and UI smoke test.**
   ```sh
   python3 .agents/skills/verify-stet/scripts/verify_stet.py
   ```
   Then launch the test profile (`dsh --profile web-upgrade-test`) and exercise:
   - Stet main console (`Field & Arrows`, `Memome Map`, `Genesis Census`, `Credo & Wire`)
   - Right-sidebar `Draft` tab open/edit/autosave/close and `↑ Quote` / `📎 Attach` into `[data-composer-input]`
   - Turn capture (`import_dsh_turn`) and `stet_composition` tool edit hot-reload
   - Companion bundle layout & theme (`dsh-chat-columns`, `dsh-stet-brand`)
4. **Bump `engines.dsh` in lockstep across Stet and all companion bundles.**
   Preview first, then apply:
   ```sh
   node packages/dsh-plugin-stet/scripts/check-dsh-compat.mjs --bump '^0.4.0' --dry-run
   node packages/dsh-plugin-stet/scripts/check-dsh-compat.mjs --bump '^0.4.0'
   pnpm --filter @stet/dsh-plugin-stet check:dsh-compat
   ```
5. **Update the Verified Baseline table** at the top of this file and record the measured upgrade
   verification in `docs/STATUS.md`.
