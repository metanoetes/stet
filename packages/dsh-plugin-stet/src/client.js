// Browser entry for the DSH module loader. The build bundles this file (plus the WP1 CM6/Automerge
// pulse stack and Automerge's wasm) into the single generated `client.js` next to package.json.
import { createPlugin } from './plugin.js'

window.__ModuleLoader__.load({
  id: '@stet/dsh-plugin-stet',
  factory(require) {
    // The Host module table owns React and ReactDOM; the bundle must never carry a second copy.
    // `react-dom` is resolved lazily only when portalling into `[data-stet-workbench-host]` so
    // baseline factory contract tests that assert only `require('react')` at init stay green.
    let cachedReactDom
    const resolveReactDom = () => {
      if (cachedReactDom !== undefined) return cachedReactDom
      try {
        cachedReactDom = require('react-dom')
      } catch {
        cachedReactDom = null
      }
      return cachedReactDom
    }
    return createPlugin(require('react'), { resolveReactDom })
  },
})
