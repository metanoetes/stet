// Optional zero-overhead bridge to `@stet/dsh-cjk`.
//
// When `@stet/dsh-cjk` is installed and active in the browser, it publishes
// `window.__STET_CJK_BRIDGE__`. Sibling plugins (`@stet/dsh-draft`, `@stet/dsh-console`)
// call `renderCjk` or `createOptionalCjkCm6Extension` through this shim so:
//   - With `@stet/dsh-cjk` loaded: rich ruby annotations, gloss popovers, and CM6 marks activate.
//   - Without `@stet/dsh-cjk`: plain text / `[]` with zero extra bytes or runtime overhead.

export function getCjkBridge() {
  if (typeof window === 'undefined') return null
  const bridge = window.__STET_CJK_BRIDGE__
  return bridge && typeof bridge === 'object' ? bridge : null
}

/**
 * Render CJK ruby/popover spans when `@stet/dsh-cjk` is loaded, else return plain `text`.
 */
export function renderCjk(React, text, options = null) {
  if (typeof text !== 'string') return text
  const bridge = getCjkBridge()
  if (bridge && typeof bridge.renderCjk === 'function') {
    return bridge.renderCjk(React, text, options)
  }
  return text
}

/**
 * Attach CodeMirror 6 inline CJK ruby decorations when `@stet/dsh-cjk` is loaded, else `[]`.
 */
export function createOptionalCjkCm6Extension({ StateEffect, Decoration, ViewPlugin, ...options } = {}) {
  const bridge = getCjkBridge()
  if (bridge && typeof bridge.createCm6Extension === 'function') {
    try {
      return bridge.createCm6Extension({ StateEffect, Decoration, ViewPlugin, ...options })
    } catch {
      return []
    }
  }
  return []
}
