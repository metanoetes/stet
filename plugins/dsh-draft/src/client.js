// Browser ModuleLoader entry for `@stet/dsh-draft`.
// Bundles CM6 + Automerge 3.5.0 WASM + @stet/trace into client.js; React stays host-owned.
import { createDraftPlugin } from './draft-plugin.js'

window.__ModuleLoader__.load({
  id: '@stet/dsh-draft',
  factory(require) {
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
    return createDraftPlugin(require('react'), { resolveReactDom })
  },
})
