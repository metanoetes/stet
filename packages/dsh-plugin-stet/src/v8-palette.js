// Bottom-Left Workbench Portal & Vault-Global Essay Palette (`src/v8-palette.js`).
//
// Two-surface user journey (Surface 1):
// - Vault-global Essay Palette shared across all DSH chat sessions (`createPaletteStore`).
// - Portals `<EssayWorkbench />` directly into `[data-stet-workbench-host]` (created by
//   `@local/dsh-chat-columns` below the Head Prompter in `[data-composer-seat]`) — both Head
//   Prompter and Body Essay Workbench stay visible simultaneously (NO `conversation.composer`
//   takeover).
// - When `dsh-chat-columns` is narrow/inactive (no `[data-stet-workbench-host]` in DOM), renders a
//   compact `[✎ Palette (N)]` pill in `conversation.input.left` that toggles an inline dock.
// - Mounts ONE live CodeMirror 6 + Automerge 3.5.0 + `@stet/pulse` editor on the active essay tab,
//   with 1.2s debounced autosave (`save_essay_draft`), pulse outbox (`ingest_v8_pulse`), optional
//   `.md` file mirror (`/api/stet-essay`), Visibility pill (`🔒` / `📝` / `🌐`), non-destructive
//   `Settle` Edition Checkpoints (`settle_edition`), inline `v8` Margin Cards (`resolve_margin_card`),
//   and explicit `↑ Quote` / `📎 Attach Essay` seam bridge into `[data-composer-input]`.

import {
  ESSAY_API_PATH,
  applyEssayEol,
  createJsonCaller,
  essayEol,
  normalizeEssayText,
} from './essay-model.js'
import { HEAD_MODE_V8 } from './head-mode.js'
import {
  VISIBILITY_OPTIONS,
  composeEssayMarkdown,
  deriveEssayTitle,
  isEssayNode,
  nodeProvenance,
  normalizeFieldState,
  orderedDocProjections,
  parseLocalMeta,
  parseNodeMeta,
  proposedMarginCardsForDoc,
} from './v8-field.js'
import { callFieldHost } from './v8-panel.js'

export const PALETTE_ACTIVE_DOC_KEY = 'dsh.stetV8.activeDocId'
export const PALETTE_OPEN_TABS_KEY = 'dsh.stetV8.openTabIds'
export const PALETTE_UNPINNED_TABS_KEY = 'dsh.stetV8.unpinnedIds'
export const DEFAULT_AUTOSAVE_MS = 1200

