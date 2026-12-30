# DeepSeek Harness (`dsh`) Compatibility Policy & Upgrade Ritual

## Verified Baseline

| Field | Value |
| --- | --- |
| Primary Host bundle | `@stet/dsh-core` (`plugins/dsh-core/package.json`) |
| Modular DSH plugins (lockstep) | `plugins/dsh-{core,draft,console,focus-monitor,cjk,brand}` |
| Declared `engines.dsh` | `^0.3.0-rc.4` (allows `>=0.3.0-rc.4 <0.4.0-0`, prereleases included) |
| Last verified `dsh` runtime | `0.3.0-rc.4` |
| Compatibility checker | `pnpm run check:dsh-compat` (`scripts/check-dsh-compat.mjs`) |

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
     any `plugins/dsh-*` package.
   - Enforced automatically by `scripts/tests/dsh-compat.test.mjs` (runs in
     `verify_stet.py` Gate 3c).
3. **Bump all 6 modular `@stet/dsh-*` plugins in lockstep.**
   - `@stet/dsh-core`, `@stet/dsh-draft`, `@stet/dsh-console`, `@stet/dsh-focus-monitor`,
     `@stet/dsh-cjk`, and `@stet/dsh-brand` share DOM selectors, `--dsw-*` tokens, and Cordis
     service/slot contracts. Keep their `engines.dsh` identical.
   - Verify lockstep status at any time:
     ```sh
     pnpm run check:dsh-compat
     ```
4. **Keep the vault and core engine strictly DSH-agnostic.**
   - `stet-ipc`, `stet-vault`, `stet-code`, `stet-mcp`, and `stet-cli` must never depend on DSH
     runtime packages or schemas. A DSH UI regression can affect only the browser/plugin head,
     never the SQLCipher vault or headless MCP/CLI hosts.

---

## DSH Seam Checklist (Audit on Every Minor Bump)

### 1. Host Seams (`plugins/dsh-{core,draft,cjk,focus-monitor,brand}/`)

| Seam | Files | What to verify |
| --- | --- | --- |
| `webServer.register` | `plugins/dsh-core/host/v8-route.js`, `plugins/dsh-draft/host/essay-file.js`, `plugins/dsh-cjk/host/cjk-route.js`, `plugins/dsh-focus-monitor/host.js` | Exact routes (`/api/stet-v8`, `/api/stet-essay`, `/api/stet-cjk`, `/api/focus-monitor`) mount with `auth: 'required'`, enforce same-origin checks, and cleanly unregister on `ctx.effect` dispose. |
| `tools.register` | `plugins/dsh-draft/host/composition-tools.js`, `plugins/dsh-core/host/v8-ontology.js` | `stet_composition` and `stet_field` register across active presets and dispose cleanly. |
| `systemPrompt.{section,context}` | `plugins/dsh-draft/host/composition-tools.js`, `plugins/dsh-core/host/v8-ontology.js` | `stet:composition` section/context and `stet:collisions` context inject without interpolating user prose. |
| `ctx.on('agent/pre-step')` | `plugins/dsh-draft/host/composition-tools.js`, `plugins/dsh-core/host/v8-ontology.js` | Pre-step hook (`{ prepend: true }`) receives `payload.messages` and session ID, preserves KV cache keys, and awaits `next()`. |
| `ctx.on('session/event')` | `plugins/dsh-core/host/dsh-import.js` | `{ global: true }` listener sees `turn/end`, `session.id`, `session.header` (`origin`, `delegationDepth`, `parentSession`), `session.inheritedEventCount`, `session.readEvents(from, to)`, `user/message` (`data.source.kind === 'user'`), and `assistant/message` (`data.message.content`). |
| `llm.prepareCall` + `agentDefaultModel` | `plugins/dsh-core/host/active-llm.js`, `plugins/dsh-core/index.js` | `llm.listProviders()`, `llm.prepareCall(callConfig, signal)` → `{ config, stream }`, `text-delta` / `finish` chunks, and `agentDefaultModel.currentSelection()`. |
| `profileContext` & `stetHost` | `plugins/dsh-core/index.js`, `plugins/dsh-draft/index.js`, `plugins/dsh-focus-monitor/host.js` | `ctx.get('profileContext')?.dir` resolves vault paths and Cordis `stetHost` service injects cleanly into sibling plugins. |

### 2. Browser Client & Slot Seams (`plugins/dsh-{draft,console,cjk,brand,focus-monitor}/`)

