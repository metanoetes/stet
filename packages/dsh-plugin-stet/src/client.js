// Browser entry for the DSH module loader. The build bundles this file (plus the WP1 CM6/Automerge
// pulse stack and Automerge's wasm) into the single generated `client.js` next to package.json.
import { createPlugin } from './plugin.js'

window.__ModuleLoader__.load({
  id: '@stet/dsh-plugin-stet',
  factory(require) {
    // The Host module table owns React; the bundle must never carry a second copy of it.
    return createPlugin(require('react'))
  },
})
