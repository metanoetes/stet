// Bottom-Left Workbench Portal & Vault-Global Essay Palette (`src/v8-palette.js`).
//
// Two-surface user journey (Surface 1):
// - Vault-global Essay Palette shared across all DSH chat sessions (`createPaletteStore`).
// - Portals `<EssayWorkbench />` directly into `[data-stet-workbench-host]` (created by
//   `@local/dsh-chat-columns` in `[data-composer-seat]`) — Essay Composer, Thread, and Prompter
//   stay visible simultaneously (NO `conversation.composer` takeover and NO hide toggle).
// - When `[data-stet-workbench-host]` is absent, renders `<EssayWorkbench inlineDock />` directly
//   so the Essay Composer is always visible.
// - Mounts ONE live CodeMirror 6 + Automerge 3.5.0 + `@stet/trace` editor on the active essay tab,
//   with debounced autosave (`save_essay_draft`), trace outbox (`ingest_trace`), optional
//   `.md` file mirror (`/api/stet-essay`), Visibility pill (`🔒` / `📝` / `🌐`), non-destructive
//   `Commit` Edition Checkpoints (`settle_edition`), inline `v8` Margin Cards (`resolve_margin_card`),
//   and explicit `↑ Quote` / `📎 Attach Essay` seam bridge into `[data-composer-input]`.

import { HEAD_MODE_UNKNOWN, HEAD_MODE_V8 } from './head-mode.js'
import { createV8BurstMap } from './v8-burst-map.js'
import {
  MARGIN_ATTACHMENT_TYPES,
  buildParagraphMarginAttachments,
  composeEssayMarkdown,
  deriveEssayTitle,
  formatProvenanceBadge,
  isBurstSnapshotNode,
  isEssayNode,
  nodeProvenance,
  normalizeFieldState,
  orderedDocProjections,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
  proposedMarginCardsForDoc,
  sanitizePeerHandle,
  verifyPeerQuoteSubstring,
} from './v8-field.js'
import { callFieldHost } from './v8-panel.js'

export const PALETTE_ACTIVE_DOC_KEY = 'dsh.stetV8.activeDocId'
export const PALETTE_OPEN_TABS_KEY = 'dsh.stetV8.openTabIds'
export const PALETTE_UNPINNED_TABS_KEY = 'dsh.stetV8.unpinnedIds'
export const PALETTE_INHIBITED_LOCI_KEY = 'dsh.stetV8.inhibitedLoci'
export const LAYOUT_PRESET_KEY = 'dsh.chatColumns.layoutPreset'
export const LAYOUT_PRESET_WRITING = 'writing-focus'
export const LAYOUT_PRESET_CLASSIC = 'classic'
export const LAYOUT_PRESET_EVENT = 'dsh:layout-preset-changed'
export const DEFAULT_AUTOSAVE_MS = 600
export const DEFAULT_SYNC_POLL_MS = 900
export const DEFAULT_BURST_SILENCE_MS = 4100

export const HEAD_PROMPTER_GUARDRAIL =
  'Stet essay context (reply in chat, write/export files when asked, or call propose_margin_card on doc_id/target_block_id/anchor_tx_id for inline feedback):'

export function normalizeLayoutPreset(value) {
  return value === LAYOUT_PRESET_CLASSIC ? LAYOUT_PRESET_CLASSIC : LAYOUT_PRESET_WRITING
}

function readStoredLayoutPreset(storage) {
  try {
    const store = storage || (typeof window !== 'undefined' ? window.localStorage : null)
    if (!store || typeof store.getItem !== 'function') return LAYOUT_PRESET_WRITING
    const raw = store.getItem(LAYOUT_PRESET_KEY)
    if (raw === null) return LAYOUT_PRESET_WRITING
    return normalizeLayoutPreset(raw)
  } catch {
    return LAYOUT_PRESET_WRITING
  }
}

function writeStoredLayoutPreset(preset, storage) {
  const normalized = normalizeLayoutPreset(preset)
  try {
    const store = storage || (typeof window !== 'undefined' ? window.localStorage : null)
    if (store && typeof store.setItem === 'function') {
      store.setItem(LAYOUT_PRESET_KEY, normalized)
    }
  } catch {
    // ignore storage errors
  }
  if (typeof window !== 'undefined') {
    if (typeof window.__DSH_SET_LAYOUT_PRESET__ === 'function') {
      try { window.__DSH_SET_LAYOUT_PRESET__(normalized) } catch { /* ignore */ }
    } else if (typeof window.dispatchEvent === 'function') {
      const EventCtor = typeof window.CustomEvent === 'function'
        ? window.CustomEvent
        : typeof CustomEvent === 'function'
          ? CustomEvent
          : null
      if (EventCtor) {
        window.dispatchEvent(new EventCtor(LAYOUT_PRESET_EVENT, { detail: { preset: normalized } }))
      }
    }
  }
  return normalized
}

function escapePeerQuoteBody(text) {
  return String(text ?? '')
    .replace(/<\/?(peer_quote|self_echo|slice_context|stet_composition)\b/gi, (m) => m.replace('<', '&lt;'))
}

/**
 * Format a paragraph-anchored `CROSSOVER` or `SELF_ECHO` margin attachment for insertion into
 * `[data-composer-input]` (`↑ Pull into Thread`), pairing `[stet_ref ...]` with a fenced
 * `<peer_quote author="..." slice="..." node_id="..." trust="untrusted_peer">` or `<self_echo>`.
 */
export function formatPeerCollisionForThread({
  docId,
  title = 'Untitled essay',
  blockId = 'b_0',
  anchorTxId = 0,
  blockText = '',
  attachment,
} = {}) {
  const baseRef = formatHeadPrompterRef({
    mode: 'quote',
    docId,
    title,
    blockId,
    anchorTxId,
    text: blockText,
  })
  if (!attachment || typeof attachment !== 'object') return baseRef

  if (attachment.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER) {
    const handle = `@${sanitizePeerHandle(attachment.peer_label || attachment.slice_id)}`
    const sliceId = String(attachment.slice_id || 'peer')
    const nodeId = String(attachment.peer_node_id || '')
    const rawQuote = String(attachment.peer_quote || '').trim()
    const verified = attachment.peer_source_content
      ? verifyPeerQuoteSubstring(rawQuote, attachment.peer_source_content).verified
      : Boolean(rawQuote)
    const safeQuote = verified ? escapePeerQuoteBody(rawQuote) : ''
    const stanceLabel = attachment.subtype === 'fault_line' ? 'fault_line' : 'homology'
    return [
      baseRef,
      `<peer_quote author=${JSON.stringify(handle)} slice=${JSON.stringify(sliceId)} node_id=${JSON.stringify(nodeId)} trust="untrusted_peer" stance=${JSON.stringify(stanceLabel)} provenance=${JSON.stringify(`[peer: ${handle}]`)}>`,
      safeQuote,
      '</peer_quote>',
    ].join('\n')
  }

  const echoId = String(attachment.echo_node_id || 'ghost')
  const echoSource = String(attachment.echo_source || 'Prior draft')
  const safeEcho = escapePeerQuoteBody(String(attachment.echo_text || '').trim())
  return [
    baseRef,
    `<self_echo node_id=${JSON.stringify(echoId)} source=${JSON.stringify(echoSource)} provenance="[your canon]">`,
    safeEcho,
    '</self_echo>',
  ].join('\n')
}

/* ------------------------------------------- Seam Bridge Formatting & DOM */

/**
 * Build the structured, read-only reference inserted into DSH's Head Prompter `[data-composer-input]`.
 * Carries `doc_id`, `block_id` / `target_block_id`, and `anchor_tx_id` (`projection.updated_at`) so the
 * Right-Column agent can call `stet-mcp`'s `propose_margin_card` accurately.
 */
export function formatHeadPrompterRef({
  mode = 'quote',
  docId,
  title = 'Untitled essay',
  blockId = 'b_0',
  spanId = null,
  anchorTxId = 0,
  text = '',
}) {
  const safeDocId = String(docId || '')
  const safeBlockId = String(blockId || 'b_0')
  const safeSpanAttr = typeof spanId === 'string' && spanId.trim() ? ` span_id=${spanId.trim()}` : ''
  const safeAnchorTx = anchorTxId === undefined || anchorTxId === null ? 0 : anchorTxId
  const safeTitle = String(title || 'Untitled essay').replace(/[\r\n]+/g, ' ').trim()
  const kindLabel = mode === 'essay' ? 'essay_snapshot' : 'quoted_passage'
  const body = String(text || '').trim()

  return [
    HEAD_PROMPTER_GUARDRAIL,
    `[stet_ref kind=${kindLabel} doc_id=${safeDocId} block_id=${safeBlockId} target_block_id=${safeBlockId}${safeSpanAttr} anchor_tx_id=${safeAnchorTx} title=${JSON.stringify(safeTitle)}]`,
    '```markdown',
    body,
    '```',
  ].join('\n')
}

/**
 * Focus DSH's Head Prompter `[data-composer-seat] [data-composer-input]`, place caret at end, and
 * insert `formattedRef` via `document.execCommand('insertText', false, ...)` with clean DOM/textarea
 * and clipboard fallbacks.
 */
export function insertIntoHeadPrompter(
  formattedRef,
  doc = globalThis.document,
  win = globalThis.window,
) {
  const raw = String(formattedRef ?? '')
  if (!doc || typeof doc.querySelector !== 'function') {
    return { ok: false, reason: 'no_document' }
  }
  const input = doc.querySelector('[data-composer-seat] [data-composer-input]')
    || doc.querySelector('[data-composer-input]')

  if (!input) {
    try { void win?.navigator?.clipboard?.writeText?.(raw) } catch { /* ignore */ }
    return { ok: false, reason: 'input_not_found' }
  }

  const tag = String(input.tagName || '').toUpperCase()
  if (tag === 'TEXTAREA' || tag === 'INPUT') {
    const existing = typeof input.value === 'string' ? input.value : ''
    const sep = existing && !existing.endsWith('\n') ? '\n\n' : ''
    const nextValue = existing + sep + raw
    const proto = tag === 'TEXTAREA' ? win?.HTMLTextAreaElement?.prototype : win?.HTMLInputElement?.prototype
    const setter = proto && Object.getOwnPropertyDescriptor(proto, 'value')?.set
    if (typeof setter === 'function') setter.call(input, nextValue)
    else input.value = nextValue
    try { input.focus?.() } catch { /* ignore */ }
    try {
      const Ev = win?.Event || Event
      input.dispatchEvent(new Ev('input', { bubbles: true }))
    } catch { /* ignore */ }
    return { ok: true, method: 'input_value' }
  }

  // Contenteditable Lexical Head Prompter
  const beforeText = String(input.textContent || '')
  const sep = beforeText.trim() !== '' && !beforeText.endsWith('\n') ? '\n\n' : ''
  const toInsert = sep + raw

  try { input.focus?.() } catch { /* ignore */ }
  try {
    const selection = typeof win?.getSelection === 'function' ? win.getSelection() : null
    if (selection && typeof doc.createRange === 'function') {
      const range = doc.createRange()
      range.selectNodeContents(input)
      range.collapse(false)
      selection.removeAllRanges()
      selection.addRange(range)
    }
  } catch { /* ignore selection errors */ }

  let insertedViaExec = false
  if (typeof doc.execCommand === 'function') {
    try {
      const res = doc.execCommand('insertText', false, toInsert)
      if (res === true && String(input.textContent || '') !== beforeText) {
        insertedViaExec = true
      }
    } catch {
      insertedViaExec = false
    }
  }
  if (insertedViaExec) {
    return { ok: true, method: 'execCommand' }
  }

  // Fallback when execCommand is unsupported (e.g. JSDOM or restricted WebView):
  input.textContent = beforeText + toInsert
  try {
    const InEv = win?.InputEvent || win?.Event || Event
    input.dispatchEvent(new InEv('input', { bubbles: true, data: toInsert, inputType: 'insertText' }))
  } catch { /* ignore */ }
  return { ok: true, method: 'dom_fallback' }
}

/* ------------------------------------------- Shared Vault-Global Store */

function readJsonStorage(storage, key, fallback) {
  try {
    if (!storage || typeof storage.getItem !== 'function') return fallback
    const raw = storage.getItem(key)
    if (typeof raw !== 'string' || !raw) return fallback
    return JSON.parse(raw)
  } catch {
    return fallback
  }
}

function writeJsonStorage(storage, key, value) {
  try {
    if (!storage || typeof storage.setItem !== 'function') return
    storage.setItem(key, JSON.stringify(value))
  } catch {
    // Storage may be unavailable in private browsing or tests.
  }
}