| Seam | Files | What to verify |
| --- | --- | --- |
| Module loader & shared React | `plugins/dsh-{draft,console,cjk}/src/client.js`, `vite.client.config.mjs` | `window.__ModuleLoader__.load({ id, factory(require) })` resolves host `react` and lazy `react-dom` on the same React major as `stet/package.json` (currently React 19). |
| `sidebarRight` / `sidebarRightTabs` | `plugins/dsh-draft/src/draft-plugin.js`, `plugins/dsh-console/src/console-plugin.js`, `plugins/dsh-draft/src/v8-palette.js` | `sidebarRightTabs.register`, `sidebarRight.registerCloseHandler`, `tabsIn`, `openTabIn`, `isExpanded`, `toggleExpanded`, `focus`, `mounted.getSnapshot()`, and `layout.selectPanel`. |
| UI Slots | `plugins/dsh-draft/src/draft-plugin.js`, `plugins/dsh-console/src/console-plugin.js` | `main`, `sidebar.panellist`, `sidebar.right.pane.tab`, `sidebar.right.pane.tab.title`, `conversation.session.header.actions`; fallback slots `conversation.chat.aside`, `conversation.input.overlay`, `conversation.input.left`. |
| Client `dsh.client.inject` list | `plugins/dsh-{draft,console}/package.json` | `@deepseek-ai/dsh-client-ui-{layout,sidebar,sidebar-right,conversation}` still exist and export expected services. |

### 3. Styling & DOM Seams

| Seam | Files | What to verify |
| --- | --- | --- |
| `--dsw-*` CSS tokens | `plugins/dsh-brand/{brand-core,client}.js`, `plugins/dsh-draft/src/v8-palette.js`, `plugins/dsh-console/src/v8-panel.js` | `--dsw-alias-*`, `--dsw-specific-*`, `--dsw-radius-*`, `--dsw-font-mono`, `--dsh-frame-top-clearance`, and `body[data-ds-dark-theme]`. |
| DOM data attributes | `plugins/dsh-draft/src/v8-palette.js`, `plugins/dsh-brand/client.js`, `plugins/dsh-focus-monitor/client.js`, `plugins/dsh-cjk/src/cjk-dom.js` | `[data-composer-input]`, `[data-composer-seat]`, `[data-composer-card]`, `[data-conversation-scroll]`, `[data-chat-turn]`, `[data-platform="darwin"]`. |

---

## Deliberate Minor-Upgrade Ritual (e.g. `0.3.x` → `0.4.0`)

Do **not** chase `-alpha.N` releases. Wait for a stable minor release (or late RC when a feature
is specifically needed), then run this 5-step sequence:

1. **Inspect upstream breaking guides first.**
   Read the newly installed DSH package's bundled upgrade guide (next to the `dsh` binary in
   `@deepseek-ai/dsh/docs/upgrade-guide/README.md`) and cross-check every entry since the last
   verified version against the Seam Checklist above.
2. **Test in an isolated profile without editing manifests yet.**
   Use DSH's exact-version exemption escape hatch to boot the 6 `@stet/dsh-*` plugins against
   the candidate DSH runtime:
   ```sh
   dsh --profile stet-upgrade-test --from-default-profile stet --dump-config >/dev/null
   # Grant profile-local exact-version exemptions in compatibility.json via:
   #   dsh plugin --profile stet-upgrade-test allow-version ...
   ```
3. **Run Stet's full verification suite and UI smoke test.**
   ```sh
   python3 .agents/skills/verify-stet/scripts/verify_stet.py
   ```
   Then launch the test profile (`dsh --profile stet-upgrade-test`) and exercise:
   - Stet Console (`Memome Map`, `Field & Arrows`, `Genesis Census`, `Credo & Wire`) + right-panel thread subgraph
   - Right-sidebar `Draft` tab open/edit/autosave/close and `↑ Quote` / `📎 Attach` into `[data-composer-input]`
   - Turn capture (`import_dsh_turn`) and `stet_composition` tool edit hot-reload
   - Standalone CJK annotations (`dsh-cjk`), focus monitor (`dsh-focus-monitor`), and branding (`dsh-brand`)
4. **Bump `engines.dsh` in lockstep across all 6 plugins:**
   ```sh
   node scripts/check-dsh-compat.mjs --bump '^0.4.0' --dry-run
   node scripts/check-dsh-compat.mjs --bump '^0.4.0'
   pnpm run check:dsh-compat
   ```
5. **Update the Verified Baseline table** at the top of this file and record the measured upgrade
   verification in `docs/STATUS.md`.