export const HEAD_PROMPTER_GUARDRAIL =
  'Read-only Stet essay context (do not overwrite files; reply in chat or call propose_margin_card on doc_id/target_block_id/anchor_tx_id):'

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
  anchorTxId = 0,
  text = '',
}) {
  const safeDocId = String(docId || '')
  const safeBlockId = String(blockId || 'b_0')
  const safeAnchorTx = anchorTxId === undefined || anchorTxId === null ? 0 : anchorTxId
  const safeTitle = String(title || 'Untitled essay').replace(/[\r\n]+/g, ' ').trim()
  const kindLabel = mode === 'essay' ? 'essay_snapshot' : 'quoted_passage'
  const body = String(text || '').trim()

  return [
    HEAD_PROMPTER_GUARDRAIL,
    `[stet_ref kind=${kindLabel} doc_id=${safeDocId} block_id=${safeBlockId} target_block_id=${safeBlockId} anchor_tx_id=${safeAnchorTx} title=${JSON.stringify(safeTitle)}]`,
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
  let inlineDockOpen = false
  let fieldState = null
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
    if (activeDocId && !openTabIds.includes(activeDocId)) {
      activeDocId = openTabIds[0] || null
      tabsChanged = true
    } else if (!activeDocId && openTabIds.length > 0) {
      activeDocId = openTabIds[0]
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
      fieldState = rawState ? normalizeFieldState(rawState) : null
      recomputeEssays(fieldState)
      notify()
      return fieldState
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
      if (fieldState) recomputeEssays(fieldState)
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
.stet-wb { box-sizing: border-box; display: flex; flex-direction: column; width: 100%; height: 100%; min-height: 260px; min-width: 0; border-radius: var(--dsw-radius-lg, 12px); background: var(--dsw-specific-input-major, var(--dsw-alias-bg-base, #fff)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #d0d7de); color: var(--dsw-alias-label-primary, #1f2328); overflow: hidden; font-size: 12.5px; }
.stet-wb--inlineDock { margin: 8px 0; max-height: 62vh; }
.stet-wb-tabBar { position: relative; display: flex; align-items: center; gap: 4px; flex-wrap: nowrap; padding: 6px 8px; background: var(--dsw-alias-bg-layer-1, #f6f8fa); border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); overflow-x: auto; }
.stet-wb-tabs { display: flex; align-items: center; gap: 4px; min-width: 0; flex: 1 1 auto; overflow-x: auto; }
.stet-wb-tab { display: inline-flex; align-items: center; max-width: 170px; min-width: 0; border-radius: 6px; background: transparent; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #d0d7de); overflow: hidden; flex: none; }
.stet-wb-tab--active { background: var(--dsw-alias-bg-base, #fff); box-shadow: inset 0 0 0 1px var(--dsw-alias-state-business-primary, #1f6feb); }
.stet-wb-tabBtn { border: 0; background: transparent; color: inherit; font: inherit; font-size: 11.5px; padding: 3px 6px 3px 8px; cursor: pointer; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; max-width: 140px; }
.stet-wb-tab--active .stet-wb-tabBtn { font-weight: 600; }
.stet-wb-tabClose { border: 0; background: transparent; color: var(--dsw-alias-label-tertiary, #656d76); font: inherit; font-size: 13px; line-height: 1; width: 20px; height: 22px; cursor: pointer; padding: 0; flex: none; }
.stet-wb-tabClose:hover { color: var(--dsw-alias-label-primary, #1f2328); background: var(--dsw-alias-interactive-bg-hover, rgba(0,0,0,.05)); }
.stet-wb-btn { display: inline-flex; align-items: center; gap: 4px; border: .5px solid var(--dsw-alias-border-l2, #c8cdd1); background: var(--dsw-alias-bg-base, transparent); color: inherit; border-radius: 6px; padding: 3px 8px; font: inherit; font-size: 11.5px; line-height: 16px; cursor: pointer; white-space: nowrap; flex: none; }
.stet-wb-btn:disabled { opacity: .5; cursor: not-allowed; }
.stet-wb-btnPrimary { background: var(--dsw-alias-state-business-primary, #1f6feb); border-color: transparent; color: #fff; font-weight: 600; }
.stet-wb-btnQuiet { border-color: transparent; background: transparent; }
.stet-wb-btnQuiet:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(0,0,0,.05)); }
.stet-wb-drawer { padding: 8px 10px; background: var(--dsw-alias-bg-layer-1, #f6f8fa); border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); max-height: 160px; overflow-y: auto; display: flex; flex-direction: column; gap: 4px; }
.stet-wb-drawerItem { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 4px 6px; border-radius: 6px; border: 0; background: transparent; color: inherit; font: inherit; font-size: 12px; text-align: left; cursor: pointer; }
.stet-wb-drawerItem:hover { background: var(--dsw-alias-interactive-bg-hover, rgba(0,0,0,.05)); }
.stet-wb-header { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; padding: 6px 10px; border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); }
.stet-wb-title { font-size: 13px; font-weight: 650; margin: 0; min-width: 0; flex: 1 1 110px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.stet-wb-status { font-size: 11px; color: var(--dsw-alias-label-tertiary, #656d76); white-space: nowrap; }
.stet-wb-visGroup { display: inline-flex; align-items: center; border-radius: 999px; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #c8cdd1); overflow: hidden; }
.stet-wb-visBtn { border: 0; background: transparent; color: var(--dsw-alias-label-secondary, #57606a); font: inherit; font-size: 11px; padding: 2px 6px; cursor: pointer; }
.stet-wb-visBtn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover, rgba(31,111,235,.12)); color: var(--dsw-alias-label-primary, #1f2328); font-weight: 600; }
.stet-wb-mdBar { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; padding: 6px 10px; background: var(--dsw-alias-bg-layer-1, #f6f8fa); border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); }
.stet-wb-mdInput { flex: 1 1 160px; min-width: 0; padding: 3px 7px; border: .5px solid var(--dsw-alias-border-l2, #c8cdd1); border-radius: 5px; background: var(--dsw-alias-bg-base, #fff); color: inherit; font-family: var(--dsw-font-mono, ui-monospace, monospace); font-size: 11px; }
.stet-wb-notice { padding: 5px 10px; font-size: 11.5px; border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); background: rgba(26, 127, 55, 0.08); color: var(--dsw-alias-label-primary, #1f2328); display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.stet-wb-error { padding: 5px 10px; font-size: 11.5px; border-bottom: .5px solid var(--dsw-alias-border-l1, #d8dee4); background: rgba(180, 35, 24, 0.08); color: #b42318; display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.stet-wb-editorArea { flex: 1 1 auto; min-height: 150px; display: flex; flex-direction: column; overflow: auto; }
.stet-wb-cmHost { flex: 1 1 auto; min-height: 140px; display: flex; flex-direction: column; }
.stet-wb-cmHost .cm-editor { flex: 1 1 auto; min-height: 140px; background: transparent; color: inherit; font-size: 13.5px; line-height: 1.6; }
.stet-wb-cmHost .cm-editor.cm-focused { outline: none; }
.stet-wb-cmHost .cm-scroller { padding: 10px 12px; font-family: inherit; overflow: auto; }
.stet-wb-cmHost .cm-content { caret-color: currentColor; min-height: 120px; }
.stet-wb-empty { flex: 1 1 auto; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 8px; padding: 20px 14px; text-align: center; color: var(--dsw-alias-label-secondary, #57606a); }
.stet-wb-cards { border-top: .5px solid var(--dsw-alias-border-l1, #d8dee4); padding: 8px 10px; display: flex; flex-direction: column; gap: 6px; max-height: 190px; overflow-y: auto; background: var(--dsw-alias-bg-layer-1, #f6f8fa); }
.stet-wb-card { padding: 7px 9px; border-radius: 7px; background: var(--dsw-alias-bg-base, #fff); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #d0d7de); display: flex; flex-direction: column; gap: 4px; }
.stet-wb-cardMeta { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; font-size: 11px; color: var(--dsw-alias-label-tertiary, #656d76); }
.stet-wb-badge { padding: 1px 6px; border-radius: 999px; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #c8cdd1); font-size: 10.5px; font-weight: 600; }
.stet-wb-diff { font-size: 11.5px; padding: 4px 6px; border-radius: 5px; background: var(--dsw-alias-bg-layer-1, #f6f8fa); overflow-wrap: anywhere; }
.stet-wb-textarea { width: 100%; box-sizing: border-box; min-height: 56px; padding: 5px 7px; border-radius: 6px; border: .5px solid var(--dsw-alias-border-l2, #c8cdd1); background: var(--dsw-alias-bg-base, #fff); color: inherit; font: inherit; font-size: 12px; resize: vertical; }
.stet-wb-footer { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 6px; padding: 6px 10px; border-top: .5px solid var(--dsw-alias-border-l1, #d8dee4); background: var(--dsw-alias-bg-layer-1, #f6f8fa); }
.stet-wb-seamBtns { display: flex; align-items: center; flex-wrap: wrap; gap: 5px; }
.stet-wb-pill { display: inline-flex; align-items: center; gap: 5px; height: 24px; padding: 0 8px; border: 0; border-radius: var(--dsw-radius-md, 8px); background: transparent; color: var(--dsw-alias-label-secondary, #57606a); font: inherit; font-size: 12px; cursor: pointer; white-space: nowrap; }
.stet-wb-pill[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover, rgba(0,0,0,.06)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, #c8cdd1); color: var(--dsw-alias-label-primary, #1f2328); }
`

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
  const paletteStore = options.paletteStore || createPaletteStore({ storage: options.storage })
  const mountEditor = options.mountEditor
  const fetchImpl = options.fetchImpl
  const autosaveMs = Number.isFinite(options.autosaveMs) && options.autosaveMs >= 0
    ? options.autosaveMs
    : DEFAULT_AUTOSAVE_MS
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
  const callEssayFile = createJsonCaller(
    ESSAY_API_PATH,
    fetchImpl,
    'The Stet essay file route',
  )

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

    return h('div', {
      className: 'stet-wb-card',
      'data-stet-v8-margin-card': card.card_id,
      'data-stet-v8-card-action': card.action || 'COMMENT',
    },
    h('div', { className: 'stet-wb-cardMeta' },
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

  function EssayWorkbench({ inlineDock = false } = {}) {
    const snap = usePaletteSnapshot()
    const [loading, setLoading] = useState(!snap.fieldState)
    const [busyAction, setBusyAction] = useState(null)
    const [saving, setSaving] = useState(false)
    const [dirty, setDirty] = useState(false)
    const [liveText, setLiveText] = useState('')
    const [editionBadge, setEditionBadge] = useState(null)
    const [notice, setNotice] = useState(null)
    const [error, setError] = useState(null)
    const [allDrawerOpen, setAllDrawerOpen] = useState(false)
    const [mdBarOpen, setMdBarOpen] = useState(false)
    const [mdPathInput, setMdPathInput] = useState('')
    const [pulseStats, setPulseStats] = useState({ batches: 0, events: 0, sent: 0, pending: 0, error: null })

    const cmHostRef = useRef(null)
    const mountedEditorRef = useRef(null)
    const autosaveTimerRef = useRef(null)
    const saveNowRef = useRef(null)
    const dirtyRef = useRef(false)
    const projectionsMapRef = useRef(new Map())

    const refreshField = useCallback(async () => {
      try {
        const raw = await callV8('field_state', {})
        return paletteStore.setFieldState(raw)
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

    useEffect(() => {
      setMdPathInput(typeof activeLocalMeta.linked_path === 'string' ? activeLocalMeta.linked_path : '')
    }, [activeDoc?.id, activeLocalMeta.linked_path])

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
      const blocks = handle.getBlocks()
      const fullText = handle.getText()
      const title = deriveEssayTitle(fullText, activeLocalMeta.title || 'Untitled essay')
      const localMetaPatch = {
        ...activeLocalMeta,
        essay: true,
        pinned: true,
        title,
      }

      setSaving(true)
      try {
        const res = await callV8('save_essay_draft', {
          doc_id: activeDoc.id,
          blocks,
          local_meta: localMetaPatch,
        })
        if (res && Array.isArray(res.blocks)) {
          const nextMap = new Map()
          for (const b of res.blocks) {
            if (b && typeof b.block_id === 'string') nextMap.set(b.block_id, b)
          }
          projectionsMapRef.current = nextMap
        }
        dirtyRef.current = false
        setDirty(false)

        // Optional `.md` file mirror
        if (typeof localMetaPatch.linked_path === 'string' && localMetaPatch.linked_path.trim() !== '') {
          try {
            const written = await callEssayFile('write', {
              path: localMetaPatch.linked_path,
              text: applyEssayEol(fullText, localMetaPatch.linked_eol || '\n'),
              expectedHash: localMetaPatch.linked_sha256 ?? null,
            })
            if (written && typeof written.sha256 === 'string' && written.sha256 !== localMetaPatch.linked_sha256) {
              await callV8('update_local_meta', {
                node_id: activeDoc.id,
                patch: { linked_sha256: written.sha256 },
              })
            }
          } catch (fileErr) {
            if (fileErr && fileErr.code === 'file_changed') {
              setError('Saved in v8 vault, but the linked .md file changed on disk (not overwritten). Use ".md ⇄" to reload or unlink.')
            } else {
              setError(`Saved in v8 vault, but .md mirror failed: ${fileErr?.message || String(fileErr)}`)
            }
          }
        }

        await refreshField()
        return res
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return null
      } finally {
        setSaving(false)
      }
    }, [activeDoc, activeLocalMeta, refreshField])

    saveNowRef.current = saveDraftForActive

    // Mount ONE live CM6 + Automerge + @stet/pulse instance for `activeDoc.id`.
    useEffect(() => {
      if (!activeDoc || !cmHostRef.current) return undefined
      let cancelled = false
      clearAutosaveTimer()
      dirtyRef.current = false
      setDirty(false)
      setEditionBadge(null)
      setPulseStats({ batches: 0, events: 0, sent: 0, pending: 0, error: null })

      const initialText = composeEssayMarkdown(activeDoc, activeProjections)
      const anchorIds = activeProjections.map((proj) => proj.block_id)
      setLiveText(initialText)

      if (typeof mountEditor !== 'function') return undefined

      void mountEditor({
        parent: cmHostRef.current,
        docId: activeDoc.id,
        initialText,
        anchorIds,
        callFieldHost: callV8,
        onPulseStats: (stats) => { if (!cancelled) setPulseStats(stats) },
        onSaveShortcut: () => { void saveNowRef.current?.() },
        onDocChange: (nextText) => {
          if (cancelled) return
          setLiveText(nextText)
          dirtyRef.current = true
          setDirty(true)
          clearAutosaveTimer()
          autosaveTimerRef.current = setTimeout(() => {
            autosaveTimerRef.current = null
            void saveNowRef.current?.()
          }, autosaveMs)
        },
      }).then((instance) => {
        if (cancelled) {
          instance.dispose()
          return
        }
        mountedEditorRef.current = instance
      }).catch((err) => {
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
          visibility: 'staged',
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
        paletteStore.openEssay(created.id)
        setAllDrawerOpen(false)
        await refreshField()
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const changeVisibility = async (visibility) => {
      if (!activeDoc || busyAction) return
      setBusyAction('visibility')
      setError(null)
      try {
        await callV8('set_visibility', { node_id: activeDoc.id, visibility })
        await refreshField()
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
          await saveNowRef.current?.()
        }
        const outcome = await callV8('settle_edition', { doc_id: activeDoc.id })
        const edition = outcome?.edition ?? 1
        const mintedCount = Array.isArray(outcome?.minted_blocks) ? outcome.minted_blocks.length : 0
        const reusedCount = Array.isArray(outcome?.reused_block_ids) ? outcome.reused_block_ids.length : 0
        const totalBlocks = mintedCount + reusedCount || (handle ? handle.getBlocks().length : 1)
        const traced = Boolean(outcome?.trace || pulseStats.sent > 0 || nodeProvenance(activeDoc) === 'traced')
        setEditionBadge(edition)
        setNotice(`Settled Edition ${edition} · ${totalBlocks} block${totalBlocks === 1 ? '' : 's'}${traced ? ' · traced' : ''}`)
        await refreshField()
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
      const formatted = formatHeadPrompterRef({
        mode,
        docId: activeDoc.id,
        title,
        blockId: selCtx.blockId,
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
            // Persist updated live blocks immediately
            await saveNowRef.current?.()
          }
        }
        await refreshField()
        return true
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return false
      } finally {
        setBusyAction(null)
      }
    }

    const linkAndSyncMd = async (mode) => {
      if (!activeDoc || busyAction) return
      const targetPath = mdPathInput.trim()
      if (!targetPath) {
        setError('Enter an absolute .md file path to link.')
        return
      }
      setBusyAction('md')
      setError(null)
      try {
        if (mode === 'load') {
          const file = await callEssayFile('read', { path: targetPath })
          const rawText = typeof file.text === 'string' ? file.text : ''
          const normalized = normalizeEssayText(rawText)
          const eol = essayEol(rawText)
          await callV8('update_local_meta', {
            node_id: activeDoc.id,
            patch: { linked_path: targetPath, linked_sha256: file.sha256, linked_eol: eol },
          })
          if (mountedEditorRef.current) mountedEditorRef.current.replaceAll(normalized)
          await saveNowRef.current?.()
          setNotice(`Loaded and linked ${targetPath}.`)
        } else {
          const handle = mountedEditorRef.current
          const text = handle ? handle.getText() : composeEssayMarkdown(activeDoc, activeProjections)
          let expectedHash = activeLocalMeta.linked_path === targetPath ? (activeLocalMeta.linked_sha256 ?? null) : null
          let eol = activeLocalMeta.linked_eol || '\n'
          if (expectedHash === null) {
            try {
              const existing = await callEssayFile('read', { path: targetPath })
              expectedHash = existing.sha256
              eol = essayEol(existing.text || '')
            } catch {
              expectedHash = null
            }
          }
          const written = await callEssayFile('write', {
            path: targetPath,
            text: applyEssayEol(text, eol),
            expectedHash,
          })
          await callV8('update_local_meta', {
            node_id: activeDoc.id,
            patch: { linked_path: targetPath, linked_sha256: written?.sha256 ?? expectedHash, linked_eol: eol },
          })
          await refreshField()
          setNotice(`Synced essay to ${targetPath}.`)
        }
        setMdBarOpen(false)
      } catch (err) {
        if (err && err.code === 'file_changed') {
          setError('Disk file changed outside Stet; click "Load Disk" to import disk changes or unlink.')
        } else {
          setError(err && err.message ? err.message : String(err))
        }
      } finally {
        setBusyAction(null)
      }
    }

    const unlinkMd = async () => {
      if (!activeDoc || busyAction) return
      setBusyAction('md')
      try {
        await callV8('update_local_meta', {
          node_id: activeDoc.id,
          patch: { linked_path: null, linked_sha256: null },
        })
        setMdPathInput('')
        setMdBarOpen(false)
        await refreshField()
        setNotice('Unlinked local .md file mirror.')
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const essaysById = useMemo(() => new Map(snap.essays.map((doc) => [doc.id, doc])), [snap.essays])
    const openTabs = snap.openTabIds.map((id) => essaysById.get(id)).filter(Boolean)

    const derivedTitle = activeDoc
      ? deriveEssayTitle(liveText || activeDoc.content, activeLocalMeta.title || 'Untitled essay')
      : null
    const activeMeta = activeDoc ? parseNodeMeta(activeDoc) : {}
    const editionNum = editionBadge ?? activeMeta.edition ?? null
    const isTraced = pulseStats.events > 0 || pulseStats.sent > 0 || (activeDoc && nodeProvenance(activeDoc) === 'traced')
    const statusLabel = saving
      ? 'Saving…'
      : dirty
        ? '● unsaved'
        : `${editionNum ? `Edition ${editionNum} · ` : ''}● ${isTraced ? 'traced' : 'signed'} · autosaved`

    return h('section', {
      className: 'stet-wb' + (inlineDock ? ' stet-wb--inlineDock' : ''),
      'aria-label': 'Stet Essay Palette',
      'data-stet-v8-workbench': '',
      'data-stet-active-doc': activeDoc ? activeDoc.id : '',
    },
    h('style', null, PALETTE_CSS),
    // Palette Tab Bar
    h('div', { className: 'stet-wb-tabBar', role: 'tablist', 'aria-label': 'Open essays' },
      h('div', { className: 'stet-wb-tabs' },
        openTabs.map((doc) => {
          const isActive = activeDoc && doc.id === activeDoc.id
          const local = parseLocalMeta(doc)
          const tabTitle = isActive && derivedTitle
            ? derivedTitle
            : deriveEssayTitle(doc.content, local.title || 'Untitled essay')
          return h('div', {
            key: doc.id,
            className: 'stet-wb-tab' + (isActive ? ' stet-wb-tab--active' : ''),
            'data-stet-palette-tab': doc.id,
          },
          h('button', {
            type: 'button',
            role: 'tab',
            'aria-selected': isActive ? 'true' : 'false',
            className: 'stet-wb-tabBtn',
            title: tabTitle,
            onClick: async () => {
              if (activeDoc && activeDoc.id !== doc.id && dirtyRef.current) {
                await saveNowRef.current?.()
              }
              paletteStore.openEssay(doc.id)
            },
          }, `✎ ${tabTitle}${isActive && dirty ? ' ●' : ''}`),
          h('button', {
            type: 'button',
            className: 'stet-wb-tabClose',
            'aria-label': `Unpin ${tabTitle}`,
            'data-stet-palette-unpin': doc.id,
            title: 'Unpin from tab bar (keeps essay in vault)',
            onClick: async () => {
              if (isActive && dirtyRef.current) await saveNowRef.current?.()
              paletteStore.unpinTab(doc.id)
              void callV8('update_local_meta', { node_id: doc.id, patch: { pinned: false } }).catch(() => {})
            },
          }, '×'))
        })),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn',
        'aria-expanded': allDrawerOpen ? 'true' : 'false',
        'data-stet-palette-all-toggle': '',
        onClick: () => setAllDrawerOpen((open) => !open),
      }, `▾ All (${snap.essayCount})`),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnPrimary',
        'data-stet-palette-new': '',
        disabled: Boolean(busyAction),
        onClick: () => { void createNewEssay() },
      }, busyAction === 'new' ? 'Creating…' : '+ New'),
      inlineDock ? h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnQuiet',
        onClick: () => paletteStore.setInlineDockOpen(false),
      }, 'Hide') : null,
    ),

    // All Essays Dropdown Drawer
    allDrawerOpen ? h('div', { className: 'stet-wb-drawer', 'data-stet-palette-drawer': '' },
      snap.essays.length === 0
        ? h('div', { style: { opacity: 0.75, padding: '4px' } }, 'No vault essays yet. Click "+ New" to start writing.')
        : snap.essays.map((doc) => {
          const local = parseLocalMeta(doc)
          const label = deriveEssayTitle(doc.content, local.title || 'Untitled essay')
          const vis = VISIBILITY_OPTIONS.find((opt) => opt.value === doc.visibility) || VISIBILITY_OPTIONS[1]
          return h('button', {
            key: doc.id,
            type: 'button',
            className: 'stet-wb-drawerItem',
            'data-stet-palette-drawer-item': doc.id,
            onClick: () => {
              paletteStore.openEssay(doc.id)
              setAllDrawerOpen(false)
              void callV8('update_local_meta', { node_id: doc.id, patch: { pinned: true } }).catch(() => {})
            },
          },
          h('span', null, `${vis.icon} ${label}`),
          h('span', { style: { opacity: 0.65, fontSize: '11px' } }, nodeProvenance(doc)))
        })) : null,

    error ? h('div', { className: 'stet-wb-error', role: 'alert' },
      h('span', null, error),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setError(null) }, 'Dismiss')) : null,

    notice ? h('div', { className: 'stet-wb-notice', role: 'status', 'data-stet-palette-notice': '' },
      h('span', null, notice),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setNotice(null) }, '×')) : null,

    // Active Essay Body or Empty Prompt
    !activeDoc
      ? h('div', { className: 'stet-wb-empty' },
        h('div', null, loading ? 'Loading vault essays…' : 'Vault-global Essay Palette — stays with you across chat sessions.'),
        !loading ? h('button', {
          type: 'button',
          className: 'stet-wb-btn stet-wb-btnPrimary',
          onClick: () => { void createNewEssay() },
        }, '+ New Essay') : null)
      : h(React.Fragment, null,
        // Active Essay Header Controls
        h('div', { className: 'stet-wb-header' },
          h('h3', { className: 'stet-wb-title', title: derivedTitle }, derivedTitle),
          h('span', { className: 'stet-wb-status', 'data-stet-palette-status': '' }, statusLabel),
          h('div', { className: 'stet-wb-visGroup', role: 'group', 'aria-label': 'Essay visibility' },
            VISIBILITY_OPTIONS.map((opt) => h('button', {
              key: opt.value,
              type: 'button',
              className: 'stet-wb-visBtn',
              'aria-pressed': (activeDoc.visibility || 'staged') === opt.value ? 'true' : 'false',
              'data-stet-palette-vis': opt.value,
              disabled: Boolean(busyAction),
              title: `${opt.label} (${opt.value})`,
              onClick: () => { void changeVisibility(opt.value) },
            }, `${opt.icon} ${opt.label}`))),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            'data-stet-palette-md-toggle': '',
            'aria-expanded': mdBarOpen ? 'true' : 'false',
            title: activeLocalMeta.linked_path ? `Mirrored to ${activeLocalMeta.linked_path}` : 'Link optional local .md file mirror',
            onClick: () => setMdBarOpen((open) => !open),
          }, activeLocalMeta.linked_path ? '.md ⇄ ●' : '.md ⇄'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            'data-stet-palette-save': '',
            disabled: saving || Boolean(busyAction),
            title: 'Save draft now (⌘S)',
            onClick: () => { void saveDraftForActive() },
          }, 'Save'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn stet-wb-btnPrimary',
            'data-stet-palette-settle': '',
            disabled: Boolean(busyAction),
            title: 'Mint an immutable Edition checkpoint without closing the editor',
            onClick: () => { void settleEditionNow() },
          }, busyAction === 'settle' ? 'Settling…' : 'Settle'),
        ),

        mdBarOpen ? h('div', { className: 'stet-wb-mdBar', 'data-stet-palette-md-bar': '' },
          h('input', {
            type: 'text',
            className: 'stet-wb-mdInput',
            'aria-label': 'Absolute Markdown file path',
            'data-stet-palette-md-input': '',
            placeholder: '/absolute/path/to/essay.md',
            value: mdPathInput,
            onChange: (event) => setMdPathInput(event.target.value),
          }),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn stet-wb-btnPrimary',
            'data-stet-palette-md-sync': '',
            disabled: Boolean(busyAction) || !mdPathInput.trim(),
            onClick: () => { void linkAndSyncMd('write') },
          }, 'Link & Write'),
          h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            'data-stet-palette-md-load': '',
            disabled: Boolean(busyAction) || !mdPathInput.trim(),
            onClick: () => { void linkAndSyncMd('load') },
          }, 'Load Disk'),
          activeLocalMeta.linked_path ? h('button', {
            type: 'button',
            className: 'stet-wb-btn',
            'data-stet-palette-md-unlink': '',
            disabled: Boolean(busyAction),
            onClick: () => { void unlinkMd() },
          }, 'Unlink') : null,
        ) : null,

        // Live CM6 + Automerge + @stet/pulse Host
        h('div', { className: 'stet-wb-editorArea' },
          h('div', {
            className: 'stet-wb-cmHost',
            ref: cmHostRef,
            'data-stet-v8-editor-host': activeDoc.id,
          })),

        // Inline v8 Margin Cards
        activeCards.length > 0 ? h('div', {
          className: 'stet-wb-cards',
          'aria-label': 'Proposed margin cards',
          'data-stet-v8-margin-cards': activeCards.length,
        },
        activeCards.map((card) => {
          const block = activeProjections.find((b) => b.block_id === card.target_block_id)
          return h(MarginCardRow, {
            key: card.card_id,
            card,
            currentBlockText: block ? block.content : '',
            busy: Boolean(busyAction),
            onResolve: resolveCard,
          })
        })) : null,

        // Explicit Seam Bridge Footer into Head Prompter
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
            }, '📎 Attach essay to prompt')),
          h('span', { className: 'stet-wb-status' },
            pulseStats.events > 0
              ? `Pulse · ${pulseStats.events} ev · ${pulseStats.sent} sent`
              : 'CM6 + Automerge + Pulse')),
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
   *   - If `[data-stet-workbench-host]` IS present in DOM, claims the portal (if not already claimed
   *     by `WorkbenchPortalAnchor`) and portals `<EssayWorkbench />` into `[data-stet-workbench-host]`
   *     while rendering a compact `[✎ Palette (N)]` status pill in the Head Prompter bar!
   *   - If `[data-stet-workbench-host]` is NOT present (narrow window / `dsh-chat-columns` inactive),
   *     renders `[✎ Palette (N)]` toggling an inline `<EssayWorkbench inlineDock />` dock!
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
        void headMode.decide(typeof fetch === 'function' ? fetch : undefined)
        return unsub
      }, [])

      useEffect(() => {
        if (mode === HEAD_MODE_V8 && !snap.fieldState) {
          void callV8('field_state', {})
            .then((raw) => paletteStore.setFieldState(raw))
            .catch(() => {})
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
        h('button', {
          type: 'button',
          className: 'stet-wb-pill',
          'data-stet-v8-palette-pill': '',
          'aria-pressed': hasWorkbenchHost ? 'true' : (snap.inlineDockOpen ? 'true' : 'false'),
          title: hasWorkbenchHost
            ? 'Essay Palette is active below in the Left Workbench'
            : 'Toggle inline Essay Palette dock',
          onClick: () => {
            if (hasWorkbenchHost) {
              const cmContent = hostEl.querySelector?.('.cm-content')
              cmContent?.focus?.()
            } else {
              paletteStore.toggleInlineDock()
            }
          },
        }, `✎ Palette (${snap.essayCount})`),
        portal && hostEl ? portal(h(EssayWorkbench, { key: 'stet-v8-workbench' }), hostEl) : null,
        !hasWorkbenchHost && snap.inlineDockOpen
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