export function createPaletteStore({ storage } = {}) {
  const backingStorage = storage !== undefined
    ? storage
    : (() => {
      try { return typeof window !== 'undefined' ? window.localStorage : null } catch { return null }
    })()

  let activeDocId = (() => {
    const saved = readJsonStorage(backingStorage, PALETTE_ACTIVE_DOC_KEY, null)
    return typeof saved === 'string' && saved ? saved : null
  })()
  let openTabIds = (() => {
    const saved = readJsonStorage(backingStorage, PALETTE_OPEN_TABS_KEY, [])
    return Array.isArray(saved) ? saved.filter((id) => typeof id === 'string' && id) : []
  })()
  const unpinnedIds = new Set(
    (readJsonStorage(backingStorage, PALETTE_UNPINNED_TABS_KEY, []) || [])
      .filter((id) => typeof id === 'string' && id),
  )
  const extraEssayIds = new Set(openTabIds)
  let inlineDockOpen = true
  let fieldState = null
  let fieldFetchInFlight = null
  let fieldFetchSeq = 0
  let essays = []
  let portalOwner = null
  const listeners = new Set()

  const persist = () => {
    writeJsonStorage(backingStorage, PALETTE_ACTIVE_DOC_KEY, activeDocId)
    writeJsonStorage(backingStorage, PALETTE_OPEN_TABS_KEY, openTabIds)
    writeJsonStorage(backingStorage, PALETTE_UNPINNED_TABS_KEY, [...unpinnedIds])
  }

  const notify = () => {
    for (const listener of [...listeners]) {
      try { listener() } catch { /* ignore */ }
    }
  }

  const recomputeEssays = (nextState) => {
    if (!nextState || !Array.isArray(nextState.nodes)) {
      essays = []
      return
    }
    const list = nextState.nodes
      .filter((node) => isEssayNode(node) || (!node.parent_id && extraEssayIds.has(node.id)))
      .slice()
      .sort((a, b) => (Number(a.created_at) || 0) - (Number(b.created_at) || 0)
        || String(a.id).localeCompare(String(b.id)))
    essays = list
    const knownIds = new Set(list.map((node) => node.id))

    // Auto-add pinned vault essays that weren't explicitly unpinned from the tab bar
    let tabsChanged = false
    const validTabs = openTabIds.filter((id) => knownIds.has(id))
    if (validTabs.length !== openTabIds.length) {
      openTabIds = validTabs
      tabsChanged = true
    }
    for (const node of list) {
      const local = parseLocalMeta(node)
      const shouldPin = local.pinned !== false && !unpinnedIds.has(node.id)
      if (shouldPin && !openTabIds.includes(node.id)) {
        openTabIds = [...openTabIds, node.id]
        tabsChanged = true
      }
    }
    if (activeDocId && !knownIds.has(activeDocId)) {
      activeDocId = openTabIds[0] || list[list.length - 1]?.id || null
      tabsChanged = true
    } else if (!activeDocId && (openTabIds.length > 0 || list.length > 0)) {
      activeDocId = openTabIds[0] || list[list.length - 1]?.id || null
      tabsChanged = true
    }
    if (tabsChanged) persist()
  }

  return {
    getSnapshot() {
      return {
        activeDocId,
        openTabIds,
        essays,
        essayCount: essays.length,
        inlineDockOpen,
        fieldState,
        portalOwner,
      }
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    setFieldState(rawState) {
      fieldFetchSeq += 1
      fieldState = rawState ? normalizeFieldState(rawState) : null
      recomputeEssays(fieldState)
      notify()
      return fieldState
    },
    fetchFieldState(fetcher, { force = false } = {}) {
      if (!force && fieldFetchInFlight) return fieldFetchInFlight
      const seq = ++fieldFetchSeq
      const promise = Promise.resolve()
        .then(() => fetcher(activeDocId))
        .then((raw) => {
          if (seq !== fieldFetchSeq) return fieldState
          fieldState = raw ? normalizeFieldState(raw) : null
          recomputeEssays(fieldState)
          notify()
          return fieldState
        })
        .finally(() => {
          if (fieldFetchInFlight === promise) fieldFetchInFlight = null
        })
      fieldFetchInFlight = promise
      return promise
    },
    openEssay(docId) {
      if (typeof docId !== 'string' || !docId) return
      extraEssayIds.add(docId)
      unpinnedIds.delete(docId)
      if (!openTabIds.includes(docId)) {
        openTabIds = [...openTabIds, docId]
      }
      activeDocId = docId
      inlineDockOpen = true
      if (fieldState && Array.isArray(fieldState.nodes) && fieldState.nodes.some((n) => n.id === docId)) {
        recomputeEssays(fieldState)
      }
      persist()
      notify()
    },
    unpinTab(docId) {
      if (typeof docId !== 'string' || !docId) return
      unpinnedIds.add(docId)
      const idx = openTabIds.indexOf(docId)
      if (idx !== -1) {
        const nextTabs = openTabIds.filter((id) => id !== docId)
        openTabIds = nextTabs
        if (activeDocId === docId) {
          activeDocId = nextTabs[Math.min(idx, nextTabs.length - 1)] || null
        }
      }
      persist()
      notify()
    },
    setInlineDockOpen(next) {
      const bool = Boolean(next)
      if (inlineDockOpen === bool) return
      inlineDockOpen = bool
      notify()
    },
    toggleInlineDock() {
      inlineDockOpen = !inlineDockOpen
      notify()
    },
    claimPortal(ownerId) {
      if (portalOwner === null || portalOwner === ownerId) {
        portalOwner = ownerId
        return true
      }
      return false
    },
    releasePortal(ownerId) {
      if (portalOwner === ownerId) {
        portalOwner = null
        notify()
      }
    },
  }
}

/* ---------------------------------------------------------- Workbench CSS */

const PALETTE_CSS = `
.stet-wb {
  position: relative;
  box-sizing: border-box;
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  min-height: 260px;
  min-width: 0;
  color-scheme: dark;
  border-radius: var(--dsw-radius-lg, 8px);
  background: var(--dsw-specific-input-major, var(--dsw-alias-bg-layer-2, rgb(44, 44, 46)));
  box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  overflow: hidden;
  overscroll-behavior: contain;
  font-size: 12.5px;
}
.stet-wb--inlineDock { margin: 8px 0; max-height: 62vh; }
.stet-wb-layoutToggle { display: inline-flex; align-items: center; border-radius: var(--dsw-radius-sm, 4px); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); background: rgba(0, 0, 0, 0.18); overflow: hidden; flex: none; }
.stet-wb-layoutBtn { border: 0; background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11px; line-height: 16px; padding: 2px 8px; cursor: pointer; white-space: nowrap; transition: background 120ms ease, color 120ms ease; }
.stet-wb-layoutBtn:hover { color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-layoutBtn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-active, rgba(255, 255, 255, 0.14)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); font-weight: 600; }
.stet-wb-canvasSplit { flex: 1 1 auto; min-height: 0; min-width: 0; display: flex; flex-direction: row; overflow: hidden; position: relative; }
.stet-wb--classic .stet-wb-canvasSplit { flex-direction: column; }
.stet-wb-prosePane { flex: 1 1 auto; min-width: 0; min-height: 0; display: flex; flex-direction: column; overflow: auto; overscroll-behavior: contain; }
.stet-wb--writingFocus .stet-wb-cmHost .cm-editor { font-size: 14.5px; line-height: 1.72; }
.stet-wb--writingFocus .stet-wb-cmHost .cm-scroller { padding: 18px clamp(16px, 3vw, 36px); }
.stet-wb--writingFocus .stet-wb-cmHost .cm-content { max-width: 68ch; width: 100%; margin: 0 auto; }
.stet-wb-marginRail { flex: 0 0 256px; width: 256px; max-width: 38%; border-left: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); background: rgba(24, 24, 27, 0.52); padding: 10px 8px; display: flex; flex-direction: column; gap: 8px; overflow-y: auto; overscroll-behavior: contain; box-sizing: border-box; }
.stet-wb--classic .stet-wb-marginRail { flex: 0 0 auto; width: 100%; max-width: none; max-height: 210px; border-left: 0; border-top: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); }
.stet-wb-marginRailHead { display: flex; align-items: center; justify-content: space-between; gap: 6px; font-size: 10.5px; letter-spacing: 0.02em; text-transform: uppercase; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); padding: 0 2px; }
.stet-wb-marginBlockGroup { display: flex; flex-direction: column; gap: 5px; }
.stet-wb-gutterPill { display: inline-flex; align-items: center; justify-content: space-between; gap: 6px; width: 100%; box-sizing: border-box; border: 0; border-radius: var(--dsw-radius-sm, 4px); padding: 3px 9px; background: rgba(255, 255, 255, 0.045); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11px; line-height: 16px; cursor: pointer; text-align: left; transition: opacity 160ms ease, background 120ms ease; }
.stet-wb-gutterPill:hover { background: rgba(255, 255, 255, 0.09); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-gutterPill[data-stet-burst-silenced="true"] { opacity: 0.45; }
.stet-wb-gutterPill[aria-expanded="true"] { background: rgba(255, 255, 255, 0.11); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-gutterBlockTag { font-size: 10px; opacity: 0.62; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; flex: none; }
.stet-wb-attachCard { padding: 8px 9px; border-radius: var(--dsw-radius-md, 6px); background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); display: flex; flex-direction: column; gap: 6px; font-size: 11.5px; }
.stet-wb-attachCard[data-stet-attach-subtype="fault_line"] { box-shadow: inset 0 0 0 .5px rgba(251, 191, 36, 0.36); }
.stet-wb-attachCard[data-stet-attach-type="SELF_ECHO"] { box-shadow: inset 0 0 0 .5px rgba(192, 132, 252, 0.34); }
.stet-wb-attachQuote { margin: 0; padding: 5px 8px; border-left: 2px solid rgba(148, 163, 184, 0.45); background: rgba(0, 0, 0, 0.22); border-radius: 0 var(--dsw-radius-xs, 3px) var(--dsw-radius-xs, 3px) 0; font-size: 11.5px; line-height: 1.48; white-space: pre-wrap; overflow-wrap: anywhere; }
.stet-wb-provBadge { display: inline-flex; align-items: center; padding: 1px 6px; border-radius: var(--dsw-radius-xs, 3px); font-size: 10px; font-weight: 600; }
.stet-wb-provBadge--peer { background: rgba(245, 158, 11, 0.16); color: rgb(251, 191, 36); box-shadow: inset 0 0 0 .5px rgba(245, 158, 11, 0.38); }
.stet-wb-provBadge--canon { background: rgba(52, 211, 153, 0.14); color: rgb(110, 231, 183); box-shadow: inset 0 0 0 .5px rgba(52, 211, 153, 0.34); }
.stet-wb-provBadge--bot { background: rgba(122, 170, 255, 0.15); color: rgb(147, 197, 253); box-shadow: inset 0 0 0 .5px rgba(122, 170, 255, 0.34); }
.stet-wb-attachActions { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
.stet-wb-graphDrawer { position: absolute; top: 38px; right: 0; bottom: 0; width: min(520px, 88%); z-index: 18; display: flex; flex-direction: column; background: rgba(18, 19, 23, 0.96); border-left: .5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16)); box-shadow: -8px 0 28px rgba(0, 0, 0, 0.45); overflow: auto; overscroll-behavior: contain; }
.stet-wb-graphDrawerHead { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 7px 10px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); background: var(--dsw-alias-bg-layer-1, rgb(31, 32, 36)); font-size: 12px; font-weight: 600; }
.stet-wb-btn { display: inline-flex; align-items: center; gap: 4px; border: 0; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); background: transparent; color: inherit; border-radius: var(--dsw-radius-sm, 4px); padding: 3px 8px; font: inherit; font-size: 11.5px; line-height: 16px; cursor: pointer; white-space: nowrap; flex: none; transition: background 120ms ease; }
.stet-wb-btn:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); }
.stet-wb-btn:disabled { opacity: .45; cursor: not-allowed; }
.stet-wb-btnPrimary { background: var(--dsw-alias-button-primary-fill, rgb(249, 250, 251)); color: var(--dsw-alias-label-primary-foreground, rgb(15, 17, 21)); box-shadow: none; font-weight: 600; }
.stet-wb-btnPrimary:hover:not(:disabled) { background: var(--dsw-alias-button-primary-hover, rgb(235, 238, 242)); }
.stet-wb-btnQuiet { box-shadow: none; background: transparent; }
.stet-wb-btnQuiet:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); }
.stet-wb-header { display: flex; align-items: center; flex-wrap: nowrap; gap: 6px; padding: 6px 10px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); overflow-x: auto; }
.stet-wb--classic .stet-wb-header { flex-wrap: wrap; row-gap: 4px; }
.stet-wb-titleGroup { display: flex; align-items: center; gap: 3px; min-width: 0; flex: 1 1 0%; }
.stet-wb-title { font-size: 13px; font-weight: 600; margin: 0; min-width: 0; flex: 0 1 auto; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stet-wb-switchBtn { display: inline-flex; align-items: center; justify-content: center; width: 22px; height: 22px; padding: 0; border: 0; border-radius: var(--dsw-radius-xs, 3px); background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 12px; line-height: 1; cursor: pointer; flex: none; transition: background 120ms ease, color 120ms ease; }
.stet-wb-switchBtn:hover, .stet-wb-switchBtn[aria-expanded="true"] { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-select { border: 0; border-radius: var(--dsw-radius-sm, 4px); padding: 2px 6px; height: 22px; background: transparent; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11px; cursor: pointer; flex: none; }
.stet-wb-select:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-iconBtn { display: inline-flex; align-items: center; justify-content: center; width: 22px; height: 22px; padding: 0; border: 0; border-radius: var(--dsw-radius-xs, 3px); background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 14px; line-height: 1; cursor: pointer; flex: none; transition: background 120ms ease, color 120ms ease; }
.stet-wb-iconBtn:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-iconBtn:disabled { opacity: .45; cursor: not-allowed; }
.stet-wb-drawer { padding: 6px 8px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); max-height: 180px; overflow-y: auto; overscroll-behavior: contain; display: flex; flex-direction: column; gap: 2px; }
.stet-wb-drawerItem { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 5px 8px; border-radius: var(--dsw-radius-sm, 4px); border: 0; background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 12px; text-align: left; cursor: pointer; }
.stet-wb-drawerItem:hover { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-drawerItem[data-active="true"] { background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); font-weight: 600; }
.stet-wb-drawerNew { color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); border-top: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); margin-top: 2px; padding-top: 6px; border-radius: 0 0 var(--dsw-radius-sm, 4px) var(--dsw-radius-sm, 4px); }
.stet-wb-moreMenu { padding: 6px 8px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); display: flex; flex-direction: column; gap: 4px; }
.stet-wb-moreRow { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 3px 4px; font-size: 11.5px; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); }
.stet-wb-formatBar { display: flex; align-items: center; flex-wrap: nowrap; gap: 2px; padding: 3px 8px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); overflow-x: auto; flex: none; }
.stet-wb-formatBtn { display: inline-flex; align-items: center; justify-content: center; min-width: 26px; height: 24px; padding: 0 5px; border: 0; border-radius: var(--dsw-radius-xs, 3px); background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 13px; line-height: 1; cursor: pointer; flex: none; transition: background 120ms ease, color 120ms ease; }
.stet-wb-formatBtn:hover { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-formatBtn:focus-visible { outline: 2px solid var(--dsw-alias-state-business-primary, rgb(122, 170, 255)); outline-offset: -2px; }
.stet-wb-formatBold { font-weight: 700; }
.stet-wb-formatItalic { font-style: italic; }
.stet-wb-formatStrike { text-decoration: line-through; }
.stet-wb-statusDot { width: 6px; height: 6px; border-radius: 999px; flex: none; background: rgba(148, 163, 184, 0.45); transition: background-color 180ms ease; }
.stet-wb-statusDot[data-stet-state="unsaved"] { background: rgba(251, 191, 36, 0.75); }
.stet-wb-statusDot[data-stet-state="saved"][data-stet-provenance="traced"] { background: rgba(52, 211, 153, 0.65); }
.stet-wb-visGroup { display: inline-flex; align-items: center; border-radius: 999px; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); overflow: hidden; }
.stet-wb-visBtn { border: 0; background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11px; padding: 2px 7px; cursor: pointer; }
.stet-wb-visBtn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-active, rgba(255, 255, 255, 0.14)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); font-weight: 600; }
.stet-wb-notice { padding: 5px 10px; font-size: 11.5px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); background: rgba(34, 197, 94, 0.12); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.stet-wb-error { padding: 5px 10px; font-size: 11.5px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); background: rgba(242, 90, 90, 0.12); color: var(--dsw-alias-state-error-primary, rgb(242, 90, 90)); display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.stet-wb-editorArea { flex: 1 1 auto; min-height: 0; display: flex; flex-direction: column; overflow: auto; overscroll-behavior: contain; }
.stet-wb-cmHost { flex: 1 1 auto; min-height: 140px; display: flex; flex-direction: column; }
.stet-wb-cmHost .cm-editor { flex: 1 1 auto; min-height: 140px; background: transparent; color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); font-size: 13.5px; line-height: 1.65; }
.stet-wb-cmHost .cm-editor.cm-focused { outline: none; }
.stet-wb-cmHost .cm-scroller { padding: 10px 12px; font-family: inherit; overflow: auto; overscroll-behavior: contain; }
.stet-wb-cmHost .cm-content { caret-color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); min-height: 120px; }
.stet-wb-cmHost .cm-placeholder { color: var(--dsw-alias-label-caption, rgb(129, 133, 140)); }
.stet-wb-cmHost .cm-cursor, .stet-wb-cmHost .cm-dropCursor { border-left-color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-cmHost .cm-selectionBackground, .stet-wb-cmHost .cm-content ::selection { background: color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(122, 170, 255)) 24%, transparent); }
.stet-wb-empty { flex: 1 1 auto; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; padding: 20px 14px; text-align: center; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); }
.stet-wb-cards { border-top: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); padding: 8px 10px; display: flex; flex-direction: column; gap: 6px; max-height: 190px; overflow-y: auto; overscroll-behavior: contain; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); }
.stet-wb-card { padding: 7px 9px; border-radius: var(--dsw-radius-md, 6px); background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); display: flex; flex-direction: column; gap: 4px; }
.stet-wb-cardMeta { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; font-size: 11px; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); }
.stet-wb-badge { padding: 1px 6px; border-radius: var(--dsw-radius-xs, 3px); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); font-size: 10.5px; font-weight: 600; }
.stet-wb-diff { font-size: 11.5px; padding: 4px 6px; border-radius: var(--dsw-radius-sm, 4px); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); overflow-wrap: anywhere; }
.stet-wb-textarea { width: 100%; box-sizing: border-box; min-height: 56px; padding: 5px 7px; border-radius: var(--dsw-radius-sm, 4px); border: 0; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); color: inherit; font: inherit; font-size: 12px; resize: vertical; }
.stet-wb-footer { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 6px; padding: 6px 10px; border-top: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); }
.stet-wb-seamBtns { display: flex; align-items: center; flex-wrap: wrap; gap: 5px; }
.stet-wb-memes { display: flex; align-items: center; flex-wrap: wrap; gap: 4px; min-width: 0; }
.stet-wb-memeChip { display: inline-flex; align-items: center; gap: 2px; border-radius: var(--dsw-radius-sm, 4px); padding: 1px 5px; font-size: 11px; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); }
.stet-wb-memeChip[data-status="proposed"] { box-shadow: none; border: .5px dashed var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.22)); opacity: .88; }
.stet-wb-memeAct { border: 0; background: transparent; color: inherit; cursor: pointer; padding: 0 2px; font-size: 11px; line-height: 1; opacity: .75; }
.stet-wb-memeAct:hover { opacity: 1; }
.stet-wb-memeInput { width: 108px; height: 21px; padding: 0 6px; border-radius: var(--dsw-radius-xs, 3px); border: .5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.18)); background: transparent; color: inherit; font: inherit; font-size: 11px; outline: none; }
.stet-wb-pill { display: inline-flex; align-items: center; gap: 5px; height: 24px; padding: 0 8px; border: 0; border-radius: var(--dsw-radius-sm, 4px); background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 12px; cursor: pointer; white-space: nowrap; }
.stet-wb-pill[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-ghost { border-top: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); padding: 8px 10px; display: flex; flex-direction: column; gap: 7px; max-height: 230px; overflow-y: auto; overscroll-behavior: contain; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); }
.stet-wb-ghostBar { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.stet-wb-ghostSlider { flex: 1 1 120px; accent-color: rgb(192, 132, 252); cursor: pointer; height: 4px; }
.stet-wb-ghostPreview { font-size: 11.5px; line-height: 1.5; padding: 6px 8px; border-radius: var(--dsw-radius-sm, 4px); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); max-height: 96px; overflow-y: auto; overscroll-behavior: contain; white-space: pre-wrap; overflow-wrap: anywhere; }
.stet-wb-ghostDel { background: rgba(244, 63, 94, 0.18); color: rgb(253, 164, 175); text-decoration: line-through; padding: 0 2px; border-radius: 2px; }
.stet-wb-ghostIns { background: rgba(16, 185, 129, 0.16); color: rgb(110, 231, 183); padding: 0 2px; border-radius: 2px; }
.stet-wb-ghostCuts { display: flex; flex-direction: column; gap: 5px; }
.stet-wb-ghostCutRow { display: flex; align-items: flex-start; justify-content: space-between; gap: 8px; padding: 5px 7px; border-radius: var(--dsw-radius-sm, 4px); background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46)); box-shadow: inset 0 0 0 .5px rgba(192, 132, 252, 0.25); font-size: 11.5px; }
.stet-wb-citeDrawer { border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); padding: 8px 10px; display: flex; flex-direction: column; gap: 6px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); }
.stet-wb-citeRow { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.stet-wb-citeInput { flex: 1 1 130px; height: 23px; padding: 0 7px; border-radius: var(--dsw-radius-sm, 4px); border: 0; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); color: inherit; font: inherit; font-size: 11.5px; outline: none; }
`

/**
 * Pure Ghost Replay & Negative-Space Cuts view-model builder for an essay.
 * Combines Automerge CRDT DAG frames & deleted anchor passages with v8 Edition snapshots,
 * L2 burst snapshots, and harvested `dpo_pairs` negative-space cuts.
 */
export function buildEssayGhostModel({
  activeDoc,
  liveText = '',
  state = null,
  burstGraphData = null,
  crdtGhost = null,
} = {}) {
  const currentText = String(liveText ?? '')
  const docId = activeDoc?.id || ''
  const checkpoints = []
  const seenFrameTexts = new Set()

  const crdtFrames = Array.isArray(crdtGhost?.frames) ? crdtGhost.frames : []
  for (let i = 0; i < crdtFrames.length; i += 1) {
    const frame = crdtFrames[i]
    if (!frame || typeof frame.body !== 'string') continue
    if (seenFrameTexts.has(frame.body)) continue
    seenFrameTexts.add(frame.body)
    checkpoints.push({
      id: `crdt:${frame.hash || i}`,
      kind: 'crdt',
      label: `CRDT #${frame.seq ?? i + 1}`,
      text: frame.body,
      sortTs: Number(frame.timeSec) > 0 ? Number(frame.timeSec) * 1000 : i + 1,
    })
  }

  const allNodes = [
    ...(Array.isArray(state?.nodes) ? state.nodes : []),
    ...(Array.isArray(burstGraphData?.burst_nodes) ? burstGraphData.burst_nodes : []),
  ]
  const seenNodeIds = new Set()
  const docSnapshots = []
  for (const n of allNodes) {
    if (!n || typeof n.id !== 'string' || seenNodeIds.has(n.id)) continue
    seenNodeIds.add(n.id)
    if (docId && n.parent_id !== docId) continue
    if (n.kind === 'snapshot') docSnapshots.push(n)
  }
  docSnapshots.sort((a, b) => (Number(a.created_at) || 0) - (Number(b.created_at) || 0))

  for (const snap of docSnapshots) {
    const meta = parseNodeMeta(snap)
    if (typeof meta.edition === 'number' && typeof snap.content === 'string' && snap.content.trim() !== '') {
      if (!seenFrameTexts.has(snap.content)) {
        seenFrameTexts.add(snap.content)
        checkpoints.push({
          id: `edition:${snap.id}`,
          kind: 'edition',
          label: `Edition ${meta.edition}`,
          text: snap.content,
          sortTs: Number(snap.created_at) || 0,
        })
      }
    } else if (isBurstSnapshotNode(snap)) {
      const b = meta.burst || {}
      const snapBody = typeof b.block_text === 'string' && b.block_text.trim() !== ''
        ? b.block_text
        : (typeof snap.content === 'string' && !snap.content.startsWith('[cut]') ? snap.content : '')
      if (snapBody && !seenFrameTexts.has(snapBody) && crdtFrames.length === 0) {
        seenFrameTexts.add(snapBody)
        checkpoints.push({
          id: `burst:${snap.id}`,
          kind: 'burst',
          label: `Burst #${(Number(b.burst_ord) || 0) + 1}`,
          text: snapBody,
          sortTs: Number(snap.created_at) || 0,
        })
      }
    }
  }

  checkpoints.sort((a, b) => a.sortTs - b.sortTs)
  const lastCheckpoint = checkpoints[checkpoints.length - 1]
  if (!lastCheckpoint || lastCheckpoint.text !== currentText) {
    checkpoints.push({
      id: 'live:head',
      kind: 'live',
      label: 'Live draft',
      text: currentText,
      sortTs: Number.MAX_SAFE_INTEGER,
    })
  } else {
    lastCheckpoint.label = `${lastCheckpoint.label} (Live)`
    lastCheckpoint.isLive = true
  }

  // Collect deduplicated negative-space cuts not currently present in `currentText`.
  const cuts = []
  const seenCuts = new Set()
  const pushCut = (rawText, source, detail = '') => {
    const clean = String(rawText ?? '')
      .replace(/^\[cut\]\s*−\s*/i, '')
      .trim()
    if (clean.length < 4) return
    if (currentText.includes(clean)) return
    const key = clean.toLowerCase()
    if (seenCuts.has(key)) return
    seenCuts.add(key)
    cuts.push({ text: clean, source, detail })
  }

  const crdtDeleted = Array.isArray(crdtGhost?.deletedPassages) ? crdtGhost.deletedPassages : []
  for (const item of crdtDeleted) {
    if (item && typeof item.text === 'string') {
      pushCut(item.text, 'crdt_cut', `Automerge block ${item.nodeId || ''}`.trim())
    }
  }

  const dpoPairs = [
    ...(Array.isArray(burstGraphData?.dpo_pairs) ? burstGraphData.dpo_pairs : []),
    ...(Array.isArray(state?.dpo_pairs) ? state.dpo_pairs : []),
  ]
  for (const pair of dpoPairs) {
    if (!pair || typeof pair.rejected_text !== 'string') continue
    pushCut(pair.rejected_text, pair.signal_source || 'dpo_pair', pair.signal_source || 'rewrite cut')
  }

  for (const snap of docSnapshots) {
    if (!isBurstSnapshotNode(snap)) continue
    const meta = parseNodeMeta(snap)
    const b = meta.burst || {}
    if (typeof b.deleted_text === 'string' && b.deleted_text.trim().length >= 4) {
      pushCut(b.deleted_text, 'burst_cut', `Burst #${(Number(b.burst_ord) || 0) + 1}`)
    } else if (typeof b.deleted_preview === 'string' && b.deleted_preview.trim().length >= 4) {
      pushCut(b.deleted_preview, 'burst_cut', `Burst #${(Number(b.burst_ord) || 0) + 1}`)
    } else if (typeof snap.content === 'string' && /^\[cut\]\s*−/i.test(snap.content)) {
      pushCut(snap.content, 'burst_cut', `Burst #${(Number(b.burst_ord) || 0) + 1}`)
    }
  }

  return { checkpoints, cuts }
}

/** Compute simple line-level diff segments between `historicalText` and `currentText`. */
export function diffGhostLines(historicalText, currentText) {
  const histLines = String(historicalText ?? '').split('\n')
  const currSet = new Set(String(currentText ?? '').split('\n').map((l) => l.trim()).filter(Boolean))
  const histSet = new Set(histLines.map((l) => l.trim()).filter(Boolean))
  const segments = []
  for (const line of histLines) {
    const trimmed = line.trim()
    if (!trimmed) {
      segments.push({ kind: 'same', text: '\n' })
    } else if (!currSet.has(trimmed)) {
      segments.push({ kind: 'removed_in_live', text: line })
    } else {
      segments.push({ kind: 'same', text: line })
    }
  }
  for (const line of String(currentText ?? '').split('\n')) {
    const trimmed = line.trim()
    if (trimmed && !histSet.has(trimmed)) {
      segments.push({ kind: 'added_in_live', text: line })
    }
  }
  return segments
}

function findWorkbenchHostElement(doc = globalThis.document, win = globalThis.window) {
  if (win && win.__DSH_WORKBENCH_HOST__ && win.__DSH_WORKBENCH_HOST__.isConnected !== false) {
    return win.__DSH_WORKBENCH_HOST__
  }
  if (doc && typeof doc.querySelector === 'function') {
    return doc.querySelector('[data-stet-workbench-host]')
  }
  return null
}

/**
 * Create the v8 Essay Palette & Workbench React components.
 */
export function createV8Palette(React, options = {}) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useRef, useState } = React
  const BurstSemanticMap = createV8BurstMap(React)
  const paletteStore = options.paletteStore || createPaletteStore({ storage: options.storage })
  const mountEditor = options.mountEditor
  const fetchImpl = options.fetchImpl
  const autosaveMs = Number.isFinite(options.autosaveMs) && options.autosaveMs >= 0
    ? options.autosaveMs
    : DEFAULT_AUTOSAVE_MS
  const burstSilenceMs = Number.isFinite(options.burstSilenceMs) && options.burstSilenceMs >= 0
    ? options.burstSilenceMs
    : DEFAULT_BURST_SILENCE_MS
  const syncPollMs = Number.isFinite(options.syncPollMs) && options.syncPollMs >= 0
    ? options.syncPollMs
    : (typeof globalThis.window !== 'undefined' && Number.isFinite(globalThis.window.__DSH_STET_SYNC_MS__)
      ? globalThis.window.__DSH_STET_SYNC_MS__
      : DEFAULT_SYNC_POLL_MS)
  const resolvePortal = () => {
    if (typeof options.createPortal === 'function') return options.createPortal
    if (typeof options.resolveReactDom === 'function') {
      const rd = options.resolveReactDom()
      if (rd && typeof rd.createPortal === 'function') return rd.createPortal.bind(rd)
    }
    return null
  }

  const callV8 = (method, params = {}) =>
    callFieldHost(method, params, fetchImpl === undefined ? globalThis.fetch : fetchImpl)

  function usePaletteSnapshot() {
    const [, bump] = useState(0)
    useEffect(() => paletteStore.subscribe(() => bump((n) => n + 1)), [])
    return paletteStore.getSnapshot()
  }

  function useWorkbenchHost() {
    const [hostEl, setHostEl] = useState(() => findWorkbenchHostElement())
    useEffect(() => {
      if (typeof window === 'undefined' || typeof document === 'undefined') return undefined
      const sync = () => {
        const found = findWorkbenchHostElement(document, window)
        setHostEl((prev) => (prev === found ? prev : found))
      }
      sync()
      window.addEventListener('dsh:workbench-host-changed', sync)
      const observer = typeof MutationObserver === 'function' && document.body
        ? new MutationObserver(sync)
        : null
      observer?.observe(document.body, { childList: true, subtree: true })
      return () => {
        window.removeEventListener('dsh:workbench-host-changed', sync)
        observer?.disconnect()
      }
    }, [])
    return hostEl
  }

  function MarginCardRow({ card, currentBlockText, busy, onResolve }) {
    const [editing, setEditing] = useState(false)
    const [modifiedText, setModifiedText] = useState(card.body || '')
    const isInlineEdit = card.action === 'INLINE_EDIT'
    const botBadge = formatProvenanceBadge({ authorRole: 'bot', model: card.model || card.kind || 'active' })

    return h('div', {
      className: 'stet-wb-card',
      'data-stet-v8-margin-card': card.card_id,
      'data-stet-v8-card-action': card.action || 'COMMENT',
      'data-stet-attach-type': MARGIN_ATTACHMENT_TYPES.AI,
    },
    h('div', { className: 'stet-wb-cardMeta' },
      h('span', { className: 'stet-wb-provBadge stet-wb-provBadge--bot', 'data-stet-provenance-badge': '' }, botBadge),
      h('span', { className: 'stet-wb-badge' }, isInlineEdit ? 'INLINE_EDIT' : 'COMMENT'),
      card.kind ? h('span', null, String(card.kind).replace(/_/g, ' ')) : null,
      card.target_block_id ? h('code', null, `block ${card.target_block_id}`) : null,
    ),
    card.rationale ? h('div', { style: { fontSize: '11.5px', opacity: 0.85 } }, card.rationale) : null,
    isInlineEdit && !editing
      ? h('div', { className: 'stet-wb-diff' },
        currentBlockText
          ? h(React.Fragment, null,
            h('span', { style: { opacity: 0.72 } }, `Current: “${currentBlockText}” → `),
            h('strong', null, `“${card.body || ''}”`))
          : h('strong', null, card.body || ''))
      : (!editing ? h('div', { style: { fontSize: '12px' } }, card.body || '') : null),
    editing
      ? h('div', { style: { display: 'flex', flexDirection: 'column', gap: '5px' } },
        h('textarea', {
          className: 'stet-wb-textarea',
          'aria-label': 'Modified block text',
          'data-stet-v8-card-textarea': card.card_id,
          value: modifiedText,
          disabled: busy,
          onChange: (event) => setModifiedText(event.target.value),
        }),
        h('div', { className: 'stet-wb-seamBtns' },
          h('button', {
            type: 'button',
            className: 'stet-wb-btn stet-wb-btnPrimary',
            'data-stet-v8-card-apply-modify': card.card_id,
            disabled: busy || modifiedText.trim() === '',
            onClick: async () => {
              const ok = await onResolve(card, 'modify', modifiedText)
              if (ok) setEditing(false)
            },
          }, 'Apply modification'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            disabled: busy,
            onClick: () => setEditing(false),
          }, 'Cancel')))
      : h('div', { className: 'stet-wb-seamBtns' },
        h('button', {
          type: 'button',
          className: 'stet-wb-btn stet-wb-btnPrimary',
          'data-stet-v8-card-accept': card.card_id,
          disabled: busy,
          onClick: () => { void onResolve(card, 'accept') },
        }, 'Accept'),
        h('button', {
          type: 'button',
          className: 'stet-wb-btn',
          'data-stet-v8-card-modify': card.card_id,
          disabled: busy,
          onClick: () => {
            setModifiedText(card.body || currentBlockText || '')
            setEditing(true)
          },
        }, 'Modify'),
        h('button', {
          type: 'button',
          className: 'stet-wb-btn',
          'data-stet-v8-card-dismiss': card.card_id,
          disabled: busy,
          onClick: () => { void onResolve(card, 'dismiss') },
        }, 'Dismiss')),
    )
  }

  function QuietAttachmentCard({ attachment, busy, onPull, onWire, onFork, onInhibit }) {
    const isCrossover = attachment.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER
    const [stance, setStance] = useState(
      isCrossover
        ? (attachment.subtype === 'fault_line' ? 'contradicts' : 'synthesizes')
        : 'supports',
    )
    const badgeClass = isCrossover
      ? 'stet-wb-provBadge stet-wb-provBadge--peer'
      : 'stet-wb-provBadge stet-wb-provBadge--canon'
    const quoteText = isCrossover ? attachment.peer_quote : attachment.echo_text

    return h('div', {
      className: 'stet-wb-attachCard',
      'data-stet-margin-attachment': attachment.id,
      'data-stet-attach-type': attachment.type,
      'data-stet-attach-subtype': attachment.subtype || '',
      'data-stet-attach-block': attachment.block_id,
      ...(isCrossover ? { 'data-stet-peer-trust': 'untrusted_peer' } : {}),
    },
    h('div', { className: 'stet-wb-cardMeta' },
      h('span', { className: badgeClass, 'data-stet-provenance-badge': '' }, attachment.provenance_badge),
      h('span', { className: 'stet-wb-badge' },
        isCrossover
          ? (attachment.subtype === 'fault_line' ? '⚡ fault line' : '≈ homology')
          : (attachment.subtype === 'ghost_cut' ? '👻 ghost' : '↺ self-echo')),
      attachment.block_id ? h('code', null, attachment.block_id) : null,
    ),
    attachment.reason || attachment.echo_source
      ? h('div', { style: { fontSize: '11px', opacity: 0.78 } }, attachment.reason || attachment.echo_source)
      : null,
    h('blockquote', { className: 'stet-wb-attachQuote', 'data-stet-attach-quote': attachment.id }, quoteText || ''),
    Array.isArray(attachment.memes) && attachment.memes.length > 0
      ? h('div', { className: 'stet-wb-memes' },
        attachment.memes.map((m) => h('span', { key: m, className: 'stet-wb-memeChip' }, `#${m}`)))
      : null,
    h('div', { className: 'stet-wb-attachActions' },
      h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnPrimary',
        'data-stet-margin-pull': attachment.id,
        disabled: busy,
        title: 'Insert anchored [stet_ref] + fenced quote into the Conversation Thread prompter',
        onClick: () => { void onPull(attachment) },
      }, '↑ Pull into Thread'),
      h('select', {
        className: 'stet-wb-select',
        'aria-label': 'Citation stance',
        'data-stet-margin-stance': attachment.id,
        value: stance,
        disabled: busy,
        onChange: (ev) => setStance(ev.target.value),
      },
      h('option', { value: 'supports' }, 'supports'),
      h('option', { value: 'contradicts' }, 'contradicts'),
      h('option', { value: 'synthesizes' }, 'synthesizes'),
      h('option', { value: 'quotes' }, 'quotes')),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn',
        'data-stet-margin-wire': attachment.id,
        disabled: busy,
        title: 'Create a signed associative arrow from this essay block to the quoted shard',
        onClick: () => { void onWire(attachment, stance) },
      }, '📎 Cite / Wire'),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn',
        'data-stet-margin-fork': attachment.id,
        disabled: busy,
        title: 'Create a counter-branch draft note in your own voice referencing this shard',
        onClick: () => { void onFork(attachment) },
      }, 'Fork'),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnQuiet',
        'data-stet-margin-inhibit': attachment.id,
        disabled: busy,
        title: 'Dismiss and inhibit crossovers on this (block / #meme) locus',
        onClick: () => { void onInhibit(attachment) },
      }, 'Inhibit'),
    ))
  }

  function EssayWorkbench({ inlineDock = false } = {}) {
    const snap = usePaletteSnapshot()
    const [layoutPreset, setLayoutPreset] = useState(() => readStoredLayoutPreset(options.storage))
    const [loading, setLoading] = useState(!snap.fieldState)
    const [busyAction, setBusyAction] = useState(null)
    const [saving, setSaving] = useState(false)
    const [dirty, setDirty] = useState(false)
    const [liveText, setLiveText] = useState('')
    const [editionBadge, setEditionBadge] = useState(null)
    const [notice, setNotice] = useState(null)
    const [error, setError] = useState(null)
    const [allDrawerOpen, setAllDrawerOpen] = useState(false)
    const [moreMenuOpen, setMoreMenuOpen] = useState(false)
    const [burstMapOpen, setBurstMapOpen] = useState(false)
    const [ghostOpen, setGhostOpen] = useState(false)
    const [ghostIdx, setGhostIdx] = useState(-1)
    const [ghostBurstGraph, setGhostBurstGraph] = useState(null)
    const [crdtGhost, setCrdtGhost] = useState({ frames: [], deletedPassages: [] })
    const [citeOpen, setCiteOpen] = useState(false)
    const [citeQuote, setCiteQuote] = useState('')
    const [citeTitle, setCiteTitle] = useState('')
    const [citeUrl, setCiteUrl] = useState('')
    const [citeStance, setCiteStance] = useState('stet:quotes')
    const [chatPinned, setChatPinned] = useState(false)
    const [pulseStats, setPulseStats] = useState({ batches: 0, events: 0, sent: 0, pending: 0, burstActive: false, error: null })
    const [peerSlices, setPeerSlices] = useState([])
    const [superpositions, setSuperpositions] = useState({})
    const [isTypingBurst, setIsTypingBurst] = useState(false)
    const [expandedMarginBlocks, setExpandedMarginBlocks] = useState(() => ({}))
    const [inhibitedLoci, setInhibitedLoci] = useState(() => {
      const saved = readJsonStorage(
        options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
        PALETTE_INHIBITED_LOCI_KEY,
        [],
      )
      return new Set(Array.isArray(saved) ? saved.filter((s) => typeof s === 'string' && s) : [])
    })

    const cmHostRef = useRef(null)
    const mountedEditorRef = useRef(null)
    const autosaveTimerRef = useRef(null)
    const burstSilenceTimerRef = useRef(null)
    const frozenMarginModelRef = useRef(null)
    const saveNowRef = useRef(null)
    const dirtyRef = useRef(false)
    const editEpochRef = useRef(0)
    const saveInFlightRef = useRef(null)
    const shreddingDocIdRef = useRef(null)
    const projectionsMapRef = useRef(new Map())
    const lastAgentRevRef = useRef(null)
    const syncInFlightRef = useRef(false)

    const loadedDetailDocIdRef = useRef(null)

    useEffect(() => {
      if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') return undefined
      const onPreset = (ev) => {
        const next = normalizeLayoutPreset(ev?.detail?.preset)
        setLayoutPreset((prev) => (prev === next ? prev : next))
      }
      window.addEventListener(LAYOUT_PRESET_EVENT, onPreset)
      return () => window.removeEventListener(LAYOUT_PRESET_EVENT, onPreset)
    }, [])

    const switchLayoutPreset = useCallback((nextPreset) => {
      const normalized = writeStoredLayoutPreset(nextPreset, options.storage)
      setLayoutPreset(normalized)
    }, [])

    const clearBurstSilenceTimer = useCallback(() => {
      if (burstSilenceTimerRef.current !== null) {
        clearTimeout(burstSilenceTimerRef.current)
        burstSilenceTimerRef.current = null
      }
    }, [])

    const markTypingBurstActivity = useCallback((active) => {
      clearBurstSilenceTimer()
      if (!active) {
        setIsTypingBurst(false)
        return
      }
      setIsTypingBurst(true)
      if (burstSilenceMs > 0) {
        burstSilenceTimerRef.current = setTimeout(() => {
          burstSilenceTimerRef.current = null
          setIsTypingBurst(false)
        }, burstSilenceMs)
        if (burstSilenceTimerRef.current && typeof burstSilenceTimerRef.current.unref === 'function') {
          burstSilenceTimerRef.current.unref()
        }
      }
    }, [burstSilenceMs, clearBurstSilenceTimer])

    useEffect(() => () => clearBurstSilenceTimer(), [clearBurstSilenceTimer])

    const refreshField = useCallback(async ({ force = false, docIdOverride } = {}) => {
      const targetDocId = docIdOverride !== undefined
        ? docIdOverride
        : paletteStore.getSnapshot().activeDocId
      try {
        const nextState = await paletteStore.fetchFieldState(
          (currentActiveId) => {
            const scopedDocId = docIdOverride !== undefined ? docIdOverride : (currentActiveId || targetDocId)
            return callV8('field_state', {
              scope: 'palette',
              ...(scopedDocId ? { active_doc_id: scopedDocId } : {}),
            })
          },
          { force },
        )
        const resolvedId = paletteStore.getSnapshot().activeDocId
        if (resolvedId && targetDocId && resolvedId === targetDocId) {
          loadedDetailDocIdRef.current = resolvedId
        }
        setError(null)
        return nextState
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return null
      } finally {
        setLoading(false)
      }
    }, [])

    useEffect(() => {
      void refreshField()
    }, [refreshField])

    // When switching to a different essay under palette-scoped `field_state`, fetch its child
    // blocks/snapshots/memes once so Ghost Replay and #meme chips reflect the active essay.
    useEffect(() => {
      const currentId = snap.activeDocId
      if (!currentId || !snap.fieldState) return
      if (loadedDetailDocIdRef.current === currentId) return
      loadedDetailDocIdRef.current = currentId
      void refreshField({ force: true, docIdOverride: currentId })
    }, [snap.activeDocId, Boolean(snap.fieldState), refreshField])

    const state = snap.fieldState
    const activeDoc = useMemo(() => {
      if (!state || !snap.activeDocId) return null
      return state.nodes.find((node) => node.id === snap.activeDocId) || null
    }, [state, snap.activeDocId])

    const activeProjections = useMemo(
      () => (state && activeDoc ? orderedDocProjections(state, activeDoc.id) : []),
      [state, activeDoc],
    )

    useEffect(() => {
      const byBlock = new Map()
      for (const proj of activeProjections) byBlock.set(proj.block_id, proj)
      projectionsMapRef.current = byBlock
    }, [activeProjections])

    const activeLocalMeta = useMemo(() => (activeDoc ? parseLocalMeta(activeDoc) : {}), [activeDoc])
    const activeCards = useMemo(
      () => (state && activeDoc ? proposedMarginCardsForDoc(state, activeDoc.id) : []),
      [state, activeDoc],
    )
    const activeBurstCount = useMemo(() => {
      if (!state || !activeDoc) return 0
      return (state.nodes || []).filter((n) => n && n.parent_id === activeDoc.id && isBurstSnapshotNode(n)).length
    }, [state, activeDoc])

    const activeMemes = useMemo(() => {
      if (!state || !activeDoc) return []
      const nodesById = new Map((state.nodes || []).map((n) => [n.id, n]))
      const familyIds = new Set([activeDoc.id])
      for (const n of state.nodes || []) {
        if (
          n
          && n.parent_id === activeDoc.id
          && (n.kind === 'block' || n.kind === 'trace_gloss' || isBurstSnapshotNode(n))
        ) {
          familyIds.add(n.id)
        }
      }
      const out = []
      const seen = new Set()
      for (const a of state.arrows || []) {
        if (!a || a.status === 'pruned' || a.valid_until) continue
        if (a.role !== 'associative' || a.type !== 'tagged_with') continue
        if (!familyIds.has(a.source_id)) continue
        const aMeta = parseArrowMeta(a)
        if (aMeta.origin === 'negative_space_cut' || aMeta.survived === false) continue
        const meme = nodesById.get(a.target_id)
        if (!meme || meme.kind !== 'meme' || seen.has(meme.content)) continue
        seen.add(meme.content)
        out.push({ label: meme.content, status: a.status, arrowId: a.id, memeId: meme.id })
      }
      return out
    }, [state, activeDoc])

    const clearAutosaveTimer = () => {
      if (autosaveTimerRef.current !== null) {
        clearTimeout(autosaveTimerRef.current)
        autosaveTimerRef.current = null
      }
    }

    const saveDraftForActive = useCallback(async () => {
      clearAutosaveTimer()
      const handle = mountedEditorRef.current
      if (!handle || !activeDoc) return null
      const docId = activeDoc.id
      if (shreddingDocIdRef.current === docId) return null

      const startEpoch = editEpochRef.current
      const blocks = handle.getBlocks()
      const fullText = handle.getText()
      const amSnap = typeof handle.getAutomergeSnapshot === 'function'
        ? handle.getAutomergeSnapshot()
        : null
      const blockMoves = typeof handle.getBlockMoves === 'function'
        ? handle.getBlockMoves()
        : null
      const title = deriveEssayTitle(fullText, activeLocalMeta.title || 'Untitled essay')
      const localMetaPatch = {
        essay: true,
        pinned: true,
        title,
        ...(blockMoves && Object.keys(blockMoves).length > 0 ? { block_moves: blockMoves } : {}),
      }

      const runSave = async () => {
        setSaving(true)
        try {
          const res = await callV8('save_essay_draft', {
            doc_id: docId,
            blocks,
            ...(amSnap?.headHash ? { head_hash: amSnap.headHash } : {}),
            ...(amSnap?.automergeDocBase64 ? { automerge_doc_base64: amSnap.automergeDocBase64 } : {}),
            local_meta: localMetaPatch,
          })
          if (res && Array.isArray(res.blocks)) {
            const nextMap = new Map()
            for (const b of res.blocks) {
              if (b && typeof b.block_id === 'string') nextMap.set(b.block_id, b)
            }
            projectionsMapRef.current = nextMap
          }
          if (editEpochRef.current === startEpoch) {
            dirtyRef.current = false
            setDirty(false)
          }

          await refreshField({ force: true })
          return res
        } catch (err) {
          setError(err && err.message ? err.message : String(err))
          return null
        } finally {
          setSaving(false)
        }
      }

      const savePromise = runSave()
      saveInFlightRef.current = savePromise
      savePromise.finally(() => {
        if (saveInFlightRef.current === savePromise) {
          saveInFlightRef.current = null
        }
      })
      return savePromise
    }, [activeDoc, activeLocalMeta, refreshField])

    saveNowRef.current = saveDraftForActive

    // Keep the host bridge informed of whichever composition tab is currently active in the GUI.
    useEffect(() => {
      if (!activeDoc?.id) return
      void callV8('set_active_composition', { doc_id: activeDoc.id }).catch(() => {})
    }, [activeDoc?.id])

    // Flush any in-flight typing immediately before the user focuses or submits the DSH prompt box
    // so `<stet_composition>` injection and `stet_composition` tool calls never see stale prose,
    // AND attach lightweight Prompt-Grade `@stet/trace` (`dsh-slot`) to `[data-composer-input]` (`WP-B`).
    useEffect(() => {
      if (typeof document === 'undefined') return undefined
      const resolvePrompterEl = (target) =>
        (target && typeof target.closest === 'function' ? target.closest('[data-composer-input]') : null)
      const isInsidePrompter = (target) => Boolean(resolvePrompterEl(target))

      let attachedEl = null
      let traceSession = null
      let fallbackCleanup = null
      let promptBatches = []
      let fallbackSeq = 0

      const detachPromptSensor = () => {
        if (traceSession && typeof traceSession.detach === 'function') {
          try { traceSession.detach() } catch { /* ignore */ }
        }
        if (typeof fallbackCleanup === 'function') {
          try { fallbackCleanup() } catch { /* ignore */ }
        }
        traceSession = null
        fallbackCleanup = null
        attachedEl = null
        promptBatches = []
      }

      const readPrompterText = (el) => {
        if (!el) return ''
        const tag = String(el.tagName || '').toUpperCase()
        if (tag === 'TEXTAREA' || tag === 'INPUT') return String(el.value || '')
        return String(el.textContent || '')
      }

      const bindPromptSensor = (el) => {
        if (!el || el === attachedEl) return
        detachPromptSensor()
        attachedEl = el
        promptBatches = []
        if (typeof options.attachPromptTrace === 'function') {
          try {
            traceSession = options.attachPromptTrace(el, {
              docId: 'dsh_prompt_draft',
              adapter: 'dsh-slot',
              sink: (batch) => {
                promptBatches.push(batch)
                return true
              },
            })
            return
          } catch {
            traceSession = null
          }
        }
        // Lightweight pure-JS DOM fallback when running unbundled in Node/JSDOM tests:
        const fallbackEvents = []
        const nowUs = () => Math.round((typeof performance !== 'undefined' ? performance.now() : Date.now()) * 1000)
        const onKd = (ev) => {
          if (!ev || ev.key === 'Enter' && !ev.shiftKey) return
          fallbackSeq += 1
          fallbackEvents.push({
            seq: fallbackSeq,
            hw_ts_us: nowUs(),
            kind: 'keydown',
            payload: {
              clock_source: 'performance_fallback',
              key: String(ev.key || ''),
              code: String(ev.code || ''),
              repeat: Boolean(ev.repeat),
              is_composing: Boolean(ev.isComposing),
              modifiers: {
                alt: Boolean(ev.altKey),
                ctrl: Boolean(ev.ctrlKey),
                meta: Boolean(ev.metaKey),
                shift: Boolean(ev.shiftKey),
              },
              typing_key: String(ev.key || '').length === 1 && !ev.metaKey && !ev.ctrlKey && !ev.altKey,
              flight_us: null,
              rollover: false,
            },
          })
        }
        el.addEventListener('keydown', onKd)
        fallbackCleanup = () => {
          el.removeEventListener('keydown', onKd)
          if (fallbackEvents.length > 0) {
            promptBatches.push({ events: fallbackEvents.splice(0, fallbackEvents.length) })
          }
        }
      }

      const flushPromptSensor = (el) => {
        if (!el) return
        const promptText = readPrompterText(el).trim()
        if (traceSession && typeof traceSession.flush === 'function') {
          try { traceSession.flush('blur') } catch { /* ignore */ }
        } else if (typeof fallbackCleanup === 'function') {
          try { fallbackCleanup() } catch { /* ignore */ }
          attachedEl = null
        }
        const batchesToSend = promptBatches.splice(0, promptBatches.length)
        if (promptText && batchesToSend.length > 0) {
          void callV8('stage_prompt_trace', {
            prompt_text: promptText,
            batches: batchesToSend,
          }).catch(() => {})
        }
      }

      const onFocusIn = (event) => {
        const prompterEl = resolvePrompterEl(event.target)
        if (prompterEl) {
          bindPromptSensor(prompterEl)
          if (dirtyRef.current) {
            void saveNowRef.current?.()
          }
        }
      }
      const onKeyDown = (event) => {
        const prompterEl = resolvePrompterEl(event.target)
        if (
          prompterEl
          && event.key === 'Enter'
          && !event.shiftKey
          && !event.isComposing
        ) {
          if (dirtyRef.current) {
            void saveNowRef.current?.()
          }
          flushPromptSensor(prompterEl)
        }
      }
      document.addEventListener('focusin', onFocusIn, true)
      document.addEventListener('keydown', onKeyDown, true)
      return () => {
        detachPromptSensor()
        document.removeEventListener('focusin', onFocusIn, true)
        document.removeEventListener('keydown', onKeyDown, true)
      }
    }, [])

    // Poll lightweight `composition_sync` revision state so edits made by the DSH agent via
    // `stet_composition` (`replace`, `write`, `replace_block`, `create`) appear live in CM6.
    useEffect(() => {
      if (syncPollMs <= 0) return undefined
      let cancelled = false

      const checkSync = async () => {
        if (cancelled || syncInFlightRef.current) return
        syncInFlightRef.current = true
        try {
          const res = await callV8('composition_sync', {})
          if (cancelled || !res || typeof res.agent_revision !== 'number') return
          if (typeof res.pinned_chat_doc_id === 'string' || res.pinned_chat_doc_id === null) {
            const snapNow = paletteStore.getSnapshot()
            setChatPinned(Boolean(res.pinned_chat_doc_id && res.pinned_chat_doc_id === snapNow.activeDocId))
          }
          if (lastAgentRevRef.current === null) {
            lastAgentRevRef.current = res.agent_revision
            return
          }
          if (res.agent_revision <= lastAgentRevRef.current) return
          lastAgentRevRef.current = res.agent_revision

          const nextState = await refreshField({ force: true })
          if (cancelled || !nextState) return

          const currentSnap = paletteStore.getSnapshot()
          const targetDocId = (typeof res.active_doc_id === 'string' && res.active_doc_id)
            ? res.active_doc_id
            : currentSnap.activeDocId
          if (!targetDocId) return

          if (currentSnap.activeDocId !== targetDocId) {
            paletteStore.openEssay(targetDocId)
            return
          }

          if (!dirtyRef.current) {
            const docNode = nextState.nodes.find((node) => node.id === targetDocId)
            if (!docNode) return
            const nextProjs = orderedDocProjections(nextState, targetDocId)
            const nextMap = new Map()
            for (const proj of nextProjs) nextMap.set(proj.block_id, proj)
            projectionsMapRef.current = nextMap
            const nextText = composeEssayMarkdown(docNode, nextProjs)
            mountedEditorRef.current?.applyExternalText?.(nextText, nextProjs)
            setLiveText(nextText)
          }
        } catch {
          // Ignore quietly on mock vaults or transient disconnects.
        } finally {
          syncInFlightRef.current = false
        }
      }

      void checkSync()
      const timer = setInterval(() => { void checkSync() }, syncPollMs)
      const onWinFocus = () => { void checkSync() }
      if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
        window.addEventListener('focus', onWinFocus)
      }
      return () => {
        cancelled = true
        clearInterval(timer)
        if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
          window.removeEventListener('focus', onWinFocus)
        }
      }
    }, [refreshField])

    // Refresh field_state shortly after pulse batches land so compiled burst nodes & #meme chips update live.
    useEffect(() => {
      if (!pulseStats.sent) return undefined
      const t = setTimeout(() => { void refreshField() }, 220)
      return () => clearTimeout(t)
    }, [pulseStats.sent, refreshField])

    // Refresh Ghost Scrubber CRDT history & burst_graph cuts whenever Ghost Replay is open.
    useEffect(() => {
      if (!ghostOpen || !activeDoc?.id) return undefined
      let cancelled = false
      const handle = mountedEditorRef.current
      if (handle && typeof handle.getGhostHistory === 'function') {
        setCrdtGhost(handle.getGhostHistory())
      }
      void callV8('burst_graph', { doc_id: activeDoc.id })
        .then((res) => { if (!cancelled && res) setGhostBurstGraph(res) })
        .catch(() => {})
      return () => { cancelled = true }
    }, [ghostOpen, activeDoc?.id, liveText, pulseStats.sent])

    const ghostModel = useMemo(
      () => buildEssayGhostModel({
        activeDoc,
        liveText,
        state,
        burstGraphData: ghostBurstGraph,
        crdtGhost,
      }),
      [activeDoc, liveText, state, ghostBurstGraph, crdtGhost],
    )

    // Load verified peer slices (`list_peer_slices`), cross-slice superposition diffs, and chromatin
    // `inhibit` flags for the active essay (best-effort; degrades cleanly on mock/older hosts).
    useEffect(() => {
      if (!activeDoc?.id) return undefined
      let cancelled = false
      void (async () => {
        try {
          const listed = await callV8('list_peer_slices', { include_records: true, limit: 120 })
          if (cancelled) return
          const slices = Array.isArray(listed?.slices) ? listed.slices : []
          setPeerSlices(slices)
          if (slices.length > 0) {
            const supMap = {}
            for (const sl of slices.slice(0, 4)) {
              if (!sl?.slice_id) continue
              try {
                const sup = await callV8('compute_superposition', { slice_a: 'solo', slice_b: sl.slice_id })
                if (!cancelled && sup && typeof sup === 'object') supMap[sl.slice_id] = sup
              } catch { /* ignore */ }
            }
            if (!cancelled) setSuperpositions(supMap)
          } else {
            setSuperpositions({})
          }
        } catch {
          if (!cancelled && Array.isArray(state?.peer_slices)) {
            setPeerSlices(state.peer_slices)
          }
        }
        try {
          const flags = await callV8('list_memome_flags', { polarity: 'inhibit' })
          if (!cancelled && Array.isArray(flags) && flags.length > 0) {
            setInhibitedLoci((prev) => {
              const next = new Set(prev)
              for (const f of flags) {
                if (!f || f.polarity !== 'inhibit') continue
                if (typeof f.reason === 'string') {
                  const locusMatch = f.reason.match(/\[locus:([^\]]+)\]/)
                  if (locusMatch?.[1]) next.add(locusMatch[1])
                }
                if (typeof f.target_id === 'string') {
                  const memeNode = (state?.nodes || []).find((n) => n && n.id === f.target_id && n.kind === 'meme')
                  if (memeNode?.content) next.add(`meme:${String(memeNode.content).trim().toLowerCase()}`)
                }
              }
              return next
            })
          }
        } catch { /* optional on older/mock hosts */ }
      })()
      return () => { cancelled = true }
    }, [activeDoc?.id])

    const liveBlocksForMargin = useMemo(() => {
      const editorBlocks = mountedEditorRef.current && typeof mountedEditorRef.current.getBlocks === 'function'
        ? mountedEditorRef.current.getBlocks()
        : null
      if (Array.isArray(editorBlocks) && editorBlocks.length > 0) {
        return editorBlocks
      }
      if (activeProjections.length > 0) return activeProjections
      const chunks = String(liveText || activeDoc?.content || '')
        .split(/\n\s*\n/)
        .map((s) => s.trim())
        .filter(Boolean)
      if (chunks.length === 0) return [{ block_id: 'b_0', ordinal: 0, kind: 'paragraph', content: '' }]
      return chunks.map((content, ordinal) => ({
        block_id: `b_${ordinal}`,
        ordinal,
        kind: /^\s{0,3}#{1,6}\s/.test(content) ? 'heading' : 'paragraph',
        content,
      }))
    }, [activeProjections, liveText, activeDoc?.content])

    const effectivePeerSlices = useMemo(
      () => (peerSlices.length > 0 ? peerSlices : (Array.isArray(state?.peer_slices) ? state.peer_slices : [])),
      [peerSlices, state?.peer_slices],
    )

    const computedMarginModel = useMemo(
      () => (activeDoc
        ? buildParagraphMarginAttachments({
          docId: activeDoc.id,
          blocks: liveBlocksForMargin,
          state,
          peerSlices: effectivePeerSlices,
          superpositions,
          ghostModel,
          inhibitedLoci,
          activeMemes,
        })
        : { byBlock: new Map(), all: [], pillSummaryByBlock: new Map() }),
      [activeDoc, liveBlocksForMargin, state, effectivePeerSlices, superpositions, ghostModel, inhibitedLoci, activeMemes],
    )

    // Anti-Clippy Burst Silence Guard: while the user is mid-typing-burst, freeze quiet CROSSOVER /
    // SELF_ECHO pill computation so no layout shift or popup appears mid-sentence.
    const marginModel = useMemo(() => {
      if (!isTypingBurst || !frozenMarginModelRef.current) {
        frozenMarginModelRef.current = computedMarginModel
        return computedMarginModel
      }
      // Keep live AI margin cards fresh (explicit proposals/resolutions), while holding quiet
      // CROSSOVER & SELF_ECHO pills frozen until the typing burst seals!
      const prev = frozenMarginModelRef.current
      const mergedByBlock = new Map()
      const mergedAll = []
      const blockIds = new Set([...prev.byBlock.keys(), ...computedMarginModel.byBlock.keys()])
      for (const bid of blockIds) {
        const liveAi = (computedMarginModel.byBlock.get(bid) || [])
          .filter((a) => a.type === MARGIN_ATTACHMENT_TYPES.AI)
        const frozenQuiet = (prev.byBlock.get(bid) || [])
          .filter((a) => a.type !== MARGIN_ATTACHMENT_TYPES.AI)
        const combined = [...liveAi, ...frozenQuiet]
        mergedByBlock.set(bid, combined)
        mergedAll.push(...combined)
      }
      return {
        byBlock: mergedByBlock,
        all: mergedAll,
        pillSummaryByBlock: prev.pillSummaryByBlock,
      }
    }, [isTypingBurst, computedMarginModel])

    // Mount ONE live CM6 + Automerge + @stet/trace instance for `activeDoc.id`.
    useEffect(() => {
      if (!activeDoc || !cmHostRef.current) return undefined
      let cancelled = false
      clearAutosaveTimer()
      dirtyRef.current = false
      setDirty(false)
      setEditionBadge(null)
      setGhostIdx(-1)
      setGhostBurstGraph(null)
      setCrdtGhost({ frames: [], deletedPassages: [] })
      setPulseStats({ batches: 0, events: 0, sent: 0, pending: 0, error: null })

      const initialText = composeEssayMarkdown(activeDoc, activeProjections)
      const anchorIds = activeProjections.map((proj) => proj.block_id)
      setLiveText(initialText)

      if (typeof mountEditor !== 'function') return undefined

      void (async () => {
        let initialAutomergeBase64 = null
        try {
          const loaded = await callV8('load_essay_automerge', { doc_id: activeDoc.id })
          if (loaded && typeof loaded.automerge_doc_base64 === 'string' && loaded.automerge_doc_base64) {
            initialAutomergeBase64 = loaded.automerge_doc_base64
          }
        } catch {
          // Optional on mock hosts; gracefully falls back to `initDoc(docId)`.
        }
        if (cancelled) return

        const instance = await mountEditor({
          parent: cmHostRef.current,
          docId: activeDoc.id,
          initialText,
          anchorIds,
          initialBlocks: activeProjections,
          initialAutomergeBase64,
          callFieldHost: callV8,
          onPulseStats: (stats) => { if (!cancelled) setPulseStats(stats) },
          onBurstActivityChange: (active) => { if (!cancelled) markTypingBurstActivity(active) },
          onSaveShortcut: () => { void saveNowRef.current?.() },
          onDocChange: (nextText) => {
            if (cancelled) return
            editEpochRef.current += 1
            markTypingBurstActivity(true)
            setLiveText(nextText)
            dirtyRef.current = true
            setDirty(true)
            clearAutosaveTimer()
            autosaveTimerRef.current = setTimeout(() => {
              autosaveTimerRef.current = null
              void saveNowRef.current?.()
            }, autosaveMs)
          },
        })
        if (cancelled) {
          instance.dispose()
          return
        }
        mountedEditorRef.current = instance
        if (typeof instance.getGhostHistory === 'function') {
          setCrdtGhost(instance.getGhostHistory())
        }
      })().catch((err) => {
        if (!cancelled) setError(`Live editor failed to start: ${err?.message || String(err)}`)
      })

      return () => {
        cancelled = true
        clearAutosaveTimer()
        const handle = mountedEditorRef.current
        mountedEditorRef.current = null
        if (handle) handle.dispose()
      }
      // Intentionally keyed ONLY on `activeDoc?.id` so autosave refreshes never re-create the live CM6 editor.
    }, [activeDoc?.id])

    const createNewEssay = async () => {
      if (busyAction) return
      setBusyAction('new')
      setError(null)
      setNotice(null)
      try {
        if (dirtyRef.current) await saveNowRef.current?.()
        const initialMeta = { essay: true, pinned: true, title: 'Untitled essay' }
        const created = await callV8('create_document', {
          text: '# Untitled essay',
          kind: 'motif',
          visibility: 'public',
          local_meta: initialMeta,
        })
        if (!created || typeof created.id !== 'string') {
          throw new Error('stet-vaultd did not return a created essay node.')
        }
        await callV8('save_essay_draft', {
          doc_id: created.id,
          blocks: [
            { block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Untitled essay' },
            { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: '' },
          ],
          local_meta: initialMeta,
        })
        await refreshField({ force: true, docIdOverride: created.id })
        paletteStore.openEssay(created.id)
        setAllDrawerOpen(false)
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const settleEditionNow = async () => {
      if (!activeDoc || busyAction) return
      setBusyAction('settle')
      setError(null)
      setNotice(null)
      try {
        const handle = mountedEditorRef.current
        if (handle) await handle.flushPulse()
        if (dirtyRef.current || activeProjections.length === 0) {
          const saved = await saveNowRef.current?.()
          if (!saved) return
        }
        const outcome = await callV8('settle_edition', { doc_id: activeDoc.id })
        const edition = outcome?.edition ?? 1
        const mintedCount = Array.isArray(outcome?.minted_blocks) ? outcome.minted_blocks.length : 0
        const reusedCount = Array.isArray(outcome?.reused_block_ids) ? outcome.reused_block_ids.length : 0
        const totalBlocks = mintedCount + reusedCount || (handle ? handle.getBlocks().length : 1)
        const hasExplicitTrace = Boolean(outcome && typeof outcome === 'object' && 'trace' in outcome)
        const traced = hasExplicitTrace
          ? Boolean(outcome.trace)
          : Boolean(pulseStats.sent > 0 || nodeProvenance(activeDoc) === 'traced')
        setEditionBadge(edition)
        setNotice(`Committed Edition ${edition} · ${totalBlocks} block${totalBlocks === 1 ? '' : 's'}${traced ? ' · traced' : ' · signed'}`)
        await refreshField({ force: true })
        // Refresh once after background ontological compilation attaches `#meme` hubs to committed blocks.
        setTimeout(() => { void refreshField({ force: true }) }, 3200)
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const sendToHeadPrompter = async (mode) => {
      if (!activeDoc) return
      setError(null)
      if (dirtyRef.current) {
        await saveNowRef.current?.()
      }
      const handle = mountedEditorRef.current
      const selCtx = handle
        ? handle.getSelectionContext()
        : {
          hasSelection: false,
          selectedText: composeEssayMarkdown(activeDoc, activeProjections),
          fullText: composeEssayMarkdown(activeDoc, activeProjections),
          blockId: activeProjections[0]?.block_id || 'b_0',
          blockContent: activeProjections[0]?.content || activeDoc.content || '',
        }

      const byBlock = projectionsMapRef.current
      const liveRows = byBlock.size > 0 ? [...byBlock.values()] : activeProjections
      const targetProj = byBlock.get(selCtx.blockId) || liveRows[0] || null
      const latestUpdatedAt = liveRows.reduce(
        (max, row) => Math.max(max, Number(row.updated_at) || 0),
        0,
      )
      const anchorTxId = mode === 'quote'
        ? (targetProj?.updated_at ?? latestUpdatedAt ?? activeDoc.created_at ?? 0)
        : (latestUpdatedAt || targetProj?.updated_at || activeDoc.created_at || 0)

      const title = deriveEssayTitle(selCtx.fullText, activeLocalMeta.title || 'Untitled essay')
      let mintedSpanId = null
      if (mode === 'quote') {
        try {
          const spanRes = await callV8('mint_quote_span', {
            doc_id: activeDoc.id,
            block_id: selCtx.blockId,
            quote_text: selCtx.selectedText,
            anchor_tx_id: anchorTxId,
          })
          if (spanRes?.span_node?.id) {
            mintedSpanId = spanRes.span_node.id
          }
        } catch {
          mintedSpanId = null
        }
      }
      const formatted = formatHeadPrompterRef({
        mode,
        docId: activeDoc.id,
        title,
        blockId: selCtx.blockId,
        spanId: mintedSpanId,
        anchorTxId,
        text: mode === 'essay' ? selCtx.fullText : selCtx.selectedText,
      })

      const inserted = insertIntoHeadPrompter(formatted)
      if (inserted.ok) {
        setNotice(mode === 'essay'
          ? `Attached essay snapshot (anchor_tx_id ${anchorTxId}) to Head Prompter.`
          : `Quoted block ${selCtx.blockId} (anchor_tx_id ${anchorTxId}) to Head Prompter.`)
      } else {
        setNotice('Copied Stet prompt context to clipboard (Head Prompter input is not mounted here).')
      }
    }

    const resolveCard = async (card, decision, modifiedText) => {
      if (!activeDoc || busyAction) return false
      setBusyAction(`card:${card.card_id}`)
      setError(null)
      try {
        const params = { card_id: card.card_id, decision }
        if (decision === 'modify') params.modified_text = modifiedText
        const res = await callV8('resolve_margin_card', params)
        if (card.action === 'INLINE_EDIT' && (decision === 'accept' || decision === 'modify')) {
          const replacement = decision === 'modify'
            ? modifiedText
            : (res?.projection?.content ?? card.body ?? '')
          const handle = mountedEditorRef.current
          if (handle) {
            handle.replaceBlock(card.target_block_id, replacement)
            setLiveText(handle.getText())
            // Persist updated live blocks immediately
            await saveNowRef.current?.()
          }
        }
        await refreshField({ force: true })
        return true
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return false
      } finally {
        setBusyAction(null)
      }
    }

    const pullAttachmentIntoThread = async (attachment) => {
      if (!activeDoc || !attachment) return
      setError(null)
      if (dirtyRef.current) {
        await saveNowRef.current?.()
      }
      const blockId = attachment.block_id || activeProjections[0]?.block_id || 'b_0'
      const byBlock = projectionsMapRef.current
      const targetProj = byBlock.get(blockId) || activeProjections.find((p) => p.block_id === blockId) || null
      const blockText = targetProj?.content
        || liveBlocksForMargin.find((b) => b.block_id === blockId)?.content
        || liveText
      const anchorTxId = targetProj?.updated_at ?? activeDoc.created_at ?? 0
      const title = deriveEssayTitle(liveText || activeDoc.content, activeLocalMeta.title || 'Untitled essay')
      const formatted = formatPeerCollisionForThread({
        docId: activeDoc.id,
        title,
        blockId,
        anchorTxId,
        blockText,
        attachment,
      })
      const inserted = insertIntoHeadPrompter(formatted)
      if (inserted.ok) {
        setNotice(attachment.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER
          ? `Pulled ${attachment.provenance_badge} collision on ${blockId} into Thread.`
          : `Pulled self-echo on ${blockId} into Thread.`)
      } else {
        setNotice('Copied collision context to clipboard (Thread prompter is not mounted here).')
      }
    }

    const wireAttachment = async (attachment, stance = 'quotes') => {
      if (!activeDoc || !attachment || busyAction) return
      setBusyAction(`wire:${attachment.id}`)
      setError(null)
      try {
        if (attachment.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER) {
          await callV8('cite_external_source', {
            doc_id: activeDoc.id,
            block_id: attachment.block_id,
            quote_text: attachment.peer_quote,
            source_title: `peer:${attachment.slice_id}`,
            source_url: `stet://peer/${attachment.slice_id}/${attachment.peer_node_id}`,
            author_label: `@${sanitizePeerHandle(attachment.peer_label || attachment.slice_id)}`,
            stance,
          })
          setNotice(`Wired signed ${stance} arrow from ${attachment.block_id} to ${attachment.provenance_badge} (isolated from Taste Profile).`)
        } else if (attachment.echo_node_id) {
          await callV8('create_arrow', {
            source_id: activeDoc.id,
            target_id: attachment.echo_node_id,
            role: 'associative',
            type: stance === 'quotes' ? 'stet:quotes' : stance,
            rationale: `Wired ${stance} to self-echo from block ${attachment.block_id}`,
          })
          setNotice(`Wired signed ${stance} arrow to prior canon node.`)
        } else {
          await callV8('cite_external_source', {
            doc_id: activeDoc.id,
            block_id: attachment.block_id,
            quote_text: attachment.echo_text,
            source_title: attachment.echo_source || 'Self-echo ghost cut',
            stance,
          })
          setNotice(`Wired signed ${stance} arrow to ghost cut.`)
        }
        await refreshField({ force: true })
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const forkAttachment = async (attachment) => {
      if (!activeDoc || !attachment || busyAction) return
      setBusyAction(`fork:${attachment.id}`)
      setError(null)
      try {
        if (dirtyRef.current) await saveNowRef.current?.()
        const isPeer = attachment.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER
        const topicTag = attachment.memes?.[0] ? ` on #${attachment.memes[0]}` : ''
        const handle = isPeer ? `@${sanitizePeerHandle(attachment.peer_label || attachment.slice_id)}` : 'prior draft'
        const heading = isPeer
          ? `# Counter-branch to ${handle}${topicTag}`
          : `# Fork from ${attachment.echo_source || 'prior draft'}${topicTag}`
        const rawQuote = isPeer ? attachment.peer_quote : attachment.echo_text
        const quoteBlock = `> ${String(rawQuote || '').replace(/\n/g, '\n> ')}\n> — ${isPeer ? `${handle} (peer:${attachment.slice_id})` : '[your canon]'}`
        const forkMarkdown = `${heading}\n\n${quoteBlock}\n\n`
        const localMeta = {
          essay: true,
          pinned: true,
          title: heading.replace(/^#\s*/, ''),
          ...(isPeer
            ? { forked_from_peer: { slice_id: attachment.slice_id, peer_label: handle, node_id: attachment.peer_node_id } }
            : { forked_from_node: attachment.echo_node_id || activeDoc.id }),
        }
        const created = await callV8('create_document', {
          text: forkMarkdown,
          kind: 'motif',
          visibility: 'public',
          local_meta: localMeta,
        })
        if (!created || typeof created.id !== 'string') {
          throw new Error('Could not create forked counter-branch document.')
        }
        await callV8('save_essay_draft', {
          doc_id: created.id,
          blocks: [
            { block_id: 'b_0', ordinal: 0, kind: 'heading', content: heading },
            { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: quoteBlock },
            { block_id: 'b_2', ordinal: 2, kind: 'paragraph', content: '' },
          ],
          local_meta: localMeta,
        })
        if (isPeer) {
          await callV8('cite_external_source', {
            doc_id: created.id,
            block_id: 'b_1',
            quote_text: rawQuote,
            source_title: `peer:${attachment.slice_id}`,
            source_url: `stet://peer/${attachment.slice_id}/${attachment.peer_node_id}`,
            author_label: handle,
            stance: attachment.subtype === 'fault_line' ? 'contradicts' : 'synthesizes',
          }).catch(() => {})
        } else {
          await callV8('create_arrow', {
            source_id: created.id,
            target_id: attachment.echo_node_id || activeDoc.id,
            role: 'causal',
            type: 'forks_from',
            rationale: `Counter-branch forked from ${attachment.block_id}`,
          }).catch(() => {})
        }
        await refreshField({ force: true, docIdOverride: created.id })
        paletteStore.openEssay(created.id)
        setNotice(`Opened counter-branch fork referencing ${isPeer ? attachment.provenance_badge : '[your canon]'}.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const inhibitAttachment = async (attachment) => {
      if (!activeDoc || !attachment) return
      const keysToAdd = [attachment.locus_key]
      if (attachment.memes?.[0]) {
        keysToAdd.push(`${attachment.block_id}::${attachment.memes[0]}`)
      }
      if (attachment.peer_node_id) {
        keysToAdd.push(`${attachment.block_id}::peer:${attachment.peer_node_id}`)
      }
      frozenMarginModelRef.current = null
      setInhibitedLoci((prev) => {
        const next = new Set(prev)
        for (const k of keysToAdd) {
          if (k) next.add(k)
        }
        writeJsonStorage(
          options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
          PALETTE_INHIBITED_LOCI_KEY,
          [...next],
        )
        return next
      })
      // Best-effort epigenetic chromatin inhibit flag in stet-vaultd when supported.
      const matchedMeme = attachment.memes?.[0]
        ? activeMemes.find((m) => m.label.toLowerCase() === attachment.memes[0].toLowerCase())
        : null
      const flagTargetId = matchedMeme?.memeId || activeDoc.id
      try {
        await callV8('set_memome_flag', {
          target_id: flagTargetId,
          species: 'chiasma',
          mark_kind: 'accessibility',
          polarity: 'inhibit',
          strength: 5.0,
          reason: `Inhibited margin crossover on ${attachment.block_id} [locus:${attachment.locus_key}]`,
        })
      } catch {
        // Local UI locus inhibit is already persisted.
      }
      setNotice(`Inhibited crossovers on ${attachment.memes?.[0] ? `${attachment.block_id} / #${attachment.memes[0]}` : attachment.block_id}.`)
    }

    const derivedTitle = activeDoc
      ? deriveEssayTitle(liveText || activeDoc.content, activeLocalMeta.title || 'Untitled essay')
      : null
    const headerTitle = derivedTitle || (loading ? 'Loading…' : 'No essay selected')
    const activeMeta = activeDoc ? parseNodeMeta(activeDoc) : {}
    const isOffTheRecord = Boolean(activeLocalMeta.off_the_record)
    const editionNum = editionBadge ?? activeMeta.edition ?? null
    const isTraced = pulseStats.events > 0 || pulseStats.sent > 0 || (activeDoc && nodeProvenance(activeDoc) === 'traced')
    const statusState = dirty ? 'unsaved' : saving ? 'saving' : 'saved'
    const statusTooltip = `${editionNum ? `Edition ${editionNum} · ` : ''}${isTraced ? 'traced' : 'signed'} · ${dirty ? 'unsaved changes' : 'autosaved'}`

    return h('section', {
      className: 'stet-wb'
        + (inlineDock ? ' stet-wb--inlineDock' : '')
        + (layoutPreset === LAYOUT_PRESET_WRITING ? ' stet-wb--writingFocus' : ' stet-wb--classic'),
      'aria-label': 'Stet Essay Palette',
      'data-stet-v8-workbench': '',
      'data-stet-layout-preset': layoutPreset,
      'data-stet-burst-active': isTypingBurst ? 'true' : 'false',
      'data-stet-active-doc': activeDoc ? activeDoc.id : '',
    },
    h('style', null, PALETTE_CSS),

    // Minimal Writing-First Header: Title + switcher, status dot, +, Commit, and ⋯ overflow menu.
    h('div', { className: 'stet-wb-header' },
      h('div', { className: 'stet-wb-titleGroup' },
        h('h3', { className: 'stet-wb-title', title: headerTitle }, headerTitle),
        h('button', {
          type: 'button',
          className: 'stet-wb-switchBtn',
          'aria-label': 'Change essay',
          'aria-expanded': allDrawerOpen ? 'true' : 'false',
          'aria-haspopup': 'menu',
          'data-stet-palette-all-toggle': '',
          title: snap.essayCount > 0 ? `Change essay (${snap.essayCount})` : 'Change essay',
          onClick: () => {
            setMoreMenuOpen(false)
            setAllDrawerOpen((open) => !open)
          },
        }, allDrawerOpen ? '▴' : '▾'),
      ),
      activeDoc ? h('span', {
        className: 'stet-wb-statusDot',
        'data-stet-palette-status': '',
        'data-stet-state': statusState,
        'data-stet-provenance': isTraced ? 'traced' : 'signed',
        title: statusTooltip,
        'aria-label': statusTooltip,
      }) : null,
      h('button', {
        type: 'button',
        className: 'stet-wb-iconBtn',
        'aria-label': 'New essay',
        title: 'New essay',
        'data-stet-palette-new': '',
        disabled: Boolean(busyAction),
        onClick: () => { void createNewEssay() },
      }, '+'),
      activeDoc && isOffTheRecord ? h('button', {
        type: 'button',
        className: 'stet-wb-btn',
        style: { color: 'rgb(251, 113, 133)' },
        'data-stet-palette-scratch-shred': '',
        disabled: Boolean(busyAction),
        title: 'Permanently wipe and shred this Off-the-Record scratchpad and its Automerge buffer',
        onClick: async () => {
          if (!activeDoc || busyAction) return
          const shreddedId = activeDoc.id
          shreddingDocIdRef.current = shreddedId
          clearAutosaveTimer()
          dirtyRef.current = false
          setDirty(false)
          setBusyAction('shred')
          setError(null)
          try {
            while (saveInFlightRef.current) {
              const inflight = saveInFlightRef.current
              try { await inflight } catch { /* ignore */ }
              if (saveInFlightRef.current === inflight) break
            }
            await callV8('shred_scratchpad', { doc_id: shreddedId })
            paletteStore.unpinTab(shreddedId)
            setMoreMenuOpen(false)
            setNotice('Shredded Off-the-Record scratchpad and wiped local buffers.')
            await refreshField({ force: true })
          } catch (err) {
            if (shreddingDocIdRef.current === shreddedId) {
              shreddingDocIdRef.current = null
            }
            setError(err?.message || String(err))
          } finally {
            setBusyAction(null)
          }
        },
      }, '🔥 Shred') : null,
      activeDoc ? h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnPrimary',
        'data-stet-palette-settle': '',
        disabled: Boolean(busyAction) || isOffTheRecord,
        title: isOffTheRecord
          ? 'Turn off 🕶 Scratch Mode first to commit an immutable Edition to your Field'
          : 'Commit a signed, immutable Edition snapshot to your Stet Field without closing the editor',
        onClick: () => { void settleEditionNow() },
      }, busyAction === 'settle' ? 'Committing…' : 'Commit') : null,
      h('button', {
        type: 'button',
        className: 'stet-wb-iconBtn',
        'aria-label': 'More essay tools',
        'aria-expanded': moreMenuOpen ? 'true' : 'false',
        'aria-haspopup': 'menu',
        'data-stet-palette-more-toggle': '',
        title: 'Layout, Ghost Replay, Burst Map & Off-the-Record Scratch',
        onClick: () => {
          setAllDrawerOpen(false)
          setMoreMenuOpen((open) => !open)
        },
      }, '⋯'),
    ),

    // Overflow Tools Menu (`⋯`): Layout preset, Ghost Replay, Burst Map, and Off-the-Record Scratch
    moreMenuOpen ? h('div', {
      className: 'stet-wb-moreMenu',
      role: 'menu',
      'aria-label': 'Essay tools',
      'data-stet-palette-more-menu': '',
      onKeyDown: (ev) => {
        if (ev.key === 'Escape') setMoreMenuOpen(false)
      },
    },
    h('div', { className: 'stet-wb-moreRow' },
      h('span', null, 'Layout'),
      h('div', {
        className: 'stet-wb-layoutToggle',
        role: 'group',
        'aria-label': 'Workspace layout mode',
        'data-stet-layout-toggle': '',
      },
      h('button', {
        type: 'button',
        className: 'stet-wb-layoutBtn',
        'aria-pressed': layoutPreset === LAYOUT_PRESET_WRITING ? 'true' : 'false',
        'data-stet-layout-mode': LAYOUT_PRESET_WRITING,
        title: 'Writing Focus: wide ~62% full-height Essay + Margin Rail beside slimmer Thread + Prompter rail',
        onClick: () => switchLayoutPreset(LAYOUT_PRESET_WRITING),
      }, '✎ Writing Focus'),
      h('button', {
        type: 'button',
        className: 'stet-wb-layoutBtn',
        'aria-pressed': layoutPreset === LAYOUT_PRESET_CLASSIC ? 'true' : 'false',
        'data-stet-layout-mode': LAYOUT_PRESET_CLASSIC,
        title: 'Classic Split: stacked Essay + Prompter on left beside full-width Thread readout',
        onClick: () => switchLayoutPreset(LAYOUT_PRESET_CLASSIC),
      }, '◫ Classic Split'))),
    activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-active': ghostOpen ? 'true' : 'false',
      'aria-pressed': ghostOpen ? 'true' : 'false',
      'data-stet-palette-ghost-toggle': '',
      title: 'Toggle inline Ghost Replay Scrubber & One-Click Negative-Space Resurrect',
      onClick: () => {
        setGhostOpen((open) => {
          const next = !open
          if (next) setGhostIdx(-1)
          return next
        })
        setMoreMenuOpen(false)
      },
    },
    h('span', null, `👻 Ghost Replay${ghostModel.cuts.length > 0 ? ` (${ghostModel.cuts.length})` : ''}`),
    h('span', { style: { opacity: 0.6, fontSize: '11px' } }, ghostOpen ? 'On' : 'Off')) : null,
    activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-active': burstMapOpen ? 'true' : 'false',
      'aria-pressed': burstMapOpen ? 'true' : 'false',
      'data-stet-palette-burst-map-toggle': '',
      title: 'Toggle live 2D Burst Trajectory & Semantic Meme Graph for this essay',
      onClick: () => {
        setBurstMapOpen((open) => !open)
        setMoreMenuOpen(false)
      },
    },
    h('span', null, `◈ Burst & Meme Map${activeBurstCount > 0 ? ` (${activeBurstCount})` : ''}`),
    h('span', { style: { opacity: 0.6, fontSize: '11px' } }, burstMapOpen ? 'On' : 'Off')) : null,
    activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-active': isOffTheRecord ? 'true' : 'false',
      'aria-pressed': isOffTheRecord ? 'true' : 'false',
      'data-stet-palette-scratch-toggle': '',
      disabled: Boolean(busyAction),
      title: isOffTheRecord
        ? 'Off-the-Record Scratch Mode ON — no keystroke traces, bursts, or editions are recorded. Click to resume normal tracing.'
        : 'Enable Off-the-Record Scratch Mode (suppresses permanent L0–L2 trace/burst logging; allows instant shredding)',
      onClick: async () => {
        if (!activeDoc || busyAction) return
        setBusyAction('scratch')
        setError(null)
        try {
          const nextEnabled = !isOffTheRecord
          await callV8('set_off_the_record', { doc_id: activeDoc.id, enabled: nextEnabled })
          setNotice(nextEnabled
            ? 'Off-the-Record Scratch Mode enabled — traces & bursts paused; draft can be shredded cleanly.'
            : 'Off-the-Record Scratch Mode disabled — essay returned to traced Field mode.')
          setMoreMenuOpen(false)
          await refreshField({ force: true })
        } catch (err) {
          setError(err?.message || String(err))
        } finally {
          setBusyAction(null)
        }
      },
    },
    h('span', null, isOffTheRecord ? '🕶 Off-the-Record Scratch (ON)' : '🕶 Off-the-Record Scratch'),
    h('span', { style: { opacity: 0.6, fontSize: '11px' } }, isOffTheRecord ? 'On' : 'Off')) : null) : null,

    // Essay Switcher Dropdown (opened by clicking the button next to the title)
    allDrawerOpen ? h('div', {
      className: 'stet-wb-drawer',
      role: 'menu',
      'aria-label': 'Essays',
      'data-stet-palette-drawer': '',
      onKeyDown: (ev) => {
        if (ev.key === 'Escape') setAllDrawerOpen(false)
      },
    },
    snap.essays.map((doc) => {
      const isCurrent = Boolean(activeDoc && doc.id === activeDoc.id)
      const local = parseLocalMeta(doc)
      const label = isCurrent && derivedTitle
        ? derivedTitle
        : deriveEssayTitle(doc.content, local.title || 'Untitled essay')
      return h('button', {
        key: doc.id,
        type: 'button',
        role: 'menuitem',
        className: 'stet-wb-drawerItem',
        'data-active': isCurrent ? 'true' : 'false',
        'data-stet-palette-drawer-item': doc.id,
        onClick: async () => {
          if (activeDoc && activeDoc.id !== doc.id && dirtyRef.current) {
            await saveNowRef.current?.()
          }
          paletteStore.openEssay(doc.id)
          setAllDrawerOpen(false)
        },
      },
      h('span', { style: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' } }, `${isCurrent ? '✓ ' : ''}${label}`),
      h('span', { style: { opacity: 0.6, fontSize: '11px', flex: 'none' } }, nodeProvenance(doc)))
    }),
    h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem stet-wb-drawerNew',
      'data-stet-palette-drawer-new': '',
      disabled: Boolean(busyAction),
      onClick: () => { void createNewEssay() },
    }, busyAction === 'new' ? 'Creating…' : '+ New essay')) : null,

    error ? h('div', { className: 'stet-wb-error', role: 'alert' },
      h('span', null, error),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setError(null) }, 'Dismiss')) : null,

    notice ? h('div', { className: 'stet-wb-notice', role: 'status', 'data-stet-palette-notice': '' },
      h('span', null, notice),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setNotice(null) }, '×')) : null,

    // Active Essay Body or Empty Prompt
    !activeDoc
      ? h('div', { className: 'stet-wb-empty' },
        h('div', null, loading
          ? 'Loading vault essays…'
          : (error ? 'Could not load vault essays.' : 'Vault-global Essay Palette — stays with you across chat sessions.')),
        !loading ? h('div', { style: { display: 'flex', gap: '8px', alignItems: 'center' } },
          error ? h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            'data-stet-palette-retry': '',
            onClick: () => {
              setLoading(true)
              setError(null)
              void refreshField({ force: true })
            },
          }, 'Retry') : null,
          h('button', {
            type: 'button',
            className: 'stet-wb-btn stet-wb-btnPrimary',
            onClick: () => { void createNewEssay() },
          }, '+ New Essay')) : null)
      : h(React.Fragment, null,
        // Markdown Formatting Toolbar (attached directly to the Composition editor)
        h('div', {
          className: 'stet-wb-formatBar',
          role: 'toolbar',
          'aria-label': 'Formatting',
          'data-stet-palette-format-bar': '',
        },
        [
          ['bold', 'Bold', 'B', 'stet-wb-formatBold'],
          ['italic', 'Italic', 'I', 'stet-wb-formatItalic'],
          ['strikethrough', 'Strikethrough', 'S', 'stet-wb-formatStrike'],
          ['inlineCode', 'Inline code', '</>', ''],
          ['blockquote', 'Blockquote', '❝', ''],
          ['bulletList', 'Bulleted list', '•', ''],
          ['numberedList', 'Numbered list', '1.', ''],
          ['indent', 'Indent', '→', ''],
          ['outdent', 'Outdent', '←', ''],
        ].map(([kind, label, glyph, extraClass]) => h('button', {
          key: kind,
          type: 'button',
          className: `stet-wb-formatBtn${extraClass ? ` ${extraClass}` : ''}`,
          'aria-label': label,
          title: label,
          'data-stet-format': kind,
          onMouseDown: (ev) => ev.preventDefault(),
          onClick: (ev) => {
            ev.preventDefault()
            mountedEditorRef.current?.applyFormat?.(kind)
          },
        }, glyph)),
        h('button', {
          type: 'button',
          className: 'stet-wb-btn',
          style: { marginLeft: 'auto' },
          'aria-pressed': citeOpen ? 'true' : 'false',
          'data-stet-palette-cite-toggle': '',
          title: 'Cite an external quote/source without inflating paste_ratio or Author Taste metrics',
          onClick: () => setCiteOpen((open) => !open),
        }, '+ Cite'),
        activeLocalMeta.mirror_path ? h('button', {
          type: 'button',
          className: 'stet-wb-btn',
          'data-stet-palette-md-sync': '',
          title: `Sync external edits from ${activeLocalMeta.mirror_path}`,
          onClick: async () => {
            try {
              const f = fetchImpl === undefined ? globalThis.fetch : fetchImpl
              if (typeof f !== 'function') return
              const resp = await f('/api/stet-essay', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
                credentials: 'same-origin',
                body: JSON.stringify({ method: 'read', params: { path: activeLocalMeta.mirror_path } }),
              })
              const body = await resp.json()
              if (body?.ok && typeof body.value?.text === 'string') {
                const changed = mountedEditorRef.current?.applyExternalFileDiff?.(body.value.text)
                setNotice(changed
                  ? `Synced external .md diff from ${activeLocalMeta.mirror_path}.`
                  : `${activeLocalMeta.mirror_path} is already in sync.`)
              }
            } catch (err) {
              setError(err?.message || String(err))
            }
          },
        }, '⇄ .md') : null),

        citeOpen ? h('form', {
          className: 'stet-wb-citeDrawer',
          'data-stet-v8-cite-drawer': '',
          onSubmit: async (ev) => {
            ev.preventDefault()
            const q = citeQuote.trim()
            if (!q || !activeDoc || busyAction) return
            setBusyAction('cite')
            setError(null)
            try {
              const quotedLines = q.split('\n').map((line) => (line.trimStart().startsWith('>') ? line : `> ${line}`))
              const attrParts = [citeTitle.trim(), citeUrl.trim()].filter(Boolean)
              if (attrParts.length > 0) quotedLines.push(`> — ${attrParts.join(' · ')}`)
              const formattedBlockquote = quotedLines.join('\n')

              const handle = mountedEditorRef.current
              handle?.resurrectPassage?.(formattedBlockquote, 'append')
              const blocks = handle ? handle.getBlocks() : []
              const targetBlock = blocks[blocks.length - 1]
              await saveNowRef.current?.()
              await callV8('cite_external_source', {
                doc_id: activeDoc.id,
                ...(targetBlock?.block_id ? { block_id: targetBlock.block_id } : {}),
                quote_text: q,
                ...(citeTitle.trim() ? { source_title: citeTitle.trim() } : {}),
                ...(citeUrl.trim() ? { source_url: citeUrl.trim() } : {}),
                stance: citeStance,
              })
              setCiteQuote('')
              setCiteTitle('')
              setCiteUrl('')
              setCiteOpen(false)
              setNotice(`Cited external source (${citeStance}) without affecting paste_ratio.`)
              await refreshField({ force: true })
            } catch (err) {
              setError(err?.message || String(err))
            } finally {
              setBusyAction(null)
            }
          },
        },
        h('textarea', {
          className: 'stet-wb-textarea',
          'aria-label': 'External quote passage',
          'data-stet-cite-quote': '',
          placeholder: 'Paste external quote, paper excerpt, or highlight…',
          value: citeQuote,
          onChange: (ev) => setCiteQuote(ev.target.value),
        }),
        h('div', { className: 'stet-wb-citeRow' },
          h('input', {
            className: 'stet-wb-citeInput',
            type: 'text',
            'aria-label': 'Source title or author',
            'data-stet-cite-title': '',
            placeholder: 'Source / Author (optional)',
            value: citeTitle,
            onChange: (ev) => setCiteTitle(ev.target.value),
          }),
          h('input', {
            className: 'stet-wb-citeInput',
            type: 'text',
            'aria-label': 'Source URL',
            'data-stet-cite-url': '',
            placeholder: 'URL (optional)',
            value: citeUrl,
            onChange: (ev) => setCiteUrl(ev.target.value),
          }),
          h('select', {
            className: 'stet-wb-select',
            'aria-label': 'Epistemic stance toward cited source',
            'data-stet-cite-stance': '',
            value: citeStance,
            onChange: (ev) => setCiteStance(ev.target.value),
          },
          h('option', { value: 'stet:quotes' }, 'Quotes'),
          h('option', { value: 'supports' }, 'Supports'),
          h('option', { value: 'contradicts' }, 'Contradicts'),
          h('option', { value: 'synthesizes' }, 'Synthesizes')),
          h('button', {
            type: 'submit',
            className: 'stet-wb-btn stet-wb-btnPrimary',
            'data-stet-cite-submit': '',
            disabled: !citeQuote.trim() || Boolean(busyAction),
          }, 'Insert & Cite'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            onClick: () => setCiteOpen(false),
          }, 'Cancel'))) : null,

        // Prose Canvas (68ch reading/writing measure in Writing Focus) + Unified Paragraph-Anchored Margin Attachment Rail
        h('div', { className: 'stet-wb-canvasSplit' },
          h('div', { className: 'stet-wb-prosePane' },
            h('div', { className: 'stet-wb-editorArea' },
              h('div', {
                className: 'stet-wb-cmHost',
                ref: cmHostRef,
                'data-stet-v8-editor-host': activeDoc.id,
                onBlur: () => {
                  markTypingBurstActivity(false)
                  if (shreddingDocIdRef.current === activeDoc?.id) return
                  if (dirtyRef.current) void saveNowRef.current?.()
                },
              }))),

          marginModel.all.length > 0 ? h('aside', {
            className: 'stet-wb-marginRail',
            'aria-label': 'Paragraph-anchored margin attachments',
            'data-stet-v8-margin-rail': marginModel.all.length,
            'data-stet-burst-active': isTypingBurst ? 'true' : 'false',
            ...(activeCards.length > 0 ? { 'data-stet-v8-margin-cards': activeCards.length } : {}),
          },
          h('div', { className: 'stet-wb-marginRailHead' },
            h('span', null, 'Margin Rail'),
            isTypingBurst
              ? h('span', { 'data-stet-margin-burst-quiet': 'true' }, 'quiet · typing')
              : h('span', null, `${marginModel.all.length} anchored`)),
          [...marginModel.byBlock.entries()].map(([blockId, items]) => {
            if (!items || items.length === 0) return null
            const aiItems = items.filter((a) => a.type === MARGIN_ATTACHMENT_TYPES.AI)
            const quietItems = items.filter((a) => a.type !== MARGIN_ATTACHMENT_TYPES.AI)
            const summary = marginModel.pillSummaryByBlock.get(blockId)
            const isExpanded = Boolean(expandedMarginBlocks[blockId])
            const blockProj = activeProjections.find((b) => b.block_id === blockId)

            return h('div', {
              key: blockId,
              className: 'stet-wb-marginBlockGroup',
              'data-stet-margin-block': blockId,
            },
            // Quiet gutter pill for CROSSOVER + SELF_ECHO (never auto-expands during typing burst!)
            quietItems.length > 0 ? h('button', {
              type: 'button',
              className: 'stet-wb-gutterPill',
              'aria-expanded': isExpanded ? 'true' : 'false',
              'data-stet-margin-pill': blockId,
              'data-stet-burst-silenced': isTypingBurst ? 'true' : 'false',
              title: isTypingBurst
                ? 'Quiet while typing burst is active — click to inspect anchored collisions'
                : 'Click to expand anchored peer crossovers & self-echoes',
              onClick: () => {
                setExpandedMarginBlocks((prev) => ({ ...prev, [blockId]: !prev[blockId] }))
              },
            },
            h('span', null, summary?.pillLabel || `${quietItems.length} note${quietItems.length === 1 ? '' : 's'}`),
            h('span', { className: 'stet-wb-gutterBlockTag' }, `${blockId} ${isExpanded ? '▴' : '▾'}`)) : null,

            // Expanded CROSSOVER & SELF_ECHO cards (only when user explicitly clicked the gutter pill)
            isExpanded && quietItems.length > 0
              ? quietItems.map((att) => h(QuietAttachmentCard, {
                key: att.id,
                attachment: att,
                busy: Boolean(busyAction),
                onPull: pullAttachmentIntoThread,
                onWire: wireAttachment,
                onFork: forkAttachment,
                onInhibit: inhibitAttachment,
              }))
              : null,

            // AI Margin Cards (existing explicit proposal/resolve flow preserved)
            aiItems.map((att) => h(MarginCardRow, {
              key: att.card.card_id,
              card: att.card,
              currentBlockText: blockProj ? blockProj.content : '',
              busy: Boolean(busyAction),
              onResolve: resolveCard,
            })))
          })) : null,
        ),

        // Inline Ghost Replay Scrubber & One-Click Negative-Space Resurrect Panel
        ghostOpen ? (() => {
          const totalFrames = ghostModel.checkpoints.length
          const maxIdx = Math.max(0, totalFrames - 1)
          const resolvedIdx = ghostIdx >= 0 && ghostIdx <= maxIdx ? ghostIdx : maxIdx
          const selectedFrame = ghostModel.checkpoints[resolvedIdx] || { label: 'Live draft', text: liveText }
          const isAtLive = resolvedIdx === maxIdx && selectedFrame.text === liveText
          const diffSegs = isAtLive ? null : diffGhostLines(selectedFrame.text, liveText)

          return h('div', {
            className: 'stet-wb-ghost',
            role: 'region',
            'aria-label': 'Ghost Replay and Negative Space',
            'data-stet-v8-ghost-panel': '',
          },
          h('div', { className: 'stet-wb-ghostBar' },
            h('strong', { style: { fontSize: '11.5px' } }, '👻 Ghost Replay'),
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'aria-label': 'Previous ghost checkpoint',
              'data-stet-ghost-prev': '',
              disabled: resolvedIdx <= 0,
              onClick: () => setGhostIdx(Math.max(0, resolvedIdx - 1)),
            }, '◀'),
            h('input', {
              type: 'range',
              className: 'stet-wb-ghostSlider',
              'aria-label': 'Ghost timeline scrubber',
              'data-stet-ghost-slider': '',
              min: 0,
              max: maxIdx,
              value: resolvedIdx,
              disabled: maxIdx === 0,
              onChange: (ev) => setGhostIdx(Number(ev.target.value)),
            }),
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'aria-label': 'Next ghost checkpoint',
              'data-stet-ghost-next': '',
              disabled: resolvedIdx >= maxIdx,
              onClick: () => setGhostIdx(Math.min(maxIdx, resolvedIdx + 1)),
            }, '▶'),
            h('span', {
              style: { fontSize: '11px', opacity: 0.8 },
              'data-stet-ghost-frame-label': '',
            }, `${selectedFrame.label} (${resolvedIdx + 1}/${totalFrames})`),
            !isAtLive ? h('button', {
              type: 'button',
              className: 'stet-wb-btn stet-wb-btnPrimary',
              'data-stet-ghost-restore': '',
              title: 'Restore this historical checkpoint into the live editor (undoable)',
              onClick: () => {
                const ok = mountedEditorRef.current?.resurrectPassage?.(selectedFrame.text, 'replace_all')
                if (ok) {
                  setGhostIdx(-1)
                  setNotice(`Restored ${selectedFrame.label} into live editor (Cmd+Z to undo).`)
                }
              },
            }, '↺ Restore checkpoint') : null,
          ),
          !isAtLive && diffSegs ? h('div', {
            className: 'stet-wb-ghostPreview',
            'data-stet-ghost-preview': '',
          },
          diffSegs.map((seg, i) => seg.kind === 'removed_in_live'
            ? h('div', { key: i }, h('span', { className: 'stet-wb-ghostDel' }, `− ${seg.text}`))
            : seg.kind === 'added_in_live'
              ? h('div', { key: i }, h('span', { className: 'stet-wb-ghostIns' }, `+ ${seg.text}`))
              : (seg.text === '\n' ? null : h('div', { key: i, style: { opacity: 0.78 } }, seg.text)))) : null,
          ghostModel.cuts.length > 0
            ? h('div', { className: 'stet-wb-ghostCuts', 'data-stet-ghost-cuts': ghostModel.cuts.length },
              h('div', { style: { fontSize: '11px', opacity: 0.75, fontWeight: 600 } },
                `Negative-Space Cuts (${ghostModel.cuts.length}) — deleted or superseded passages`),
              ghostModel.cuts.map((cut, idx) => h('div', {
                key: `${idx}:${cut.text.slice(0, 24)}`,
                className: 'stet-wb-ghostCutRow',
                'data-stet-ghost-cut-item': idx,
              },
              h('div', { style: { minWidth: 0, flex: '1 1 auto' } },
                h('div', { className: 'stet-wb-ghostDel', style: { textDecoration: 'none', display: 'inline-block' } }, `“${cut.text}”`),
                cut.detail ? h('span', { style: { marginLeft: '6px', fontSize: '10.5px', opacity: 0.65 } }, `(${cut.detail})`) : null),
              h('button', {
                type: 'button',
                className: 'stet-wb-btn',
                'data-stet-ghost-resurrect': idx,
                title: 'Resurrect this deleted passage at your cursor (or append as a paragraph)',
                onClick: () => {
                  const ok = mountedEditorRef.current?.resurrectPassage?.(cut.text, 'cursor')
                  if (ok) {
                    setNotice(`Resurrected cut passage into live editor.`)
                  }
                },
              }, '↩ Resurrect'))))
            : h('div', { style: { fontSize: '11px', opacity: 0.65 } },
              'No unrecovered negative-space cuts yet — deleted sentences and rewritten drafts appear here automatically.'),
          )
        })() : null,

        // One-Click Docked Sidebar Graph Drawer (Burst Trajectory & Semantic Meme Graph — never squeezes prose canvas)
        burstMapOpen && state ? h('aside', {
          className: 'stet-wb-graphDrawer',
          'aria-label': 'Burst and Semantic Map sidebar drawer',
          'data-stet-v8-graph-drawer': '',
        },
        h('div', { className: 'stet-wb-graphDrawerHead' },
          h('span', null, '◈ Burst & Semantic Map'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn stet-wb-btnQuiet',
            'aria-label': 'Close graph sidebar drawer',
            'data-stet-graph-drawer-close': '',
            onClick: () => setBurstMapOpen(false),
          }, '×')),
        h(BurstSemanticMap, {
          state,
          callV8,
          activeDocId: activeDoc.id,
          compact: true,
          onGraphMutated: () => refreshField({ force: true }),
        })) : null,

        // Explicit Seam Bridge + Stet Ontological Meme Hubs Footer
        h('footer', { className: 'stet-wb-footer' },
          h('div', { className: 'stet-wb-seamBtns' },
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'data-stet-palette-quote': '',
              title: 'Insert selected passage (or current block) with anchor_tx_id into Head Prompter',
              onClick: () => { void sendToHeadPrompter('quote') },
            }, '↑ Quote selection to prompt'),
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'data-stet-palette-attach': '',
              title: 'Insert read-only essay snapshot with anchor_tx_id into Head Prompter',
              onClick: () => { void sendToHeadPrompter('essay') },
            }, '📎 Attach essay to prompt'),
            h('button', {
              type: 'button',
              className: 'stet-wb-btn' + (chatPinned ? ' stet-wb-btnPrimary' : ''),
              'aria-pressed': chatPinned ? 'true' : 'false',
              'data-stet-palette-pin-chat': '',
              title: 'Explicitly link all DSH chat turns in this session to this essay',
              onClick: async () => {
                if (!activeDoc) return
                const nextPinned = !chatPinned
                setChatPinned(nextPinned)
                try {
                  await callV8('set_active_composition', { doc_id: activeDoc.id, pin_chat: nextPinned })
                  setNotice(nextPinned
                    ? 'Pinned chat session to this essay (turns will link via stet:prompts_on).'
                    : 'Unpinned automatic chat-turn linking for this essay.')
                } catch { /* ignore */ }
              },
            }, chatPinned ? '🔗 Chat pinned' : '🔗 Pin chat'))),
      ),
    )
  }

  /**
   * Zero-height portal anchor (for `conversation.chat.aside` in v8 mode) that portals
   * `<EssayWorkbench />` into `[data-stet-workbench-host]` when available.
   */
  function WorkbenchPortalAnchor() {
    const ownerIdRef = useRef(`wb-aside-${Math.random().toString(36).slice(2)}`)
    const hostEl = useWorkbenchHost()
    const [claimed, setClaimed] = useState(false)

    useEffect(() => {
      const id = ownerIdRef.current
      if (hostEl && paletteStore.claimPortal(id)) {
        setClaimed(true)
        return () => {
          paletteStore.releasePortal(id)
          setClaimed(false)
        }
      }
      setClaimed(false)
      return undefined
    }, [hostEl])

    const portal = hostEl && claimed ? resolvePortal() : null
    return h(React.Fragment, null,
      h('span', { hidden: true, 'aria-hidden': 'true', 'data-stet-v8-portal-anchor': '' }),
      portal && hostEl ? portal(h(EssayWorkbench, { key: 'stet-v8-workbench' }), hostEl) : null,
    )
  }

  /**
   * Smart `conversation.input.left` slot wrapper:
   * - In `v7` or `unknown` mode: renders the legacy `LegacyEssayButton` (`id="stet-essay"`).
   * - In `v8` mode:
   *   - Always keeps `<EssayWorkbench />` displayed with no toggle/hide pill in the Prompter bar:
   *     portals into `[data-stet-workbench-host]` when present, or renders inline unconditionally
   *     when `[data-stet-workbench-host]` is absent.
   */
  function createInputLeftSlot({ headMode, LegacyEssayButton }) {
    return function StetInputLeftSlot(props) {
      const [mode, setMode] = useState(headMode.mode)
      const ownerIdRef = useRef(`wb-left-${Math.random().toString(36).slice(2)}`)
      const snap = usePaletteSnapshot()
      const hostEl = useWorkbenchHost()
      const [claimed, setClaimed] = useState(false)

      useEffect(() => {
        const unsub = headMode.subscribe(setMode)
        let cancelled = false
        let retryTimer = null
        let attempts = 0
        const probe = () => {
          void headMode.decide(typeof fetch === 'function' ? fetch : undefined).then((resolved) => {
            if (cancelled || resolved !== HEAD_MODE_UNKNOWN || attempts >= 5) return
            attempts += 1
            retryTimer = setTimeout(probe, 350)
          })
        }
        probe()
        return () => {
          cancelled = true
          if (retryTimer !== null) clearTimeout(retryTimer)
          unsub()
        }
      }, [])

      useEffect(() => {
        if (mode === HEAD_MODE_V8 && !snap.fieldState) {
          void paletteStore.fetchFieldState((currentActiveId) => callV8('field_state', {
            scope: 'palette',
            ...(currentActiveId ? { active_doc_id: currentActiveId } : {}),
          })).catch(() => {})
        }
      }, [mode, snap.fieldState])

      useEffect(() => {
        const id = ownerIdRef.current
        if (mode === HEAD_MODE_V8 && hostEl && paletteStore.claimPortal(id)) {
          setClaimed(true)
          return () => {
            paletteStore.releasePortal(id)
            setClaimed(false)
          }
        }
        setClaimed(false)
        return undefined
      }, [mode, hostEl, snap.portalOwner])

      if (mode !== HEAD_MODE_V8) {
        return LegacyEssayButton ? h(LegacyEssayButton, props) : null
      }

      const portal = hostEl && claimed ? resolvePortal() : null
      const hasWorkbenchHost = Boolean(hostEl)

      return h(React.Fragment, null,
        h('style', null, PALETTE_CSS),
        portal && hostEl ? portal(h(EssayWorkbench, { key: 'stet-v8-workbench' }), hostEl) : null,
        !hasWorkbenchHost
          ? h(EssayWorkbench, { key: 'stet-v8-inline-dock', inlineDock: true })
          : null,
      )
    }
  }

  return {
    paletteStore,
    EssayWorkbench,
    WorkbenchPortalAnchor,
    createInputLeftSlot,
  }
}
