// Browser entry for `@stet/dsh-cjk`.
//
// Installs:
//   1. Global React-safe DOM observer for DSH chat/readout surfaces.
//   2. `window.__STET_CJK_BRIDGE__` so sibling plugins (`@stet/dsh-draft`, `@stet/dsh-console`)
//      automatically render inline CJK ruby/popovers when `@stet/dsh-cjk` is loaded, while
//      degrading cleanly to plain text with zero overhead when `@stet/dsh-cjk` is omitted.

import { getSharedCjkClient, hasCjk, isCjkRune, toneOf } from './cjk-client.js'
import { buildRuneToUtf16Offsets, createCjkCm6ExtensionWith } from './cjk-cm6-factory.js'
import { installCjkDomObserver } from './cjk-dom.js'
import { getSharedCjkPopover } from './cjk-popover.js'
import { createCjkTextComponent, renderCjk } from './cjk-react.js'
import { ensureCjkStyles } from './cjk-styles.js'

export function createCjkBrowserPlugin() {
  return {
    apply(ctx) {
      const bridge = Object.freeze({
        version: 1,
        renderCjk,
        createCjkTextComponent,
        createCm6Extension: createCjkCm6ExtensionWith,
        buildRuneToUtf16Offsets,
        getSharedCjkClient,
        getSharedCjkPopover,
        ensureCjkStyles,
        hasCjk,
        isCjkRune,
        toneOf,
      })

      const prevBridge = typeof window !== 'undefined' ? window.__STET_CJK_BRIDGE__ : undefined
      if (typeof window !== 'undefined') {
        window.__STET_CJK_BRIDGE__ = bridge
        try {
          window.dispatchEvent(new CustomEvent('stet:cjk-bridge-changed', { detail: { bridge } }))
        } catch { /* ignore in minimal mocks */ }
      }

      let domObserver = null
      if (typeof document !== 'undefined' && document.body) {
        domObserver = installCjkDomObserver({ root: document.body })
      }

      const dispose = () => {
        if (domObserver) {
          domObserver.dispose()
          domObserver = null
        }
        if (typeof window !== 'undefined' && window.__STET_CJK_BRIDGE__ === bridge) {
          if (prevBridge === undefined) delete window.__STET_CJK_BRIDGE__
          else window.__STET_CJK_BRIDGE__ = prevBridge
          try {
            window.dispatchEvent(new CustomEvent('stet:cjk-bridge-changed', { detail: { bridge: null } }))
          } catch { /* ignore */ }
        }
      }

      if (typeof ctx?.effect === 'function') {
        ctx.effect(() => dispose, 'stet-cjk: dom observer & bridge')
      }
      return dispose
    },
  }
}

if (typeof window !== 'undefined' && window.__ModuleLoader__ && typeof window.__ModuleLoader__.load === 'function') {
  window.__ModuleLoader__.load({
    id: '@stet/dsh-cjk',
    factory() {
      return createCjkBrowserPlugin()
    },
  })
}
