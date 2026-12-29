// Browser ModuleLoader entry for `@stet/dsh-console` (pure React + SVG; zero CM6/WASM).
import { createConsolePlugin } from './console-plugin.js'

window.__ModuleLoader__.load({
  id: '@stet/dsh-console',
  factory(require) {
    return createConsolePlugin(require('react'))
  },
})
