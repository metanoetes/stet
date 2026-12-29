// Optional cross-plugin browser bridge between `@stet/dsh-console` and `@stet/dsh-draft`.
//
// `@stet/dsh-draft` registers `{ openDoc(docId) }` on mount. `@stet/dsh-console` inspects
// `hasDraftBridge()` / `subscribeDraftBridge()` so its "Open in Draft" action activates
// automatically whenever `@stet/dsh-draft` is installed and hides gracefully when absent.

const BRIDGE_KEY = '__STET_DRAFT_BRIDGE__'
const BRIDGE_EVENT = 'stet:draft-bridge-changed'

export function getDraftBridge() {
  if (typeof window === 'undefined') return null
  const bridge = window[BRIDGE_KEY]
  return bridge && typeof bridge.openDoc === 'function' ? bridge : null
}

export function hasDraftBridge() {
  return getDraftBridge() !== null
}

export function openDocInDraft(docId) {
  if (typeof docId !== 'string' || !docId) return false
  const bridge = getDraftBridge()
  if (!bridge) return false
  bridge.openDoc(docId)
  return true
}

export function registerDraftBridge(openDoc) {
  if (typeof window === 'undefined' || typeof openDoc !== 'function') {
    return () => {}
  }
  const bridge = Object.freeze({ version: 1, openDoc })
  const prev = window[BRIDGE_KEY]
  window[BRIDGE_KEY] = bridge
  try {
    window.dispatchEvent(new CustomEvent(BRIDGE_EVENT, { detail: { available: true } }))
  } catch { /* ignore in minimal mocks */ }
  return () => {
    if (window[BRIDGE_KEY] === bridge) {
      if (prev === undefined) delete window[BRIDGE_KEY]
      else window[BRIDGE_KEY] = prev
      try {
        window.dispatchEvent(new CustomEvent(BRIDGE_EVENT, { detail: { available: hasDraftBridge() } }))
      } catch { /* ignore */ }
    }
  }
}

export function subscribeDraftBridge(listener) {
  if (typeof window === 'undefined' || typeof listener !== 'function') {
    return () => {}
  }
  const handler = () => listener(hasDraftBridge())
  window.addEventListener(BRIDGE_EVENT, handler)
  return () => window.removeEventListener(BRIDGE_EVENT, handler)
}
