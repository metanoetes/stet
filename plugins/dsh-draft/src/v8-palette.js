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

import { HEAD_MODE_UNKNOWN, HEAD_MODE_V8 } from '../../../packages/ui-shared/src/head-mode.js'
import { createV8BurstMap } from '../../../packages/ui-shared/src/v8-burst-map.js'
import { renderCjk } from '../../../packages/ui-shared/src/cjk-bridge.js'
import {
  MARGIN_ATTACHMENT_TYPES,
  callFieldHost,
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
} from '../../../packages/ui-shared/src/v8-field.js'

export const PALETTE_ACTIVE_DOC_KEY = 'dsh.stetV8.activeDocId'
export const PALETTE_OPEN_TABS_KEY = 'dsh.stetV8.openTabIds'
export const PALETTE_UNPINNED_TABS_KEY = 'dsh.stetV8.unpinnedIds'
export const PALETTE_INHIBITED_LOCI_KEY = 'dsh.stetV8.inhibitedLoci'
export const PALETTE_BROWSE_DIR_KEY = 'dsh.stetV8.browseDir'
export const PALETTE_SESSION_BINDINGS_KEY = 'dsh.stetV8.sessionBindings.v1'
export const PALETTE_TAB_BINDINGS_KEY = 'dsh.stetV8.tabBindings.v1'
export const PALETTE_AUTO_OPENED_KEY = 'dsh.stetV8.autoOpenedSessions.v1'
export const PALETTE_GRAPH_DRAWER_WIDTH_KEY = 'dsh.stetV8.graphDrawerWidth'
export const STET_DRAFT_TAB_ID = '@stet/dsh-plugin-stet/draft'
export const STET_DRAFT_TAB_KIND = 'stet-draft'
export const STET_BURST_MAP_TAB_ID = '@stet/dsh-draft/burst-map'
export const STET_BURST_MAP_TAB_KIND = 'stet-burst-map'

export function makeDraftTabKey(sessionId, tabOrId) {
  const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
  const rawTab = typeof tabOrId === 'string'
    ? tabOrId.trim()
    : (typeof tabOrId?.contentId === 'string' && tabOrId.contentId.trim()
      ? tabOrId.contentId.trim()
      : (typeof tabOrId?.id === 'string' && tabOrId.id.trim() ? tabOrId.id.trim() : ''))
  if (sid && rawTab) return `${sid}::${rawTab}`
  return rawTab || sid || null
}
export const LAYOUT_PRESET_KEY = 'dsh.chatColumns.layoutPreset'
export const LAYOUT_PRESET_WRITING = 'writing-focus'
export const LAYOUT_PRESET_CLASSIC = 'classic'
export const LAYOUT_PRESET_EVENT = 'dsh:layout-preset-changed'
export const DEFAULT_AUTOSAVE_MS = 600
export const DEFAULT_SYNC_POLL_MS = 900
export const DEFAULT_FILE_SYNC_POLL_MS = 1500
export const DEFAULT_BURST_SILENCE_MS = 8200

export function displayShortPath(fullPath) {
  const raw = String(fullPath ?? '').trim()
  if (!raw) return ''
  return raw.replace(/^\/(?:Users|home)\/[^/]+(?=\/|$)/, '~')
}

export function fileBaseTitle(fullPath) {
  const raw = String(fullPath ?? '').trim()
  if (!raw) return 'Untitled note'
  const parts = raw.split(/[\\/]/)
  const base = parts[parts.length - 1] || raw
  return base.replace(/\.(md|markdown|txt)$/i, '') || base
}

/**
 * Split Markdown/plain-text note content into blocks for `save_essay_draft`, keeping fenced
 * code blocks intact across blank lines and reusing existing `block_id` anchors by ordinal.
 */
export function splitMarkdownDraftBlocks(markdownText, existingBlocks = []) {
  const normalized = String(markdownText ?? '').replace(/\r\n?/g, '\n')
  const lines = normalized.split('\n')
  const rawChunks = []
  let current = []
  let activeFence = null

  const flushChunk = () => {
    if (current.length === 0) return
    const joined = current.join('\n').replace(/^\n+|\n+$/g, '')
    current = []
    if (joined.length > 0) rawChunks.push(joined)
  }

  for (const line of lines) {
    const fenceMatch = line.match(/^\s{0,3}(`{3,}|~{3,})/)
    if (fenceMatch) {
      const marker = fenceMatch[1]
      if (!activeFence) {
        activeFence = { char: marker[0], len: marker.length }
      } else if (marker[0] === activeFence.char && marker.length >= activeFence.len && /^\s{0,3}(`{3,}|~{3,})\s*$/.test(line)) {
        activeFence = null
      }
      current.push(line)
      continue
    }
    if (!activeFence && line.trim() === '') {
      flushChunk()
      continue
    }
    current.push(line)
  }
  flushChunk()

  if (rawChunks.length === 0) {
    const seedId = existingBlocks[0]?.block_id || 'b_0'
    return [{ block_id: seedId, ordinal: 0, kind: 'paragraph', content: '' }]
  }

  const usedIds = new Set()
  return rawChunks.map((chunk, index) => {
    const candidate = existingBlocks[index]?.block_id
    let blockId = typeof candidate === 'string' && candidate && !usedIds.has(candidate)
      ? candidate
      : `b_${index}`
    let suffix = index
    while (usedIds.has(blockId)) {
      suffix += 1
      blockId = `b_${suffix}`
    }
    usedIds.add(blockId)
    const kind = /^\s{0,3}(`{3,}|~{3,})/.test(chunk)
      ? 'code'
      : /^\s{0,3}#{1,6}(?:\s+|$)/.test(chunk)
        ? 'heading'
        : 'paragraph'
    return {
      block_id: blockId,
      ordinal: index,
      kind,
      content: chunk,
    }
  })
}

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
  let sessionBindings = (() => {
    const saved = readJsonStorage(backingStorage, PALETTE_SESSION_BINDINGS_KEY, {})
    if (!saved || typeof saved !== 'object' || Array.isArray(saved)) return {}
    const out = {}
    for (const [sid, docId] of Object.entries(saved)) {
      if (typeof sid === 'string' && sid.trim() && (typeof docId === 'string' && docId.trim())) {
        out[sid.trim()] = docId.trim()
      }
    }
    return out
  })()
  let tabBindings = (() => {
    const saved = readJsonStorage(backingStorage, PALETTE_TAB_BINDINGS_KEY, {})
    if (!saved || typeof saved !== 'object' || Array.isArray(saved)) return {}
    const out = {}
    for (const [key, docId] of Object.entries(saved)) {
      if (typeof key === 'string' && key.trim() && (typeof docId === 'string' && docId.trim())) {
        out[key.trim()] = docId.trim()
      }
    }
    return out
  })()
  const detachedSessions = new Set()
  const liveDraftMetaBySession = new Map()
  const extraEssayIds = new Set(openTabIds)
  let inlineDockOpen = true
  let fieldState = null
  let fieldFetchInFlight = null
  let fieldFetchSeq = 0
  let loadedDetailDocId = null
  let essays = []
  let portalOwner = null
  let lastActiveSessionId = null
  const listeners = new Set()

  const persist = () => {
    writeJsonStorage(backingStorage, PALETTE_ACTIVE_DOC_KEY, activeDocId)
    writeJsonStorage(backingStorage, PALETTE_OPEN_TABS_KEY, openTabIds)
    writeJsonStorage(backingStorage, PALETTE_UNPINNED_TABS_KEY, [...unpinnedIds])
    writeJsonStorage(backingStorage, PALETTE_SESSION_BINDINGS_KEY, sessionBindings)
    writeJsonStorage(backingStorage, PALETTE_TAB_BINDINGS_KEY, tabBindings)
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

    // Hydrate per-session Draft bindings from `local_meta.bound_sessions`, taking highest timestamp.
    const bestBySession = new Map()
    for (const node of list) {
      const local = parseLocalMeta(node)
      const bs = local.bound_sessions
      if (!bs || typeof bs !== 'object' || Array.isArray(bs)) continue
      for (const [rawSid, rawTs] of Object.entries(bs)) {
        const sid = typeof rawSid === 'string' ? rawSid.trim() : ''
        if (!sid) continue
        const ts = Number(rawTs)
        const score = Number.isFinite(ts) && ts > 0 ? ts : (rawTs === true ? 1 : 0)
        if (score <= 0) continue
        const prev = bestBySession.get(sid)
        if (!prev || score > prev.ts || (score === prev.ts && node.id.localeCompare(prev.docId) > 0)) {
          bestBySession.set(sid, { docId: node.id, ts: score })
        }
      }
    }
    let bindingsChanged = false
    const nextBindings = { ...sessionBindings }
    for (const [sid, docId] of Object.entries(nextBindings)) {
      if (docId && !knownIds.has(docId)) {
        delete nextBindings[sid]
        bindingsChanged = true
      }
    }
    for (const [sid, entry] of bestBySession.entries()) {
      if (detachedSessions.has(sid)) continue
      if (nextBindings[sid] !== entry.docId) {
        nextBindings[sid] = entry.docId
        bindingsChanged = true
      }
    }
    if (bindingsChanged) {
      sessionBindings = nextBindings
    }

    // Prune tab bindings pointing to shredded/deleted docs without ever auto-populating fresh tabs.
    let tabBindingsChanged = false
    const nextTabBindings = { ...tabBindings }
    for (const [tKey, docId] of Object.entries(nextTabBindings)) {
      if (docId && !knownIds.has(docId)) {
        delete nextTabBindings[tKey]
        tabBindingsChanged = true
      }
    }
    if (tabBindingsChanged) {
      tabBindings = nextTabBindings
    }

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
    if (tabsChanged || bindingsChanged || tabBindingsChanged) persist()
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
        sessionBindings,
        tabBindings,
        lastActiveSessionId,
      }
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    setLastActiveSessionId(sessionId) {
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
      if (!sid || lastActiveSessionId === sid) return
      lastActiveSessionId = sid
    },
    getLastActiveSessionId() {
      return lastActiveSessionId
    },
    getSessionDocId(sessionId) {
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
      if (!sid) return null
      return sessionBindings[sid] || null
    },
    getTabDocId(tabKey) {
      const key = typeof tabKey === 'string' && tabKey.trim() ? tabKey.trim() : ''
      if (!key) return null
      return tabBindings[key] || null
    },
    bindTab(tabKey, docId, { sessionId = null } = {}) {
      const key = typeof tabKey === 'string' && tabKey.trim() ? tabKey.trim() : ''
      if (!key) return
      const normalized = typeof docId === 'string' && docId.trim() ? docId.trim() : null
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
      if (normalized) {
        extraEssayIds.add(normalized)
        unpinnedIds.delete(normalized)
        if (!openTabIds.includes(normalized)) {
          openTabIds = [...openTabIds, normalized]
        }
        tabBindings = { ...tabBindings, [key]: normalized }
        activeDocId = normalized
        if (sid) {
          detachedSessions.delete(sid)
          sessionBindings = { ...sessionBindings, [sid]: normalized }
        }
      } else {
        if (Object.prototype.hasOwnProperty.call(tabBindings, key)) {
          const next = { ...tabBindings }
          delete next[key]
          tabBindings = next
        }
        liveDraftMetaBySession.delete(key)
        if (sid) {
          detachedSessions.add(sid)
          if (Object.prototype.hasOwnProperty.call(sessionBindings, sid)) {
            const nextSess = { ...sessionBindings }
            delete nextSess[sid]
            sessionBindings = nextSess
          }
        }
      }
      persist()
      notify()
    },
    unbindTab(tabKey) {
      const key = typeof tabKey === 'string' && tabKey.trim() ? tabKey.trim() : ''
      if (!key) return
      let changed = false
      if (Object.prototype.hasOwnProperty.call(tabBindings, key)) {
        const next = { ...tabBindings }
        delete next[key]
        tabBindings = next
        changed = true
      }
      if (liveDraftMetaBySession.delete(key)) changed = true
      if (changed) {
        persist()
        notify()
      }
    },
    getTabCountForDoc(docId) {
      if (typeof docId !== 'string' || !docId) return 0
      let count = 0
      for (const bound of Object.values(tabBindings)) {
        if (bound === docId) count += 1
      }
      return count
    },
    evictDoc(docId) {
      if (typeof docId !== 'string' || !docId) return
      extraEssayIds.delete(docId)
      unpinnedIds.add(docId)
      openTabIds = openTabIds.filter((id) => id !== docId)
      if (activeDocId === docId) activeDocId = openTabIds[0] || null
      const nextSess = { ...sessionBindings }
      for (const [sid, bound] of Object.entries(nextSess)) {
        if (bound === docId) {
          delete nextSess[sid]
          detachedSessions.add(sid)
        }
      }
      sessionBindings = nextSess
      const nextTabs = { ...tabBindings }
      for (const [tKey, bound] of Object.entries(nextTabs)) {
        if (bound === docId) {
          delete nextTabs[tKey]
          liveDraftMetaBySession.delete(tKey)
        }
      }
      tabBindings = nextTabs
      if (fieldState && Array.isArray(fieldState.nodes)) {
        fieldState = {
          ...fieldState,
          nodes: fieldState.nodes.filter((n) => n && n.id !== docId && n.parent_id !== docId),
          live_projections: Array.isArray(fieldState.live_projections)
            ? fieldState.live_projections.filter((p) => p && p.doc_id !== docId)
            : [],
        }
        recomputeEssays(fieldState)
      }
      persist()
      notify()
    },
    bindSession(sessionId, docId) {
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
      if (!sid) return
      const normalized = typeof docId === 'string' && docId.trim() ? docId.trim() : null
      if (normalized) {
        detachedSessions.delete(sid)
        extraEssayIds.add(normalized)
        unpinnedIds.delete(normalized)
        if (!openTabIds.includes(normalized)) {
          openTabIds = [...openTabIds, normalized]
        }
        sessionBindings = { ...sessionBindings, [sid]: normalized }
        activeDocId = normalized
      } else {
        detachedSessions.add(sid)
        if (Object.prototype.hasOwnProperty.call(sessionBindings, sid)) {
          const next = { ...sessionBindings }
          delete next[sid]
          sessionBindings = next
        }
      }
      persist()
      notify()
    },
    getBoundSessionCount(docId) {
      if (typeof docId !== 'string' || !docId) return 0
      const holders = new Set()
      let hasTabHolders = false
      for (const [tKey, bound] of Object.entries(tabBindings)) {
        if (bound === docId) {
          holders.add(`tab:${tKey}`)
          hasTabHolders = true
        }
      }
      if (!hasTabHolders) {
        for (const [sid, bound] of Object.entries(sessionBindings)) {
          if (bound === docId) holders.add(`sess:${sid}`)
        }
        const docNode = essays.find((n) => n && n.id === docId)
        if (docNode) {
          const bs = parseLocalMeta(docNode).bound_sessions
          if (bs && typeof bs === 'object' && !Array.isArray(bs)) {
            for (const [sid, val] of Object.entries(bs)) {
              if (sid && val && !detachedSessions.has(sid)) {
                const override = sessionBindings[sid]
                if (!override || override === docId) holders.add(`sess:${sid}`)
              }
            }
          }
        }
      }
      return holders.size
    },
    setLiveDraftMeta(sessionId, meta) {
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
      if (!sid) return
      const prev = liveDraftMetaBySession.get(sid)
      const next = {
        title: typeof meta?.title === 'string' ? meta.title : '',
        dirty: Boolean(meta?.dirty),
        mirrorPath: typeof meta?.mirrorPath === 'string' ? meta.mirrorPath : '',
      }
      if (prev && prev.title === next.title && prev.dirty === next.dirty && prev.mirrorPath === next.mirrorPath) {
        return
      }
      liveDraftMetaBySession.set(sid, next)
      notify()
    },
    getLiveDraftMeta(sessionId) {
      const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : ''
      return sid ? (liveDraftMetaBySession.get(sid) || null) : null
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
    getLoadedDetailDocId() {
      return loadedDetailDocId
    },
    setLoadedDetailDocId(docId) {
      loadedDetailDocId = typeof docId === 'string' && docId ? docId : null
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
.stet-wb--sidebarTab { height: 100%; min-height: 0; border-radius: 0; box-shadow: none; background: var(--dsw-alias-bg-base, transparent); color-scheme: inherit; }
.stet-wb--sidebarTab .stet-wb-header { background: var(--dsw-alias-bg-layer-1, rgba(128, 128, 128, 0.06)); }
.stet-wb-header--tab { padding: 5px 10px; }
.stet-wb-tabMeta { display: flex; align-items: center; gap: 6px; min-width: 0; flex: 1 1 auto; }
.stet-wb-blankStage { position: relative; flex: 1 1 auto; min-height: 0; display: flex; flex-direction: column; overflow: auto; }
.stet-wb-blankMoreBtn { position: absolute; top: 8px; right: 10px; z-index: 4; opacity: 0.48; transition: opacity 120ms ease, background 120ms ease, color 120ms ease; }
.stet-wb-blankMoreBtn:hover, .stet-wb-blankMoreBtn[aria-expanded="true"] { opacity: 1; }
.stet-wb--sidebarTab .stet-wb-formatBar { background: transparent; }
.stet-wb--sidebarTab .stet-wb-footer { background: var(--dsw-alias-bg-layer-1, rgba(128, 128, 128, 0.06)); }
.stet-wb--sidebarTab .stet-wb-cmHost .cm-editor { font-size: 14px; line-height: 1.7; color: var(--dsw-alias-label-primary, inherit); }
.stet-wb--sidebarTab .stet-wb-cmHost .cm-scroller { padding: 12px 14px; }
.stet-wb--sidebarTab .stet-wb-cmHost .cm-content { max-width: none; width: 100%; margin: 0; caret-color: var(--dsw-alias-label-primary, currentColor); }
.stet-wb-lazySheet { flex: 1 1 auto; width: 100%; height: 100%; min-height: 200px; box-sizing: border-box; border: 0; outline: none; resize: none; background: transparent; color: var(--dsw-alias-label-primary, inherit); font: inherit; font-size: 14px; line-height: 1.7; padding: 12px 36px 12px 14px; max-width: none; margin: 0; }
.stet-wb-lazySheet::placeholder { color: var(--dsw-alias-label-caption, rgb(129, 133, 140)); }
.stet-wb-subtoggle { display: inline-flex; align-items: center; gap: 3px; height: 22px; padding: 0 7px; border: 0; border-radius: var(--dsw-radius-sm, 4px); background: transparent; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(128, 128, 128, 0.2)); color: var(--dsw-alias-label-secondary, inherit); font: inherit; font-size: 11px; line-height: 1; cursor: pointer; flex: none; transition: background 120ms ease, color 120ms ease; }
.stet-wb-subtoggle:hover:not(:disabled) { background: var(--dsw-alias-interactive-bg-hover, rgba(128, 128, 128, 0.12)); color: var(--dsw-alias-label-primary, inherit); }
.stet-wb-subtoggle[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-active, rgba(128, 128, 128, 0.2)); color: var(--dsw-alias-label-primary, inherit); font-weight: 600; }
.stet-wb-subtoggle:disabled { opacity: 0.4; cursor: not-allowed; }
.stet-wb-sharedPill { display: inline-flex; align-items: center; padding: 1px 6px; border-radius: 999px; font-size: 10px; font-weight: 500; flex: none; background: rgba(122, 170, 255, 0.14); color: var(--dsw-alias-state-business-primary, rgb(147, 197, 253)); }
.stet-wb-tabTitleWrap { display: inline-flex; align-items: center; gap: 5px; min-width: 0; max-width: 100%; }
.stet-wb-tabTitleText { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
.stet-wb-tabDirtyDot { width: 5px; height: 5px; border-radius: 999px; flex: none; background: rgba(251, 191, 36, 0.85); }
.stet-wb-headerDraftBtn { display: inline-flex; align-items: center; gap: 5px; height: 26px; padding: 0 8px; border: 0; border-radius: var(--dsw-radius-md, 6px); background: transparent; color: var(--dsw-alias-label-secondary, inherit); font: inherit; font-size: 12px; cursor: pointer; white-space: nowrap; transition: background 120ms ease, color 120ms ease; }
.stet-wb-headerDraftBtn:hover { background: var(--dsw-alias-interactive-bg-hover, rgba(128, 128, 128, 0.12)); color: var(--dsw-alias-label-primary, inherit); }
.stet-wb-headerDraftBtn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-hover, rgba(128, 128, 128, 0.12)); color: var(--dsw-alias-label-primary, inherit); }
.stet-wb-layoutToggle { display: inline-flex; align-items: center; border-radius: var(--dsw-radius-sm, 4px); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); background: rgba(0, 0, 0, 0.18); overflow: hidden; flex: none; }
.stet-wb-layoutBtn { border: 0; background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11px; line-height: 16px; padding: 2px 8px; cursor: pointer; white-space: nowrap; transition: background 120ms ease, color 120ms ease; }
.stet-wb-layoutBtn:hover { color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-layoutBtn[aria-pressed="true"] { background: var(--dsw-alias-interactive-bg-active, rgba(255, 255, 255, 0.14)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); font-weight: 600; }
.stet-wb-canvasSplit { flex: 1 1 auto; min-height: 0; min-width: 0; display: flex; flex-direction: row; overflow: hidden; position: relative; }
.stet-wb--classic .stet-wb-canvasSplit { flex-direction: column; }
.stet-wb-prosePane { flex: 1 1 auto; min-width: 0; min-height: 0; display: flex; flex-direction: column; overflow: auto; overscroll-behavior: contain; }
.stet-wb--writingFocus .stet-wb-cmHost .cm-editor { font-size: 14.5px; line-height: 1.72; }
.stet-wb--writingFocus .stet-wb-cmHost .cm-scroller { padding: 12px 14px; }
.stet-wb--writingFocus .stet-wb-cmHost .cm-content { max-width: none; width: 100%; margin: 0; }
.stet-wb-provBadge { display: inline-flex; align-items: center; padding: 1px 6px; border-radius: var(--dsw-radius-xs, 3px); font-size: 10px; font-weight: 600; }
.stet-wb-provBadge--peer { background: rgba(245, 158, 11, 0.16); color: rgb(251, 191, 36); box-shadow: inset 0 0 0 .5px rgba(245, 158, 11, 0.38); }
.stet-wb-provBadge--canon { background: rgba(52, 211, 153, 0.14); color: rgb(110, 231, 183); box-shadow: inset 0 0 0 .5px rgba(52, 211, 153, 0.34); }
.stet-wb-provBadge--bot { background: rgba(122, 170, 255, 0.15); color: rgb(147, 197, 253); box-shadow: inset 0 0 0 .5px rgba(122, 170, 255, 0.34); }
.stet-wb-graphDrawer { position: absolute; top: 38px; right: 0; bottom: 0; width: min(520px, 88%); min-width: 240px; max-width: 96%; z-index: 18; display: flex; flex-direction: column; background: rgba(18, 19, 23, 0.96); border-left: .5px solid var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16)); box-shadow: -8px 0 28px rgba(0, 0, 0, 0.45); overflow: auto; overscroll-behavior: contain; }
.stet-wb-graphDrawerResize { position: absolute; top: 0; bottom: 0; left: -4px; width: 9px; cursor: col-resize; z-index: 20; touch-action: none; }
.stet-wb-graphDrawerResize:hover::after, .stet-wb-graphDrawerResize[data-dragging="true"]::after { content: ""; position: absolute; top: 0; bottom: 0; left: 4px; width: 2px; background: var(--dsw-alias-link, #D4AF37); }
.stet-wb-graphDrawerHead { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 7px 10px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); background: var(--dsw-alias-bg-layer-1, rgb(31, 32, 36)); font-size: 12px; font-weight: 600; flex: none; }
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
.stet-wb-cmHost .cm-scroller { padding: 12px 14px; font-family: inherit; overflow: auto; overscroll-behavior: contain; }
.stet-wb-cmHost .cm-content { caret-color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); min-height: 120px; padding: 0; }
.stet-wb-cmHost .cm-line { padding: 0; }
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
.stet-wb-citeDrawer { border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); padding: 8px 10px; display: flex; flex-direction: column; gap: 6px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); }
.stet-wb-citeRow { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.stet-wb-citeInput { flex: 1 1 130px; height: 23px; padding: 0 7px; border-radius: var(--dsw-radius-sm, 4px); border: 0; box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14)); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); color: inherit; font: inherit; font-size: 11.5px; outline: none; }
.stet-wb-fileBar { display: flex; align-items: center; gap: 6px; padding: 4px 10px; border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.06)); background: rgba(24, 24, 27, 0.48); font-size: 11px; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); min-width: 0; flex: none; }
.stet-wb-filePath { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1 1 0%; min-width: 0; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); }
.stet-wb-syncPill { display: inline-flex; align-items: center; gap: 4px; padding: 1px 6px; border-radius: 999px; font-size: 10.5px; font-weight: 500; flex: none; background: rgba(148, 163, 184, 0.14); color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); }
.stet-wb-syncPill[data-stet-sync-state="synced"] { background: rgba(52, 211, 153, 0.14); color: rgb(110, 231, 183); }
.stet-wb-syncPill[data-stet-sync-state="saving"], .stet-wb-syncPill[data-stet-sync-state="pulling"] { background: rgba(251, 191, 36, 0.15); color: rgb(253, 224, 71); }
.stet-wb-syncPill[data-stet-sync-state="conflict"], .stet-wb-syncPill[data-stet-sync-state="missing"], .stet-wb-syncPill[data-stet-sync-state="error"] { background: rgba(244, 63, 94, 0.18); color: rgb(253, 164, 175); }
.stet-wb-filePicker { padding: 8px 10px; background: var(--dsw-alias-bg-layer-1, rgb(35, 35, 36)); border-bottom: .5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); display: flex; flex-direction: column; gap: 7px; flex: none; }
.stet-wb-filePickerRow { display: flex; align-items: center; gap: 5px; flex-wrap: wrap; }
.stet-wb-fileBrowserHead { display: flex; align-items: center; justify-content: space-between; gap: 6px; font-size: 11px; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); }
.stet-wb-fileBrowserDir { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 10.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; flex: 1 1 0%; min-width: 0; }
.stet-wb-fileBrowserList { max-height: 170px; overflow-y: auto; overscroll-behavior: contain; display: flex; flex-direction: column; gap: 2px; padding: 3px; border-radius: var(--dsw-radius-sm, 4px); background: var(--dsw-alias-bg-base, rgb(21, 21, 23)); box-shadow: inset 0 0 0 .5px var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); }
.stet-wb-fileBrowserItem { display: flex; align-items: center; justify-content: space-between; gap: 8px; padding: 4px 7px; border: 0; border-radius: var(--dsw-radius-xs, 3px); background: transparent; color: var(--dsw-alias-label-secondary, rgb(207, 211, 214)); font: inherit; font-size: 11.5px; text-align: left; cursor: pointer; }
.stet-wb-fileBrowserItem:hover { background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08)); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-wb-conflict { padding: 6px 10px; border-bottom: .5px solid rgba(251, 191, 36, 0.35); background: rgba(245, 158, 11, 0.14); color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap; font-size: 11.5px; flex: none; }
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

  const docOwnedNodeIds = new Set()
  if (docId) docOwnedNodeIds.add(docId)
  for (const n of allNodes) {
    if (n && typeof n.id === 'string' && docId && n.parent_id === docId) {
      docOwnedNodeIds.add(n.id)
    }
  }
  const scopedStateDpoPairs = (Array.isArray(state?.dpo_pairs) ? state.dpo_pairs : []).filter((pair) => {
    if (!pair || typeof pair.rejected_text !== 'string') return false
    if (!docId) return true
    if (typeof pair.meme_or_node_id === 'string' && docOwnedNodeIds.has(pair.meme_or_node_id)) return true
    if (typeof pair.prompt_context === 'string' && pair.prompt_context.includes(docId)) return true
    return false
  })
  const dpoPairs = [
    ...(Array.isArray(burstGraphData?.dpo_pairs) ? burstGraphData.dpo_pairs : []),
    ...scopedStateDpoPairs,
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
  const useIsoLayoutEffect = typeof window !== 'undefined' && typeof React.useLayoutEffect === 'function'
    ? React.useLayoutEffect
    : useEffect
  const BurstSemanticMap = createV8BurstMap(React)
  const paletteStore = options.paletteStore || createPaletteStore({ storage: options.storage })
  let openBurstMapPanelHandler = typeof options.onOpenBurstMap === 'function' ? options.onOpenBurstMap : null
  let openDraftDocHandler = typeof options.onOpenDraft === 'function' ? options.onOpenDraft : null
  const setOpenBurstMapHandler = (fn) => {
    openBurstMapPanelHandler = typeof fn === 'function' ? fn : null
    return () => {
      if (openBurstMapPanelHandler === fn) openBurstMapPanelHandler = null
    }
  }
  const setOpenDraftDocHandler = (fn) => {
    openDraftDocHandler = typeof fn === 'function' ? fn : null
    return () => {
      if (openDraftDocHandler === fn) openDraftDocHandler = null
    }
  }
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
  const fileSyncPollMs = Number.isFinite(options.fileSyncPollMs) && options.fileSyncPollMs >= 0
    ? options.fileSyncPollMs
    : (typeof globalThis.window !== 'undefined' && Number.isFinite(globalThis.window.__DSH_STET_FILE_SYNC_MS__)
      ? globalThis.window.__DSH_STET_FILE_SYNC_MS__
      : DEFAULT_FILE_SYNC_POLL_MS)
  const resolvePortal = () => {
    if (typeof options.createPortal === 'function') return options.createPortal
    if (typeof options.resolveReactDom === 'function') {
      const rd = options.resolveReactDom()
      if (rd && typeof rd.createPortal === 'function') return rd.createPortal.bind(rd)
    }
    return null
  }

  // Persistent live editor parking slot across DSH thread switches: when switching threads
  // unmounts and remounts `<EssayWorkbench />` in the same frame, we detach & reparent the live
  // CodeMirror 6 + Automerge DOM node synchronously before paint (zero flash, zero network lag).
  const PARKED_EDITOR_TTL_MS = 60_000
  let parkedEditor = null
  const disposeParkedEditor = () => {
    if (!parkedEditor) return
    if (parkedEditor.timer !== null) clearTimeout(parkedEditor.timer)
    const old = parkedEditor
    parkedEditor = null
    try { old.instance.dispose() } catch { /* ignore */ }
  }
  const parkEditor = ({ docId, instance, text, pulseStats, dirty = false }) => {
    disposeParkedEditor()
    if (!instance || typeof instance.detach !== 'function' || typeof instance.attachTo !== 'function') {
      try { instance?.dispose?.() } catch { /* ignore */ }
      return false
    }
    try { instance.detach() } catch { /* ignore */ }
    const timer = setTimeout(() => {
      disposeParkedEditor()
    }, PARKED_EDITOR_TTL_MS)
    if (timer && typeof timer.unref === 'function') timer.unref()
    parkedEditor = { docId, instance, text: String(text ?? ''), pulseStats: pulseStats || null, dirty: Boolean(dirty), timer }
    return true
  }
  const claimParkedEditor = (docId) => {
    if (!parkedEditor) return null
    if (parkedEditor.docId !== docId) {
      disposeParkedEditor()
      return null
    }
    if (parkedEditor.timer !== null) clearTimeout(parkedEditor.timer)
    const claimed = parkedEditor
    parkedEditor = null
    return claimed
  }

  // Persistent per-doc disk sync metadata cache (`docId -> { path, sha256, mtimeMs }`) so
  // switching threads preserves the last-synced hash without redundant disk reads.
  const mirrorSyncCache = new Map()

  const callV8 = (method, params = {}) =>
    callFieldHost(method, params, fetchImpl === undefined ? globalThis.fetch : fetchImpl)

  const callEssayFile = async (method, params = {}) => {
    const f = fetchImpl === undefined ? globalThis.fetch : fetchImpl
    if (typeof f !== 'function') {
      return { ok: false, error: { code: 'unavailable', message: 'Fetch API is unavailable.' } }
    }
    try {
      const resp = await f('/api/stet-essay', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        credentials: 'same-origin',
        body: JSON.stringify({ method, params }),
      })
      const body = await resp.json()
      if (body && typeof body === 'object' && typeof body.ok === 'boolean') {
        return body
      }
      return { ok: false, error: { code: 'invalid_response', message: 'Unexpected response from file bridge.' } }
    } catch (err) {
      return { ok: false, error: { code: 'network', message: err?.message || String(err) } }
    }
  }

  // Shared across EssayWorkbench (when a Draft tab is visible), DraftSessionCoordinator
  // (when all Draft tabs are hidden/closed), and handleDraftTabClosed (on tab `×` close).
  const visibleDraftTabsBySession = new Map()
  const lastSeenAgentRevBySession = new Map()
  const shreddingDocIds = new Set()

  const addVisibleDraftTab = (sid, key) => {
    if (!sid || !key) return
    let set = visibleDraftTabsBySession.get(sid)
    if (!set) {
      set = new Set()
      visibleDraftTabsBySession.set(sid, set)
    }
    set.add(key)
  }
  const removeVisibleDraftTab = (sid, key) => {
    if (!sid || !key) return
    const set = visibleDraftTabsBySession.get(sid)
    if (!set) return
    set.delete(key)
    if (set.size === 0) visibleDraftTabsBySession.delete(sid)
  }
  const hasVisibleDraftTab = (sid) => Boolean(sid && visibleDraftTabsBySession.get(sid)?.size > 0)

  const isDocProtectedFromCloseDelete = (docId, fieldState) => {
    if (!docId || !fieldState || !Array.isArray(fieldState.nodes)) return false
    const docNode = fieldState.nodes.find((n) => n && n.id === docId)
    if (!docNode) return false
    const local = parseLocalMeta(docNode)
    if (typeof local.mirror_path === 'string' && local.mirror_path.trim().length > 0) return true
    const meta = parseNodeMeta(docNode)
    if (typeof meta.edition === 'number' && meta.edition > 0) return true
    for (const child of fieldState.nodes) {
      if (!child || child.parent_id !== docId) continue
      if (child.kind === 'block') return true
      if (child.kind === 'snapshot') {
        const cMeta = parseNodeMeta(child)
        if (typeof cMeta.edition === 'number' && cMeta.edition > 0) return true
      }
    }
    return false
  }

  /**
   * Native `sidebarRight.registerCloseHandler` callback:
   * Closing a Draft tab (`×`) deletes uncommitted scratchpad drafts cleanly (so they never linger
   * or leak ghosts into future drafts), while preserving committed Editions and file-backed docs.
   */
  function handleDraftTabClosed({ sessionId, tab, sidebarRight } = {}) {
    const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    const tabIdentity = tab?.contentId || tab?.id || null
    const tabKey = makeDraftTabKey(sid, tabIdentity)
    const snapBefore = paletteStore.getSnapshot()
    const docId = tabKey ? paletteStore.getTabDocId(tabKey) : (sid ? paletteStore.getSessionDocId(sid) : null)

    if (tabKey) {
      removeVisibleDraftTab(sid, tabKey)
      paletteStore.unbindTab(tabKey)
    }

    const stillOpenInOtherTab = docId ? paletteStore.getTabCountForDoc(docId) > 0 : false
    const shouldDelete = Boolean(
      docId
      && !stillOpenInOtherTab
      && !isDocProtectedFromCloseDelete(docId, snapBefore.fieldState),
    )

    if (shouldDelete) {
      shreddingDocIds.add(docId)
      paletteStore.evictDoc(docId)
      void callV8('shred_scratchpad', { doc_id: docId })
        .catch(() => {})
        .finally(() => {
          setTimeout(() => { shreddingDocIds.delete(docId) }, 1500)
          void paletteStore.fetchFieldState(
            () => callV8('field_state', { scope: 'palette' }),
            { force: true },
          ).catch(() => {})
        })
    }

    if (sid) {
      const remainingTabs = (typeof sidebarRight?.tabsIn === 'function' ? (sidebarRight.tabsIn(sid) || []) : [])
        .filter((t) => t && t.kind === STET_DRAFT_TAB_KIND && t.id !== tab?.id)
      const fallbackTab = remainingTabs[remainingTabs.length - 1] || null
      const fallbackKey = fallbackTab ? makeDraftTabKey(sid, fallbackTab) : null
      const nextSessionDocId = fallbackKey ? paletteStore.getTabDocId(fallbackKey) : null
      paletteStore.bindSession(sid, nextSessionDocId)
      void callV8('set_active_composition', {
        session_id: sid,
        doc_id: nextSessionDocId,
      }).catch(() => {})
    }

    return { closedDocId: docId, deleted: shouldDelete }
  }

  function usePaletteSnapshot() {
    const [, bump] = useState(0)
    useEffect(() => paletteStore.subscribe(() => bump((n) => n + 1)), [])
    return paletteStore.getSnapshot()
  }

  function useWorkbenchHost() {
    const [hostEl, setHostEl] = useState(() => findWorkbenchHostElement())
    useIsoLayoutEffect(() => {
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
    card.rationale ? h('div', { style: { fontSize: '11.5px', opacity: 0.85 } }, renderCjk(React, card.rationale)) : null,
    isInlineEdit && !editing
      ? h('div', { className: 'stet-wb-diff' },
        currentBlockText
          ? h(React.Fragment, null,
            h('span', { style: { opacity: 0.72 } }, renderCjk(React, `Current: “${currentBlockText}” → `)),
            h('strong', null, renderCjk(React, `“${card.body || ''}”`)))
          : h('strong', null, renderCjk(React, card.body || '')))
      : (!editing ? h('div', { style: { fontSize: '12px' } }, renderCjk(React, card.body || '')) : null),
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

  function DraftTabIcon({ className, size = 15 } = {}) {
    return h('svg', {
      className,
      width: size,
      height: size,
      viewBox: '0 0 16 16',
      fill: 'none',
      stroke: 'currentColor',
      strokeWidth: '1.35',
      strokeLinecap: 'round',
      strokeLinejoin: 'round',
      'aria-hidden': 'true',
    },
    h('path', { d: 'M3.5 2.5h6.75L13 5.25v8.25a.75.75 0 0 1-.75.75h-8.75a.75.75 0 0 1-.75-.75V3.25a.75.75 0 0 1 .75-.75Z' }),
    h('path', { d: 'M10 2.5v3h3' }),
    h('path', { d: 'M5.25 8h5.5M5.25 10.75h3.75' }))
  }

  function BurstMapTabIcon({ className, size = 15 } = {}) {
    return h('svg', {
      className,
      width: size,
      height: size,
      viewBox: '0 0 16 16',
      fill: 'none',
      stroke: 'currentColor',
      strokeWidth: '1.35',
      strokeLinecap: 'round',
      strokeLinejoin: 'round',
      'aria-hidden': 'true',
    },
    h('circle', { cx: '3.5', cy: '4', r: '1.75' }),
    h('circle', { cx: '12.5', cy: '4', r: '1.75' }),
    h('circle', { cx: '8', cy: '12', r: '1.9' }),
    h('path', { d: 'M5.25 4h5.5M4.5 5.6 7 10.3M11.5 5.6 9 10.3' }))
  }

  function EssayWorkbench({
    inlineDock = false,
    sessionId = null,
    tabId = null,
    initialDocId = null,
    mode = null,
    tabVisible = true,
  } = {}) {
    const isSidebarTab = mode === 'sidebar-tab'
    const normalizedSessionId = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    const isSessionScoped = Boolean(normalizedSessionId)
    const effectiveTabKey = isSidebarTab ? makeDraftTabKey(normalizedSessionId, tabId) : null
    const isTabScoped = Boolean(isSidebarTab && effectiveTabKey && tabId)
    const snap = usePaletteSnapshot()
    const effectiveDocId = isTabScoped
      ? (snap.tabBindings?.[effectiveTabKey] || null)
      : (isSessionScoped
        ? (snap.sessionBindings?.[normalizedSessionId] || null)
        : snap.activeDocId)

    // Honor explicit initial docId (e.g., opened via Stet Console or agent-created tab params) once on mount.
    const appliedInitialDocRef = useRef(null)
    useEffect(() => {
      if (!isTabScoped || !initialDocId) return
      if (appliedInitialDocRef.current === initialDocId) return
      appliedInitialDocRef.current = initialDocId
      if (!paletteStore.getTabDocId(effectiveTabKey)) {
        paletteStore.bindTab(effectiveTabKey, initialDocId, { sessionId: normalizedSessionId })
      }
    }, [isTabScoped, effectiveTabKey, initialDocId, normalizedSessionId])
    const [layoutPreset, setLayoutPreset] = useState(() => readStoredLayoutPreset(options.storage))
    const [loading, setLoading] = useState(!snap.fieldState)
    const [busyAction, setBusyAction] = useState(null)
    const [saving, setSaving] = useState(false)
    const [dirty, setDirty] = useState(false)
    const [lazyText, setLazyText] = useState('')
    const lazyTextRef = useRef('')
    lazyTextRef.current = lazyText
    const lazyMaterializeTimerRef = useRef(null)
    const lazyMaterializingRef = useRef(null)
    const pendingLazySelectionRef = useRef(null)
    const pendingLazyTextRef = useRef(null)
    const [liveText, setLiveText] = useState(() => (
      !isSidebarTab && parkedEditor && effectiveDocId && parkedEditor.docId === effectiveDocId
        ? parkedEditor.text
        : ''
    ))
    const [editionBadge, setEditionBadge] = useState(null)
    const [notice, setNotice] = useState(null)
    const [error, setError] = useState(null)
    const [allDrawerOpen, setAllDrawerOpen] = useState(false)
    const [moreMenuOpen, setMoreMenuOpen] = useState(false)
    const [filePickerOpen, setFilePickerOpen] = useState(false)
    const [filePathInput, setFilePathInput] = useState('')
    const [browseDir, setBrowseDir] = useState(() => readJsonStorage(
      options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
      PALETTE_BROWSE_DIR_KEY,
      '',
    ) || '')
    const [browseParentDir, setBrowseParentDir] = useState(null)
    const [browseEntries, setBrowseEntries] = useState([])
    const [browseLoading, setBrowseLoading] = useState(false)
    const [browseError, setBrowseError] = useState(null)
    const [fileSyncStatus, setFileSyncStatus] = useState('idle')
    const [fileConflict, setFileConflict] = useState(null)
    const [burstMapOpen, setBurstMapOpen] = useState(false)
    const [graphDrawerWidth, setGraphDrawerWidth] = useState(() => {
      const saved = Number(readJsonStorage(
        options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
        PALETTE_GRAPH_DRAWER_WIDTH_KEY,
        null,
      ))
      return Number.isFinite(saved) && saved >= 240 && saved <= 1200 ? Math.round(saved) : null
    })
    const [draggingDrawerResize, setDraggingDrawerResize] = useState(false)
    const graphDrawerWidthRef = useRef(graphDrawerWidth)
    graphDrawerWidthRef.current = graphDrawerWidth
    const drawerResizeCleanupRef = useRef(null)
    useEffect(() => () => {
      if (typeof drawerResizeCleanupRef.current === 'function') {
        drawerResizeCleanupRef.current()
        drawerResizeCleanupRef.current = null
      }
    }, [])
    const startDrawerWidthResize = useCallback((startEvent) => {
      if (!startEvent || drawerResizeCleanupRef.current) return
      if (typeof startEvent.button === 'number' && startEvent.button !== 0) return
      startEvent.preventDefault?.()
      const startX = Number(startEvent.clientX)
      if (!Number.isFinite(startX)) return
      const asideEl = startEvent.currentTarget?.parentElement
      const measured = asideEl?.getBoundingClientRect?.().width || 0
      const startW = graphDrawerWidthRef.current || (measured > 0 ? Math.round(measured) : 480)
      setDraggingDrawerResize(true)
      const onMove = (ev) => {
        const curX = Number(ev?.clientX)
        if (!Number.isFinite(curX)) return
        const nextW = Math.max(240, Math.min(1200, Math.round(startW + (startX - curX))))
        graphDrawerWidthRef.current = nextW
        setGraphDrawerWidth(nextW)
      }
      const cleanup = (persist) => {
        drawerResizeCleanupRef.current = null
        setDraggingDrawerResize(false)
        if (persist && graphDrawerWidthRef.current) {
          writeJsonStorage(
            options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
            PALETTE_GRAPH_DRAWER_WIDTH_KEY,
            graphDrawerWidthRef.current,
          )
        }
        if (typeof window !== 'undefined') {
          window.removeEventListener('pointermove', onMove)
          window.removeEventListener('pointerup', onEnd)
          window.removeEventListener('pointercancel', onEnd)
          window.removeEventListener('mousemove', onMove)
          window.removeEventListener('mouseup', onEnd)
        }
      }
      const onEnd = () => cleanup(true)
      drawerResizeCleanupRef.current = () => cleanup(false)
      if (typeof window !== 'undefined') {
        window.addEventListener('pointermove', onMove)
        window.addEventListener('pointerup', onEnd)
        window.addEventListener('pointercancel', onEnd)
        window.addEventListener('mousemove', onMove)
        window.addEventListener('mouseup', onEnd)
      }
    }, [])
    const [hasEditorSelection, setHasEditorSelection] = useState(false)
    const [citeOpen, setCiteOpen] = useState(false)
    const [citeQuote, setCiteQuote] = useState('')
    const [citeTitle, setCiteTitle] = useState('')
    const [citeUrl, setCiteUrl] = useState('')
    const [citeStance, setCiteStance] = useState('stet:quotes')
    const [chatPinned, setChatPinned] = useState(false)
    const [pulseStats, setPulseStats] = useState({ batches: 0, events: 0, sent: 0, pending: 0, burstActive: false, error: null })
    const [isTypingBurst, setIsTypingBurst] = useState(false)

    const cmHostRef = useRef(null)
    const mountedEditorRef = useRef(null)
    const autosaveTimerRef = useRef(null)
    const burstSilenceTimerRef = useRef(null)
    const saveNowRef = useRef(null)
    const dirtyRef = useRef(false)
    const editEpochRef = useRef(0)
    const saveInFlightRef = useRef(null)
    const shreddingDocIdRef = useRef(null)
    const projectionsMapRef = useRef(new Map())
    const lastAgentRevRef = useRef(null)
    const syncInFlightRef = useRef(false)
    const fileSyncInFlightRef = useRef(false)
    const suppressDiskWriteRef = useRef(false)
    const fileConflictRef = useRef(fileConflict)
    fileConflictRef.current = fileConflict
    const updateFileConflict = useCallback((next) => {
      fileConflictRef.current = next
      setFileConflict(next)
    }, [])
    const pulseStatsRef = useRef(pulseStats)
    pulseStatsRef.current = pulseStats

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

    const selectDocForScope = useCallback((docId) => {
      const normalized = typeof docId === 'string' && docId.trim() ? docId.trim() : null
      if (isTabScoped) {
        paletteStore.bindTab(effectiveTabKey, normalized, { sessionId: normalizedSessionId })
        if (normalizedSessionId) {
          void callV8('set_active_composition', {
            session_id: normalizedSessionId,
            doc_id: normalized,
          }).catch(() => {})
        }
      } else if (isSessionScoped) {
        paletteStore.bindSession(normalizedSessionId, normalized)
        void callV8('set_active_composition', {
          session_id: normalizedSessionId,
          doc_id: normalized,
        }).catch(() => {})
      } else if (normalized) {
        paletteStore.openEssay(normalized)
        void callV8('set_active_composition', { doc_id: normalized }).catch(() => {})
      }
    }, [isTabScoped, effectiveTabKey, isSessionScoped, normalizedSessionId])

    const refreshField = useCallback(async ({ force = false, docIdOverride } = {}) => {
      const currentSnap = paletteStore.getSnapshot()
      const currentBoundId = isTabScoped
        ? (currentSnap.tabBindings?.[effectiveTabKey] || null)
        : (isSessionScoped ? currentSnap.sessionBindings?.[normalizedSessionId] || null : currentSnap.activeDocId)
      const targetDocId = docIdOverride !== undefined ? docIdOverride : currentBoundId
      try {
        const nextState = await paletteStore.fetchFieldState(
          (currentActiveId) => {
            const scopedDocId = docIdOverride !== undefined
              ? docIdOverride
              : (isSessionScoped ? targetDocId : (currentActiveId || targetDocId))
            return callV8('field_state', {
              scope: 'palette',
              ...(scopedDocId ? { active_doc_id: scopedDocId } : {}),
            })
          },
          { force },
        )
        const updatedSnap = paletteStore.getSnapshot()
        const resolvedId = isTabScoped
          ? (updatedSnap.tabBindings?.[effectiveTabKey] || null)
          : (isSessionScoped
            ? (updatedSnap.sessionBindings?.[normalizedSessionId] || null)
            : updatedSnap.activeDocId)
        if (resolvedId && (!targetDocId || resolvedId === targetDocId)) {
          paletteStore.setLoadedDetailDocId(resolvedId)
        }
        setError(null)
        return nextState
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
        return null
      } finally {
        setLoading(false)
      }
    }, [isTabScoped, effectiveTabKey, isSessionScoped, normalizedSessionId])

    useEffect(() => {
      const currentSnap = paletteStore.getSnapshot()
      if (
        currentSnap.fieldState
        && (!effectiveDocId || paletteStore.getLoadedDetailDocId() === effectiveDocId)
      ) {
        setLoading(false)
        return
      }
      void refreshField()
    }, [refreshField, effectiveDocId])

    // When switching to a different note under palette-scoped `field_state`, fetch its child
    // blocks/snapshots/memes once so Ghost Replay and #meme chips reflect the active note.
    useEffect(() => {
      const currentId = effectiveDocId
      if (!currentId || !snap.fieldState) return
      if (paletteStore.getLoadedDetailDocId() === currentId) return
      paletteStore.setLoadedDetailDocId(currentId)
      void refreshField({ force: true, docIdOverride: currentId })
    }, [effectiveDocId, Boolean(snap.fieldState), refreshField])

    const state = snap.fieldState
    const activeDoc = useMemo(() => {
      if (!state || !effectiveDocId) return null
      return state.nodes.find((node) => node.id === effectiveDocId) || null
    }, [state, effectiveDocId])

    const boundSessionCount = useMemo(
      () => (activeDoc ? paletteStore.getBoundSessionCount(activeDoc.id) : 0),
      [activeDoc, snap.tabBindings, snap.sessionBindings, snap.essays],
    )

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
    const activeMirrorPath = typeof activeLocalMeta.mirror_path === 'string' && activeLocalMeta.mirror_path.trim()
      ? activeLocalMeta.mirror_path.trim()
      : ''
    const activeMirrorPathRef = useRef(activeMirrorPath)
    activeMirrorPathRef.current = activeMirrorPath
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

    const saveDraftForActive = useCallback(async ({
      skipDiskWrite = false,
      overrideMirrorPath,
      overrideMirrorSha256,
    } = {}) => {
      clearAutosaveTimer()
      const handle = mountedEditorRef.current
      if (!handle || !activeDoc) return null
      const docId = activeDoc.id
      if (shreddingDocIdRef.current === docId || shreddingDocIds.has(docId)) return null

      const startEpoch = editEpochRef.current
      const blocks = handle.getBlocks()
      const fullText = handle.getText()
      const amSnap = typeof handle.getAutomergeSnapshot === 'function'
        ? handle.getAutomergeSnapshot()
        : null
      const blockMoves = typeof handle.getBlockMoves === 'function'
        ? handle.getBlockMoves()
        : null
      const mirrorPath = overrideMirrorPath !== undefined
        ? overrideMirrorPath
        : (typeof activeLocalMeta.mirror_path === 'string' && activeLocalMeta.mirror_path.trim()
          ? activeLocalMeta.mirror_path.trim()
          : '')
      const cachedMirror = mirrorSyncCache.get(docId)
      const knownMirrorSha = overrideMirrorSha256 !== undefined
        ? overrideMirrorSha256
        : (cachedMirror && cachedMirror.path === mirrorPath
          ? cachedMirror.sha256
          : (typeof activeLocalMeta.mirror_sha256 === 'string' ? activeLocalMeta.mirror_sha256 : null))
      const fallbackTitle = mirrorPath ? fileBaseTitle(mirrorPath) : (activeLocalMeta.title || 'Untitled note')
      const title = deriveEssayTitle(fullText, fallbackTitle)
      const localMetaPatch = {
        essay: true,
        pinned: true,
        title,
        ...(mirrorPath ? { mirror_path: mirrorPath } : {}),
        ...(mirrorPath && knownMirrorSha ? { mirror_sha256: knownMirrorSha } : {}),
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

          // Automatically write through to the linked `.md`/`.txt` file on disk using SHA-256
          // optimistic concurrency so external edits are never silently overwritten.
          if (
            mirrorPath
            && !skipDiskWrite
            && !suppressDiskWriteRef.current
            && !fileConflictRef.current
          ) {
            setFileSyncStatus('saving')
            let expectedHash = knownMirrorSha
            if (!expectedHash) {
              const probe = await callEssayFile('read', { path: mirrorPath })
              if (probe.ok && probe.value) {
                expectedHash = probe.value.sha256
                mirrorSyncCache.set(docId, {
                  path: mirrorPath,
                  sha256: probe.value.sha256,
                  mtimeMs: probe.value.mtimeMs,
                })
                const baselineText = composeEssayMarkdown(activeDoc, activeProjections)
                if (probe.value.text !== baselineText && probe.value.text !== fullText) {
                  updateFileConflict({
                    path: mirrorPath,
                    diskText: probe.value.text,
                    diskSha256: probe.value.sha256,
                  })
                  dirtyRef.current = true
                  setDirty(true)
                  setFileSyncStatus('conflict')
                  expectedHash = null
                }
              } else if (probe.error?.code === 'file_not_found') {
                setFileSyncStatus('missing')
                expectedHash = null
              }
            }
            if (expectedHash) {
              const written = await callEssayFile('write', {
                path: mirrorPath,
                text: fullText,
                expectedHash,
              })
              if (written.ok && written.value) {
                mirrorSyncCache.set(docId, {
                  path: mirrorPath,
                  sha256: written.value.sha256,
                  mtimeMs: written.value.mtimeMs,
                })
                setFileSyncStatus('synced')
                void callV8('update_local_meta', {
                  node_id: docId,
                  patch: { mirror_path: mirrorPath, mirror_sha256: written.value.sha256 },
                }).catch(() => {})
              } else if (written.error?.code === 'file_changed') {
                const latest = await callEssayFile('read', { path: mirrorPath })
                if (latest.ok && latest.value) {
                  updateFileConflict({
                    path: mirrorPath,
                    diskText: latest.value.text,
                    diskSha256: latest.value.sha256,
                  })
                }
                dirtyRef.current = true
                setDirty(true)
                setFileSyncStatus('conflict')
              } else if (written.error?.code === 'file_not_found') {
                setFileSyncStatus('missing')
                setError(`Linked file not found on disk: ${displayShortPath(mirrorPath)}`)
              } else {
                setFileSyncStatus('error')
                setError(written.error?.message || `Could not auto-sync to ${displayShortPath(mirrorPath)}.`)
              }
            }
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
    }, [activeDoc, activeLocalMeta, activeProjections, refreshField])

    saveNowRef.current = saveDraftForActive

    const clearLazyMaterializeTimer = () => {
      if (lazyMaterializeTimerRef.current !== null) {
        clearTimeout(lazyMaterializeTimerRef.current)
        lazyMaterializeTimerRef.current = null
      }
    }

    const materializeLazyDraft = useCallback(async (seedTextOverride) => {
      clearLazyMaterializeTimer()
      if (!isSessionScoped) return null
      if (lazyMaterializingRef.current) return lazyMaterializingRef.current
      const currentBound = isTabScoped
        ? paletteStore.getTabDocId(effectiveTabKey)
        : paletteStore.getSessionDocId(normalizedSessionId)
      if (currentBound) return currentBound
      const rawText = typeof seedTextOverride === 'string' ? seedTextOverride : lazyTextRef.current
      if (!rawText || rawText.trim().length === 0) return null

      const promise = (async () => {
        setSaving(true)
        setError(null)
        try {
          const latestText = lazyTextRef.current.length >= rawText.length ? lazyTextRef.current : rawText
          const title = deriveEssayTitle(latestText, 'Untitled draft')
          const nowMs = Date.now()
          const initialMeta = {
            essay: true,
            pinned: true,
            title,
            last_active_at: nowMs,
            bound_sessions: { [normalizedSessionId]: nowMs },
          }
          const created = await callV8('create_document', {
            text: latestText,
            kind: 'motif',
            visibility: 'public',
            local_meta: initialMeta,
          })
          if (!created || typeof created.id !== 'string') {
            throw new Error('stet-vaultd did not return a created draft node.')
          }
          const finalText = lazyTextRef.current.length >= latestText.length ? lazyTextRef.current : latestText
          const blocks = splitMarkdownDraftBlocks(finalText, [])
          await callV8('save_essay_draft', {
            doc_id: created.id,
            blocks,
            local_meta: { ...initialMeta, title: deriveEssayTitle(finalText, 'Untitled draft') },
          })
          await callV8('set_active_composition', {
            session_id: normalizedSessionId,
            doc_id: created.id,
          }).catch(() => {})
          await refreshField({ force: true, docIdOverride: created.id })
          // Preserve exact text (including trailing newlines or keystrokes typed while async create/save ran)
          // across the lazy-textarea -> CodeMirror 6 handoff.
          pendingLazyTextRef.current = lazyTextRef.current
          if (isTabScoped) {
            paletteStore.bindTab(effectiveTabKey, created.id, { sessionId: normalizedSessionId })
          } else {
            paletteStore.bindSession(normalizedSessionId, created.id)
          }
          setLazyText('')
          lazyTextRef.current = ''
          return created.id
        } catch (err) {
          setError(err && err.message ? err.message : String(err))
          return null
        } finally {
          setSaving(false)
        }
      })()
      lazyMaterializingRef.current = promise
      promise.finally(() => {
        if (lazyMaterializingRef.current === promise) {
          lazyMaterializingRef.current = null
        }
      })
      return promise
    }, [isTabScoped, effectiveTabKey, isSessionScoped, normalizedSessionId, refreshField])

    useEffect(() => () => clearLazyMaterializeTimer(), [])

    const materializeLazyRef = useRef(null)
    materializeLazyRef.current = materializeLazyDraft

    // Keep the host bridge informed of whichever Draft tab is currently visible in this thread
    // (including `null` when the user focuses a fresh blank Draft tab alongside an older tab).
    useEffect(() => {
      if (isSessionScoped) {
        if (!tabVisible || loading) return
        paletteStore.setLastActiveSessionId(normalizedSessionId)
        const activeIdForTab = activeDoc?.id || null
        if (activeIdForTab && shreddingDocIds.has(activeIdForTab)) return
        void callV8('set_active_composition', {
          session_id: normalizedSessionId,
          doc_id: activeIdForTab,
        }).catch(() => {})
        return
      }
      if (!activeDoc?.id) return
      void callV8('set_active_composition', { doc_id: activeDoc.id }).catch(() => {})
    }, [activeDoc?.id, isSessionScoped, normalizedSessionId, tabVisible, loading])

    // Flush unsaved edits when a keepMounted sidebar tab is hidden, and sync latest shared state when revealed.
    const prevTabVisibleRef = useRef(tabVisible)
    useEffect(() => {
      const wasVisible = prevTabVisibleRef.current
      prevTabVisibleRef.current = tabVisible
      if (!isSessionScoped) return
      if (tabVisible) {
        paletteStore.setLastActiveSessionId(normalizedSessionId)
      }
      if (wasVisible && !tabVisible) {
        if (activeDoc && shreddingDocIds.has(activeDoc.id)) return
        if (dirtyRef.current) {
          void saveNowRef.current?.()
        } else if (!activeDoc && lazyTextRef.current.trim()) {
          void materializeLazyRef.current?.()
        }
      } else if (!wasVisible && tabVisible && activeDoc && !dirtyRef.current) {
        void (async () => {
          const nextState = await refreshField({ force: true, docIdOverride: activeDoc.id })
          if (!nextState || dirtyRef.current) return
          const docNode = nextState.nodes.find((n) => n.id === activeDoc.id)
          if (!docNode) return
          const nextProjs = orderedDocProjections(nextState, activeDoc.id)
          const nextText = composeEssayMarkdown(docNode, nextProjs)
          const handle = mountedEditorRef.current
          if (handle && typeof handle.getText === 'function' && handle.getText() !== nextText) {
            handle.applyExternalText?.(nextText, nextProjs)
            setLiveText(nextText)
          }
        })()
      }
    }, [tabVisible, isSessionScoped, normalizedSessionId, activeDoc, refreshField])

    // Flush any in-flight typing immediately before the user focuses or submits the DSH prompt box
    // so `<stet_composition>` injection and `stet_composition` tool calls never see stale prose,
    // AND attach lightweight Prompt-Grade `@stet/trace` (`dsh-slot`) to `[data-composer-input]` (`WP-B`).
    useEffect(() => {
      if (typeof document === 'undefined') return undefined
      if (isSessionScoped && !tabVisible) return undefined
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
          } else if (isSessionScoped && !activeDoc && lazyTextRef.current.trim()) {
            void materializeLazyRef.current?.()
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
          } else if (isSessionScoped && !activeDoc && lazyTextRef.current.trim()) {
            void materializeLazyRef.current?.()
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
    }, [isSessionScoped, tabVisible, activeDoc])

    // Poll lightweight `composition_sync` revision state so edits made by the DSH agent via
    // `stet_composition` (`replace`, `write`, `replace_block`, `create`, `open_file`, `mount`, `clear`)
    // appear live in the currently visible Draft tab.
    useEffect(() => {
      if (syncPollMs <= 0) return undefined
      if (isSessionScoped && !tabVisible) return undefined
      let cancelled = false
      const visibilityKey = effectiveTabKey || normalizedSessionId
      if (isSessionScoped) addVisibleDraftTab(normalizedSessionId, visibilityKey)

      const checkSync = async () => {
        if (cancelled || syncInFlightRef.current) return
        syncInFlightRef.current = true
        try {
          const res = await callV8(
            'composition_sync',
            isSessionScoped ? { session_id: normalizedSessionId } : {},
          )
          if (cancelled || !res || typeof res.agent_revision !== 'number') return
          if (!isSessionScoped && (typeof res.pinned_chat_doc_id === 'string' || res.pinned_chat_doc_id === null)) {
            const snapNow = paletteStore.getSnapshot()
            setChatPinned(Boolean(res.pinned_chat_doc_id && res.pinned_chat_doc_id === snapNow.activeDocId))
          }
          const resolvedSyncDocId = isSessionScoped
            ? (typeof res.bound_doc_id === 'string' && res.bound_doc_id ? res.bound_doc_id : null)
            : (typeof res.active_doc_id === 'string' && res.active_doc_id ? res.active_doc_id : null)

          const prevSeenRev = isSessionScoped
            ? (lastSeenAgentRevBySession.has(normalizedSessionId) ? lastSeenAgentRevBySession.get(normalizedSessionId) : null)
            : lastAgentRevRef.current
          if (prevSeenRev === null) {
            lastAgentRevRef.current = res.agent_revision
            if (isSessionScoped) lastSeenAgentRevBySession.set(normalizedSessionId, res.agent_revision)
            // For multi-tab Drafts (`isTabScoped`), NEVER pull a prior tab's doc into a brand-new blank tab on first poll!
            if (isSessionScoped && !isTabScoped && resolvedSyncDocId && !paletteStore.getSessionDocId(normalizedSessionId)) {
              const nextState = await refreshField({ force: true, docIdOverride: resolvedSyncDocId })
              if (!cancelled && nextState) {
                paletteStore.bindSession(normalizedSessionId, resolvedSyncDocId)
              }
            }
            return
          }
          if (res.agent_revision <= prevSeenRev) return
          lastAgentRevRef.current = res.agent_revision
          if (isSessionScoped) lastSeenAgentRevBySession.set(normalizedSessionId, res.agent_revision)

          const nextState = await refreshField({ force: true, ...(resolvedSyncDocId ? { docIdOverride: resolvedSyncDocId } : {}) })
          if (cancelled || !nextState) return

          const currentSnap = paletteStore.getSnapshot()
          const currentScopedDocId = isTabScoped
            ? (currentSnap.tabBindings?.[effectiveTabKey] || null)
            : (isSessionScoped
              ? (currentSnap.sessionBindings?.[normalizedSessionId] || null)
              : currentSnap.activeDocId)
          if (isSessionScoped && !resolvedSyncDocId) {
            // Thread agent explicitly cleared/detached this thread's Draft back to a blank scratchpad.
            if (currentScopedDocId) {
              clearAutosaveTimer()
              dirtyRef.current = false
              setDirty(false)
              setLazyText('')
              lazyTextRef.current = ''
              pendingLazyTextRef.current = null
              pendingLazySelectionRef.current = null
              setBurstMapOpen(false)
              setHasEditorSelection(false)
              if (isTabScoped) {
                paletteStore.bindTab(effectiveTabKey, null, { sessionId: normalizedSessionId })
              } else {
                paletteStore.bindSession(normalizedSessionId, null)
              }
            }
            return
          }
          const targetDocId = resolvedSyncDocId || currentScopedDocId
          if (!targetDocId) return

          if (currentScopedDocId !== targetDocId) {
            if (isTabScoped) {
              paletteStore.bindTab(effectiveTabKey, targetDocId, { sessionId: normalizedSessionId })
            } else if (isSessionScoped) {
              paletteStore.bindSession(normalizedSessionId, targetDocId)
            } else {
              paletteStore.openEssay(targetDocId)
            }
            return
          }

          if (!dirtyRef.current) {
            const docNode = nextState.nodes.find((node) => node.id === targetDocId)
            if (!docNode) return
            const refreshedLocal = parseLocalMeta(docNode)
            if (typeof refreshedLocal.mirror_path === 'string' && refreshedLocal.mirror_path && typeof refreshedLocal.mirror_sha256 === 'string' && refreshedLocal.mirror_sha256) {
              mirrorSyncCache.set(targetDocId, {
                path: refreshedLocal.mirror_path,
                sha256: refreshedLocal.mirror_sha256,
                mtimeMs: Date.now(),
              })
            }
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
        if (isSessionScoped) removeVisibleDraftTab(normalizedSessionId, visibilityKey)
        clearInterval(timer)
        if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
          window.removeEventListener('focus', onWinFocus)
        }
      }
    }, [refreshField, isTabScoped, effectiveTabKey, isSessionScoped, normalizedSessionId, tabVisible])

    // Two-way disk auto-sync: poll `stat` (falling back to `read` on older mocks) and pull
    // external edits into CodeMirror + Stet vault whenever the file changes on disk.
    const syncLinkedFileFromDisk = useCallback(async ({ manual = false } = {}) => {
      if (!activeDoc || !activeMirrorPath) return false
      if (fileSyncInFlightRef.current || saveInFlightRef.current) return false
      if (!manual && fileConflictRef.current) return false

      const docId = activeDoc.id
      const mirrorPath = activeMirrorPath
      fileSyncInFlightRef.current = true
      try {
        let probe = await callEssayFile('stat', { path: mirrorPath })
        if (!probe.ok && (probe.error?.code === 'unknown_method' || probe.error?.code === 'invalid_response')) {
          probe = await callEssayFile('read', { path: mirrorPath })
        }
        if (!probe.ok) {
          if (probe.error?.code === 'file_not_found') {
            setFileSyncStatus('missing')
            if (manual) setError(`Linked file not found on disk: ${displayShortPath(mirrorPath)}`)
          } else if (manual) {
            setFileSyncStatus('error')
            setError(probe.error?.message || `Could not check ${displayShortPath(mirrorPath)}.`)
          }
          return false
        }

        const cached = mirrorSyncCache.get(docId)
        const knownSha = (cached && cached.path === mirrorPath ? cached.sha256 : null)
          || (typeof activeLocalMeta.mirror_sha256 === 'string' ? activeLocalMeta.mirror_sha256 : null)
        const diskSha = probe.value?.sha256

        if (diskSha && knownSha && diskSha.toLowerCase() === knownSha.toLowerCase() && !manual) {
          mirrorSyncCache.set(docId, { path: mirrorPath, sha256: diskSha, mtimeMs: probe.value.mtimeMs })
          setFileSyncStatus((prev) => (prev === 'idle' || prev === 'pulling' || prev === 'missing' ? 'synced' : prev))
          return false
        }

        const readRes = typeof probe.value?.text === 'string'
          ? probe
          : await callEssayFile('read', { path: mirrorPath })
        if (!readRes.ok || typeof readRes.value?.text !== 'string') {
          if (readRes.error?.code === 'file_not_found') setFileSyncStatus('missing')
          else if (manual) setError(readRes.error?.message || `Could not read ${displayShortPath(mirrorPath)}.`)
          return false
        }

        const diskText = readRes.value.text
        const latestSha = readRes.value.sha256
        const handle = mountedEditorRef.current
        const currentText = handle && typeof handle.getText === 'function'
          ? handle.getText()
          : composeEssayMarkdown(activeDoc, activeProjections)

        if (diskText === currentText) {
          mirrorSyncCache.set(docId, { path: mirrorPath, sha256: latestSha, mtimeMs: readRes.value.mtimeMs })
          updateFileConflict(null)
          setFileSyncStatus('synced')
          if (latestSha && latestSha !== activeLocalMeta.mirror_sha256) {
            void callV8('update_local_meta', {
              node_id: docId,
              patch: { mirror_path: mirrorPath, mirror_sha256: latestSha },
            }).catch(() => {})
          }
          if (manual) setNotice(`${displayShortPath(mirrorPath)} is already in sync.`)
          return false
        }

        if (dirtyRef.current) {
          updateFileConflict({ path: mirrorPath, diskText, diskSha256: latestSha })
          setFileSyncStatus('conflict')
          return false
        }

        setFileSyncStatus('pulling')
        mirrorSyncCache.set(docId, { path: mirrorPath, sha256: latestSha, mtimeMs: readRes.value.mtimeMs })
        updateFileConflict(null)
        suppressDiskWriteRef.current = true
        try {
          if (handle && typeof handle.applyExternalFileDiff === 'function') {
            handle.applyExternalFileDiff(diskText)
          } else {
            setLiveText(diskText)
          }
          if (mountedEditorRef.current) {
            await saveNowRef.current?.({
              skipDiskWrite: true,
              overrideMirrorPath: mirrorPath,
              overrideMirrorSha256: latestSha,
            })
          } else {
            const blocks = splitMarkdownDraftBlocks(diskText, activeProjections)
            const title = deriveEssayTitle(diskText, fileBaseTitle(mirrorPath))
            await callV8('save_essay_draft', {
              doc_id: docId,
              blocks,
              local_meta: {
                essay: true,
                pinned: true,
                title,
                mirror_path: mirrorPath,
                mirror_sha256: latestSha,
              },
            })
            await refreshField({ force: true })
          }
        } finally {
          suppressDiskWriteRef.current = false
        }
        setFileSyncStatus('synced')
        if (manual) setNotice(`Synced external changes from ${displayShortPath(mirrorPath)}.`)
        return true
      } finally {
        fileSyncInFlightRef.current = false
      }
    }, [activeDoc, activeMirrorPath, activeLocalMeta.mirror_sha256, activeProjections, refreshField])

    const syncLinkedFileRef = useRef(null)
    syncLinkedFileRef.current = syncLinkedFileFromDisk

    useEffect(() => {
      if (!activeDoc?.id || !activeMirrorPath) {
        setFileSyncStatus('idle')
        updateFileConflict(null)
        return undefined
      }
      updateFileConflict(null)
      const cached = mirrorSyncCache.get(activeDoc.id)
      setFileSyncStatus(cached && cached.path === activeMirrorPath ? 'synced' : 'idle')
      void syncLinkedFileRef.current?.({ manual: false })
      if (fileSyncPollMs <= 0) return undefined

      const timer = setInterval(() => { void syncLinkedFileRef.current?.({ manual: false }) }, fileSyncPollMs)
      const onFocus = () => { void syncLinkedFileRef.current?.({ manual: false }) }
      const onVisibility = () => {
        if (typeof document !== 'undefined' && document.visibilityState === 'visible') {
          void syncLinkedFileRef.current?.({ manual: false })
        }
      }
      if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
        window.addEventListener('focus', onFocus)
      }
      if (typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
        document.addEventListener('visibilitychange', onVisibility)
      }
      return () => {
        clearInterval(timer)
        if (typeof window !== 'undefined' && typeof window.removeEventListener === 'function') {
          window.removeEventListener('focus', onFocus)
        }
        if (typeof document !== 'undefined' && typeof document.removeEventListener === 'function') {
          document.removeEventListener('visibilitychange', onVisibility)
        }
      }
    }, [activeDoc?.id, activeMirrorPath, fileSyncPollMs])

    // Refresh field_state shortly after pulse batches land so compiled burst nodes & #meme chips update live.
    useEffect(() => {
      if (!pulseStats.sent) return undefined
      const t = setTimeout(() => { void refreshField() }, 220)
      return () => clearTimeout(t)
    }, [pulseStats.sent, refreshField])

    // Mount or synchronously reparent ONE live CM6 + Automerge + @stet/trace instance for `activeDoc.id`.
    // When switching threads remounts `<EssayWorkbench />` for the same `activeDoc.id`, we reattach
    // the parked DOM node before browser paint — zero blank flash and zero network lag.
    useIsoLayoutEffect(() => {
      if (!activeDoc || !cmHostRef.current) return undefined
      let cancelled = false
      clearAutosaveTimer()
      dirtyRef.current = false
      setDirty(false)
      setEditionBadge(null)

      const makeEditorCallbacks = () => ({
        onPulseStats: (stats) => { if (!cancelled) setPulseStats(stats) },
        onBurstActivityChange: (active) => { if (!cancelled) markTypingBurstActivity(active) },
        onSelectionChange: (hasSel) => { if (!cancelled) setHasEditorSelection(Boolean(hasSel)) },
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

      const cleanupEditor = () => {
        cancelled = true
        clearAutosaveTimer()
        setHasEditorSelection(false)
        const handle = mountedEditorRef.current
        if (!handle) return
        const currentSnap = paletteStore.getSnapshot()
        const stillSameDoc = !isSidebarTab && currentSnap.activeDocId === activeDoc.id
        const isShredding = shreddingDocIdRef.current === activeDoc.id || shreddingDocIds.has(activeDoc.id)
        const wasDirty = dirtyRef.current
        if (
          stillSameDoc
          && !isShredding
          && typeof handle.detach === 'function'
          && typeof handle.attachTo === 'function'
        ) {
          if (wasDirty) {
            void saveNowRef.current?.()
          }
          mountedEditorRef.current = null
          parkEditor({
            docId: activeDoc.id,
            instance: handle,
            text: typeof handle.getText === 'function' ? handle.getText() : '',
            pulseStats: pulseStatsRef.current,
            dirty: wasDirty,
          })
          return
        }
        mountedEditorRef.current = null
        handle.dispose()
      }

      const reused = !isSidebarTab ? claimParkedEditor(activeDoc.id) : null
      if (reused && reused.instance.attachTo(cmHostRef.current)) {
        const liveCallbacks = makeEditorCallbacks()
        reused.instance.setCallbacks?.(liveCallbacks)
        mountedEditorRef.current = reused.instance
        const currentText = typeof reused.instance.getText === 'function'
          ? reused.instance.getText()
          : reused.text
        setLiveText(currentText)
        if (reused.dirty) {
          dirtyRef.current = true
          setDirty(true)
          autosaveTimerRef.current = setTimeout(() => {
            autosaveTimerRef.current = null
            void saveNowRef.current?.()
          }, autosaveMs)
        }
        if (reused.pulseStats) setPulseStats(reused.pulseStats)
        return cleanupEditor
      }

      setPulseStats({ batches: 0, events: 0, sent: 0, pending: 0, error: null })

      const rawInitialText = composeEssayMarkdown(activeDoc, activeProjections)
      const handoffText = pendingLazyTextRef.current
      pendingLazyTextRef.current = null
      const hasHandoffDelta = typeof handoffText === 'string' && handoffText.length > 0 && handoffText !== rawInitialText
      const initialText = hasHandoffDelta ? handoffText : rawInitialText
      const anchorIds = activeProjections.map((proj) => proj.block_id)
      setLiveText(initialText)
      if (hasHandoffDelta) {
        dirtyRef.current = true
        setDirty(true)
        autosaveTimerRef.current = setTimeout(() => {
          autosaveTimerRef.current = null
          void saveNowRef.current?.()
        }, autosaveMs)
      }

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

        const liveCallbacks = makeEditorCallbacks()
        const instance = await mountEditor({
          parent: cmHostRef.current,
          docId: activeDoc.id,
          initialText,
          anchorIds,
          initialBlocks: activeProjections,
          initialAutomergeBase64,
          callFieldHost: callV8,
          ...liveCallbacks,
        })
        if (cancelled) {
          instance.dispose()
          return
        }
        mountedEditorRef.current = instance
        if (pendingLazySelectionRef.current !== null && instance.editor?.view) {
          const offset = Math.min(
            pendingLazySelectionRef.current,
            instance.editor.view.state.doc.length,
          )
          pendingLazySelectionRef.current = null
          try {
            instance.editor.view.dispatch({ selection: { anchor: offset } })
            instance.focus?.()
          } catch { /* ignore focus errors in headless DOM */ }
        }
      })().catch((err) => {
        if (!cancelled) setError(`Live editor failed to start: ${err?.message || String(err)}`)
      })

      return cleanupEditor
      // Intentionally keyed ONLY on `activeDoc?.id` so autosave refreshes never re-create the live CM6 editor.
    }, [activeDoc?.id])

    const loadBrowseDirectory = useCallback(async (dir) => {
      setBrowseLoading(true)
      setBrowseError(null)
      try {
        const res = await callEssayFile('list', dir ? { dir } : {})
        if (!res.ok || !res.value) {
          setBrowseError(res.error?.message || 'Could not browse directory.')
          return
        }
        setBrowseDir(res.value.dir || '')
        setBrowseParentDir(res.value.parentDir || null)
        setBrowseEntries(Array.isArray(res.value.entries) ? res.value.entries : [])
        writeJsonStorage(
          options.storage || (typeof window !== 'undefined' ? window.localStorage : null),
          PALETTE_BROWSE_DIR_KEY,
          res.value.dir || '',
        )
      } finally {
        setBrowseLoading(false)
      }
    }, [])

    const toggleFilePicker = () => {
      setAllDrawerOpen(false)
      setMoreMenuOpen(false)
      setFilePickerOpen((wasOpen) => {
        const nextOpen = !wasOpen
        if (nextOpen) {
          setFilePathInput(activeMirrorPath || '')
          setBrowseError(null)
          void loadBrowseDirectory(browseDir || undefined)
        }
        return nextOpen
      })
    }

    const openFileIntoSketchpad = async (rawPath) => {
      const targetPath = String(rawPath ?? '').trim()
      if (!targetPath || busyAction) return
      setBusyAction('open-file')
      setError(null)
      setBrowseError(null)
      setNotice(null)
      try {
        if (dirtyRef.current) await saveNowRef.current?.()
        const readRes = await callEssayFile('read', { path: targetPath })
        if (!readRes.ok || !readRes.value) {
          setBrowseError(readRes.error?.message || 'Could not read file.')
          return
        }
        const { path: normPath, text: diskText, sha256: diskSha, mtimeMs } = readRes.value
        const existingDoc = (paletteStore.getSnapshot().essays || []).find(
          (doc) => parseLocalMeta(doc).mirror_path === normPath,
        )
        const title = deriveEssayTitle(diskText, fileBaseTitle(normPath))

        if (existingDoc) {
          const prevLocal = parseLocalMeta(existingDoc)
          const existingProjs = state ? orderedDocProjections(state, existingDoc.id) : []
          const blocks = splitMarkdownDraftBlocks(diskText, existingProjs)
          const nextMeta = {
            ...prevLocal,
            essay: true,
            pinned: true,
            title,
            mirror_path: normPath,
            mirror_sha256: diskSha,
          }
          mirrorSyncCache.set(existingDoc.id, { path: normPath, sha256: diskSha, mtimeMs })
          await callV8('save_essay_draft', {
            doc_id: existingDoc.id,
            blocks,
            local_meta: nextMeta,
          })
          await refreshField({ force: true, docIdOverride: existingDoc.id })
          if (activeDoc && activeDoc.id === existingDoc.id && mountedEditorRef.current) {
            suppressDiskWriteRef.current = true
            try {
              mountedEditorRef.current.applyExternalFileDiff?.(diskText)
            } finally {
              suppressDiskWriteRef.current = false
            }
            clearAutosaveTimer()
            dirtyRef.current = false
            setDirty(false)
            setLiveText(diskText)
            if (isSessionScoped) selectDocForScope(existingDoc.id)
          } else {
            selectDocForScope(existingDoc.id)
          }
        } else {
          const nowMs = Date.now()
          const initialMeta = {
            essay: true,
            pinned: true,
            title,
            mirror_path: normPath,
            mirror_sha256: diskSha,
            ...(isSessionScoped ? { bound_sessions: { [normalizedSessionId]: nowMs } } : {}),
          }
          const created = await callV8('create_document', {
            text: diskText || `# ${title}`,
            kind: 'motif',
            visibility: 'public',
            local_meta: initialMeta,
          })
          if (!created || typeof created.id !== 'string') {
            throw new Error('stet-vaultd did not return a created note.')
          }
          const blocks = splitMarkdownDraftBlocks(diskText, [])
          await callV8('save_essay_draft', {
            doc_id: created.id,
            blocks,
            local_meta: initialMeta,
          })
          mirrorSyncCache.set(created.id, { path: normPath, sha256: diskSha, mtimeMs })
          await refreshField({ force: true, docIdOverride: created.id })
          selectDocForScope(created.id)
        }
        updateFileConflict(null)
        setFileSyncStatus('synced')
        setFilePickerOpen(false)
        setNotice(`Opened & auto-syncing ${displayShortPath(normPath)}.`)
      } catch (err) {
        setBrowseError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const linkActiveToNewFile = async (rawPath) => {
      const targetPath = String(rawPath ?? '').trim()
      if (!activeDoc || !targetPath || busyAction) return
      setBusyAction('link-file')
      setError(null)
      setBrowseError(null)
      setNotice(null)
      try {
        const currentText = mountedEditorRef.current?.getText?.()
          ?? composeEssayMarkdown(activeDoc, activeProjections)
        const createRes = await callEssayFile('create', { path: targetPath, text: currentText })
        if (!createRes.ok || !createRes.value) {
          setBrowseError(createRes.error?.message || 'Could not create and link file.')
          return
        }
        const { path: normPath, sha256: diskSha, mtimeMs } = createRes.value
        mirrorSyncCache.set(activeDoc.id, { path: normPath, sha256: diskSha, mtimeMs })
        await callV8('update_local_meta', {
          node_id: activeDoc.id,
          patch: { mirror_path: normPath, mirror_sha256: diskSha },
        })
        if (dirtyRef.current && mountedEditorRef.current) {
          await saveNowRef.current?.({
            skipDiskWrite: true,
            overrideMirrorPath: normPath,
            overrideMirrorSha256: diskSha,
          })
        } else {
          await refreshField({ force: true })
        }
        updateFileConflict(null)
        setFileSyncStatus('synced')
        setFilePickerOpen(false)
        setNotice(`Saved & auto-syncing to ${displayShortPath(normPath)}.`)
      } catch (err) {
        setBrowseError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const unlinkActiveFile = async () => {
      if (!activeDoc || !activeMirrorPath || busyAction) return
      setBusyAction('unlink-file')
      setError(null)
      try {
        const prevPath = activeMirrorPath
        mirrorSyncCache.delete(activeDoc.id)
        await callV8('update_local_meta', {
          node_id: activeDoc.id,
          patch: { mirror_path: null, mirror_sha256: null },
        })
        updateFileConflict(null)
        setFileSyncStatus('idle')
        await refreshField({ force: true })
        setNotice(`Unlinked ${displayShortPath(prevPath)} — note stays in your Stet vault.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const resolveConflictReload = async () => {
      if (!activeDoc || !fileConflict || busyAction) return
      setBusyAction('conflict-reload')
      setError(null)
      try {
        const { path: mirrorPath, diskText, diskSha256 } = fileConflict
        mirrorSyncCache.set(activeDoc.id, { path: mirrorPath, sha256: diskSha256, mtimeMs: Date.now() })
        updateFileConflict(null)
        suppressDiskWriteRef.current = true
        try {
          mountedEditorRef.current?.applyExternalFileDiff?.(diskText)
          setLiveText(diskText)
          await saveNowRef.current?.({
            skipDiskWrite: true,
            overrideMirrorPath: mirrorPath,
            overrideMirrorSha256: diskSha256,
          })
        } finally {
          suppressDiskWriteRef.current = false
        }
        setFileSyncStatus('synced')
        setNotice(`Reloaded ${displayShortPath(mirrorPath)} from disk.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const resolveConflictOverwrite = async () => {
      if (!activeDoc || !fileConflict || busyAction) return
      setBusyAction('conflict-overwrite')
      setError(null)
      try {
        const { path: mirrorPath, diskSha256 } = fileConflict
        const currentText = mountedEditorRef.current?.getText?.() ?? liveText
        const written = await callEssayFile('write', {
          path: mirrorPath,
          text: currentText,
          expectedHash: diskSha256,
        })
        if (!written.ok || !written.value) {
          if (written.error?.code === 'file_changed') {
            const latest = await callEssayFile('read', { path: mirrorPath })
            if (latest.ok && latest.value) {
              updateFileConflict({ path: mirrorPath, diskText: latest.value.text, diskSha256: latest.value.sha256 })
            }
          }
          setError(written.error?.message || 'Could not overwrite file on disk.')
          return
        }
        mirrorSyncCache.set(activeDoc.id, {
          path: mirrorPath,
          sha256: written.value.sha256,
          mtimeMs: written.value.mtimeMs,
        })
        updateFileConflict(null)
        await saveNowRef.current?.({
          skipDiskWrite: true,
          overrideMirrorPath: mirrorPath,
          overrideMirrorSha256: written.value.sha256,
        })
        setFileSyncStatus('synced')
        setNotice(`Overwrote ${displayShortPath(mirrorPath)} with sketchpad content.`)
      } catch (err) {
        setError(err?.message || String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const createNewEssay = async () => {
      if (busyAction) return
      setBusyAction('new')
      setError(null)
      setNotice(null)
      try {
        if (dirtyRef.current) await saveNowRef.current?.()
        const nowMs = Date.now()
        const initialMeta = {
          essay: true,
          pinned: true,
          title: 'Untitled draft',
          ...(isSessionScoped ? { bound_sessions: { [normalizedSessionId]: nowMs } } : {}),
        }
        const created = await callV8('create_document', {
          text: '# Untitled draft',
          kind: 'motif',
          visibility: 'public',
          local_meta: initialMeta,
        })
        if (!created || typeof created.id !== 'string') {
          throw new Error('stet-vaultd did not return a created draft node.')
        }
        await callV8('save_essay_draft', {
          doc_id: created.id,
          blocks: [
            { block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Untitled draft' },
            { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: '' },
          ],
          local_meta: initialMeta,
        })
        await refreshField({ force: true, docIdOverride: created.id })
        selectDocForScope(created.id)
        setAllDrawerOpen(false)
        setFilePickerOpen(false)
      } catch (err) {
        setError(err && err.message ? err.message : String(err))
      } finally {
        setBusyAction(null)
      }
    }

    const detachToBlankDraft = async () => {
      if (!isSessionScoped || busyAction) return
      clearLazyMaterializeTimer()
      if (dirtyRef.current) await saveNowRef.current?.()
      setLazyText('')
      lazyTextRef.current = ''
      pendingLazyTextRef.current = null
      pendingLazySelectionRef.current = null
      setBurstMapOpen(false)
      setHasEditorSelection(false)
      setAllDrawerOpen(false)
      setMoreMenuOpen(false)
      setFilePickerOpen(false)
      selectDocForScope(null)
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

    const derivedTitle = activeDoc
      ? deriveEssayTitle(
        liveText || activeDoc.content,
        activeMirrorPath ? fileBaseTitle(activeMirrorPath) : (activeLocalMeta.title || 'Untitled draft'),
      )
      : (isSessionScoped && lazyText.trim() ? deriveEssayTitle(lazyText, 'Draft') : null)
    const headerTitle = derivedTitle || (loading ? 'Loading…' : (isSessionScoped ? 'Draft' : 'No note selected'))

    useEffect(() => {
      const metaKey = effectiveTabKey || normalizedSessionId
      if (!metaKey) return
      paletteStore.setLiveDraftMeta(metaKey, {
        title: derivedTitle || '',
        dirty: dirty || Boolean(!activeDoc && lazyText.trim()),
        mirrorPath: activeMirrorPath,
      })
    }, [effectiveTabKey, normalizedSessionId, derivedTitle, dirty, activeDoc, lazyText, activeMirrorPath])

    const activeMeta = activeDoc ? parseNodeMeta(activeDoc) : {}
    const isOffTheRecord = Boolean(activeLocalMeta.off_the_record)
    const editionNum = editionBadge ?? activeMeta.edition ?? null
    const isTraced = pulseStats.events > 0 || pulseStats.sent > 0 || (activeDoc && nodeProvenance(activeDoc) === 'traced')
    const statusState = dirty ? 'unsaved' : saving ? 'saving' : 'saved'
    const statusTooltip = `${editionNum ? `Edition ${editionNum} · ` : ''}${isTraced ? 'traced' : 'signed'} · ${dirty ? 'unsaved changes' : 'autosaved'}`

    return h('section', {
      className: 'stet-wb'
        + (inlineDock ? ' stet-wb--inlineDock' : '')
        + (isSidebarTab ? ' stet-wb--sidebarTab' : (layoutPreset === LAYOUT_PRESET_WRITING ? ' stet-wb--writingFocus' : ' stet-wb--classic')),
      'aria-label': isSidebarTab ? 'Stet Draft' : 'Stet Essay Palette',
      'data-stet-v8-workbench': '',
      'data-stet-workbench-mode': isSidebarTab ? 'sidebar-tab' : 'portal',
      ...(normalizedSessionId ? { 'data-stet-session-id': normalizedSessionId } : {}),
      'data-stet-layout-preset': isSidebarTab ? LAYOUT_PRESET_WRITING : layoutPreset,
      'data-stet-burst-active': isTypingBurst ? 'true' : 'false',
      'data-stet-active-doc': activeDoc ? activeDoc.id : '',
    },
    h('style', null, PALETTE_CSS),

    // Header:
    // - In native `sidebar-tab` mode, the DSH tab chip already owns the title (`Draft` or live
    //   document/file title): blank scratchpads render chromeless (with only a quiet floating `⋯`),
    //   and populated drafts show a single slim utility bar with no redundant title or `📂` chrome.
    // - In legacy portal mode, preserve the full title + switcher + `+` + `📂` header bar.
    isSidebarTab
      ? (activeDoc ? h('div', { className: 'stet-wb-header stet-wb-header--tab' },
        h('div', { className: 'stet-wb-tabMeta' },
          h('span', {
            className: 'stet-wb-statusDot',
            'data-stet-palette-status': '',
            'data-stet-state': statusState,
            'data-stet-provenance': isTraced ? 'traced' : 'signed',
            title: statusTooltip,
            'aria-label': statusTooltip,
          }),
          boundSessionCount > 1 ? h('span', {
            className: 'stet-wb-sharedPill',
            'data-stet-draft-shared-count': String(boundSessionCount),
            title: `Shared across ${boundSessionCount} threads — edits sync live`,
          }, `shared · ${boundSessionCount}`) : null,
          isOffTheRecord ? h('span', {
            className: 'stet-wb-sharedPill',
            style: { background: 'rgba(251, 113, 133, 0.14)', color: 'rgb(251, 113, 133)' },
            title: 'Off-the-Record Scratch Mode — traces & commits paused',
          }, 'Off-the-record') : null,
        ),
        h('button', {
          type: 'button',
          className: 'stet-wb-subtoggle',
          'aria-pressed': burstMapOpen ? 'true' : 'false',
          'data-stet-palette-burst-map-toggle': '',
          title: 'Open 2D Meme Graph panel (kept concepts, ghost cuts & supersedes)',
          onClick: () => {
            setMoreMenuOpen(false)
            if (isSidebarTab && typeof openBurstMapPanelHandler === 'function') {
              openBurstMapPanelHandler({
                sessionId: normalizedSessionId,
                docId: activeDoc?.id || null,
              })
              return
            }
            setBurstMapOpen((open) => !open)
          },
        }, `◈${activeBurstCount > 0 ? ` ${activeBurstCount}` : ' Map'}`),
        isOffTheRecord ? h('button', {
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
              if (isTabScoped) {
                paletteStore.bindTab(effectiveTabKey, null, { sessionId: normalizedSessionId })
              } else {
                paletteStore.bindSession(normalizedSessionId, null)
              }
              paletteStore.evictDoc(shreddedId)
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
        h('button', {
          type: 'button',
          className: 'stet-wb-btn stet-wb-btnPrimary',
          'data-stet-palette-settle': '',
          disabled: Boolean(busyAction) || isOffTheRecord,
          title: isOffTheRecord
            ? 'Turn off 🕶 Scratch Mode first to commit an immutable Edition to your Field'
            : 'Commit a signed, immutable Edition snapshot to your Stet Field without closing the editor',
          onClick: () => { void settleEditionNow() },
        }, busyAction === 'settle' ? 'Committing…' : 'Commit'),
        h('button', {
          type: 'button',
          className: 'stet-wb-iconBtn',
          'aria-label': 'More draft options',
          'aria-expanded': moreMenuOpen ? 'true' : 'false',
          'aria-haspopup': 'menu',
          'data-stet-palette-more-toggle': '',
          title: 'Clear draft, load/save file, mount vault note, or Off-the-Record Scratch',
          onClick: () => {
            setAllDrawerOpen(false)
            setFilePickerOpen(false)
            setMoreMenuOpen((open) => !open)
          },
        }, '⋯'),
      ) : null)
      : h('div', { className: 'stet-wb-header' },
        h('div', { className: 'stet-wb-titleGroup' },
          h('h3', { className: 'stet-wb-title', title: headerTitle }, headerTitle),
          h('button', {
            type: 'button',
            className: 'stet-wb-switchBtn',
            'aria-label': 'Change essay',
            'aria-expanded': allDrawerOpen ? 'true' : 'false',
            'aria-haspopup': 'menu',
            'data-stet-palette-all-toggle': '',
            title: snap.essayCount > 0 ? `Switch essay (${snap.essayCount})` : 'Switch essay',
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
          'aria-label': 'New note',
          title: 'New note',
          'data-stet-palette-new': '',
          disabled: Boolean(busyAction),
          onClick: () => { void createNewEssay() },
        }, '+'),
        h('button', {
          type: 'button',
          className: 'stet-wb-iconBtn',
          'aria-label': 'Open or link file',
          'aria-expanded': filePickerOpen ? 'true' : 'false',
          'aria-haspopup': 'dialog',
          title: activeMirrorPath
            ? `Linked to ${displayShortPath(activeMirrorPath)} — open or link another .md / .txt file`
            : 'Open or link a .md or .txt file from disk (auto-synced)',
          'data-stet-palette-file-toggle': '',
          disabled: Boolean(busyAction),
          onClick: toggleFilePicker,
        }, '📂'),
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
          title: 'Layout, Burst Map & Off-the-Record Scratch',
          onClick: () => {
            setAllDrawerOpen(false)
            setMoreMenuOpen((open) => !open)
          },
        }, '⋯'),
      ),

    // Linked File Auto-Sync Bar (visible whenever active note is bound to a .md / .txt file)
    activeDoc && activeMirrorPath ? h('div', {
      className: 'stet-wb-fileBar',
      'data-stet-file-sync-bar': '',
      'data-stet-sync-state': fileSyncStatus,
    },
    h('span', {
      className: 'stet-wb-filePath',
      title: activeMirrorPath,
      'data-stet-file-sync-path': activeMirrorPath,
    }, `📄 ${displayShortPath(activeMirrorPath)}`),
    h('span', {
      className: 'stet-wb-syncPill',
      'data-stet-sync-state': fileSyncStatus,
      title: 'Two-way auto-sync with file on disk (all content ingested into Stet)',
    }, fileSyncStatus === 'saving'
      ? 'Saving…'
      : fileSyncStatus === 'pulling'
        ? 'Syncing…'
        : fileSyncStatus === 'conflict'
          ? 'Conflict'
          : fileSyncStatus === 'missing'
            ? 'Missing'
            : fileSyncStatus === 'error'
              ? 'Sync error'
              : 'Auto-synced'),
    h('button', {
      type: 'button',
      className: 'stet-wb-btn stet-wb-btnQuiet',
      'data-stet-palette-md-sync': '',
      title: `Sync now with ${activeMirrorPath}`,
      disabled: Boolean(busyAction),
      onClick: () => { void syncLinkedFileFromDisk({ manual: true }) },
    }, '↻'),
    h('button', {
      type: 'button',
      className: 'stet-wb-btn stet-wb-btnQuiet',
      'data-stet-file-unlink': '',
      title: 'Stop syncing with this file on disk (note remains in your Stet vault)',
      disabled: Boolean(busyAction),
      onClick: () => { void unlinkActiveFile() },
    }, 'Unlink')) : null,

    // Non-destructive Disk Sync Conflict Bar
    fileConflict ? h('div', {
      className: 'stet-wb-conflict',
      role: 'alert',
      'data-stet-file-conflict': '',
    },
    h('span', null, `${displayShortPath(fileConflict.path)} changed on disk while you had unsaved edits.`),
    h('div', { style: { display: 'flex', gap: '5px', flex: 'none' } },
      h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnPrimary',
        'data-stet-conflict-reload': '',
        disabled: Boolean(busyAction),
        onClick: () => { void resolveConflictReload() },
      }, 'Reload from disk'),
      h('button', {
        type: 'button',
        className: 'stet-wb-btn',
        'data-stet-conflict-overwrite': '',
        disabled: Boolean(busyAction),
        onClick: () => { void resolveConflictOverwrite() },
      }, 'Overwrite disk'))) : null,

    // Open / Link `.md` or `.txt` File Picker Drawer
    filePickerOpen ? h('div', {
      className: 'stet-wb-filePicker',
      role: 'dialog',
      'aria-label': 'Open or link Markdown or text file',
      'data-stet-file-picker': '',
      onKeyDown: (ev) => {
        if (ev.key === 'Escape') setFilePickerOpen(false)
      },
    },
    h('form', {
      className: 'stet-wb-filePickerRow',
      onSubmit: (ev) => {
        ev.preventDefault()
        void openFileIntoSketchpad(filePathInput)
      },
    },
    h('input', {
      type: 'text',
      className: 'stet-wb-citeInput',
      'aria-label': 'Markdown or text file path',
      'data-stet-file-path-input': '',
      placeholder: '~/path/to/notes.md or .txt',
      value: filePathInput,
      onChange: (ev) => setFilePathInput(ev.target.value),
    }),
    h('button', {
      type: 'submit',
      className: 'stet-wb-btn stet-wb-btnPrimary',
      'data-stet-file-open-btn': '',
      disabled: Boolean(busyAction) || !filePathInput.trim(),
    }, busyAction === 'open-file' ? 'Opening…' : 'Open'),
    activeDoc ? h('button', {
      type: 'button',
      className: 'stet-wb-btn',
      'data-stet-file-link-btn': '',
      title: 'Create this new .md / .txt file on disk from the current note and auto-sync it',
      disabled: Boolean(busyAction) || !filePathInput.trim(),
      onClick: () => { void linkActiveToNewFile(filePathInput) },
    }, busyAction === 'link-file' ? 'Linking…' : 'Save & Link') : null,
    h('button', {
      type: 'button',
      className: 'stet-wb-btn stet-wb-btnQuiet',
      'aria-label': 'Close file picker',
      onClick: () => setFilePickerOpen(false),
    }, '×')),
    browseError ? h('div', { style: { fontSize: '11px', color: 'rgb(253, 164, 175)' }, role: 'alert' }, browseError) : null,
    h('div', { className: 'stet-wb-fileBrowserHead' },
      h('span', { className: 'stet-wb-fileBrowserDir', title: browseDir }, displayShortPath(browseDir) || 'Workspace'),
      browseParentDir ? h('button', {
        type: 'button',
        className: 'stet-wb-btn stet-wb-btnQuiet',
        'data-stet-file-browser-up': '',
        disabled: browseLoading,
        onClick: () => { void loadBrowseDirectory(browseParentDir) },
      }, '↑ Up') : null),
    h('div', { className: 'stet-wb-fileBrowserList', 'data-stet-file-browser': '' },
      browseLoading
        ? h('div', { style: { padding: '6px 8px', fontSize: '11px', opacity: 0.7 } }, 'Listing .md and .txt files…')
        : browseEntries.length === 0
          ? h('div', { style: { padding: '6px 8px', fontSize: '11px', opacity: 0.65 } }, 'No folders or .md / .txt files here.')
          : browseEntries.map((entry) => h('button', {
            key: entry.path,
            type: 'button',
            className: 'stet-wb-fileBrowserItem',
            'data-stet-file-entry-kind': entry.kind,
            'data-stet-file-entry-path': entry.path,
            onClick: () => {
              if (entry.kind === 'dir') {
                void loadBrowseDirectory(entry.path)
              } else {
                setFilePathInput(entry.path)
                void openFileIntoSketchpad(entry.path)
              }
            },
          },
          h('span', { style: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' } },
            `${entry.kind === 'dir' ? '📁 ' : '📄 '}${entry.name}`),
          entry.kind === 'file'
            ? h('span', { style: { opacity: 0.55, fontSize: '10.5px', flex: 'none' } },
              entry.size >= 1024 ? `${Math.round(entry.size / 1024)} KB` : `${entry.size} B`)
            : h('span', { style: { opacity: 0.5, fontSize: '10.5px', flex: 'none' } }, '→'))))) : null,

    // Overflow Tools Menu (`⋯`)
    moreMenuOpen ? h('div', {
      className: 'stet-wb-moreMenu',
      role: 'menu',
      'aria-label': isSidebarTab ? 'Draft options' : 'Essay tools',
      'data-stet-palette-more-menu': '',
      onKeyDown: (ev) => {
        if (ev.key === 'Escape') setMoreMenuOpen(false)
      },
    },
    isSidebarTab && activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-stet-draft-clear': '',
      disabled: Boolean(busyAction),
      title: 'Reset this thread to a fresh blank scratchpad (current draft stays safely in your Stet vault)',
      onClick: () => { void detachToBlankDraft() },
    },
    h('span', null, '✕ Clear draft'),
    h('span', { style: { opacity: 0.55, fontSize: '11px' } }, 'keeps in vault')) : null,
    isSidebarTab ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-stet-palette-file-toggle': '',
      disabled: Boolean(busyAction),
      title: activeMirrorPath
        ? `Linked to ${displayShortPath(activeMirrorPath)} — open or save another .md / .txt file`
        : 'Load or save a .md / .txt file on disk (auto-synced)',
      onClick: toggleFilePicker,
    },
    h('span', null, activeDoc ? '📂 Load or save file…' : '📂 Load file…'),
    activeMirrorPath
      ? h('span', { style: { opacity: 0.6, fontSize: '11px' } }, displayShortPath(activeMirrorPath).split('/').pop())
      : null) : null,
    isSidebarTab ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-stet-palette-all-toggle': '',
      disabled: Boolean(busyAction),
      title: 'Mount an existing note from your Stet vault into this thread',
      onClick: () => {
        setMoreMenuOpen(false)
        setFilePickerOpen(false)
        setAllDrawerOpen((open) => !open)
      },
    },
    h('span', null, '📚 Mount vault note…'),
    snap.essayCount > 0 ? h('span', { style: { opacity: 0.6, fontSize: '11px' } }, String(snap.essayCount)) : null) : null,
    !isSidebarTab ? h('div', { className: 'stet-wb-moreRow' },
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
      }, '◫ Classic Split'))) : null,
    !isSidebarTab && activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-active': burstMapOpen ? 'true' : 'false',
      'aria-pressed': burstMapOpen ? 'true' : 'false',
      'data-stet-palette-burst-map-toggle': '',
      title: 'Toggle live 2D Meme Graph for this essay',
      onClick: () => {
        setBurstMapOpen((open) => !open)
        setMoreMenuOpen(false)
      },
    },
    h('span', null, `◈ Meme Graph${activeBurstCount > 0 ? ` (${activeBurstCount})` : ''}`),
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

    // Draft Switcher Dropdown (mount existing vault draft, detach to fresh blank draft, or open file)
    allDrawerOpen ? h('div', {
      className: 'stet-wb-drawer',
      role: 'menu',
      'aria-label': isSidebarTab ? 'Drafts' : 'Essays',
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
        : deriveEssayTitle(doc.content, local.mirror_path ? fileBaseTitle(local.mirror_path) : (local.title || 'Untitled draft'))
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
          selectDocForScope(doc.id)
          setAllDrawerOpen(false)
        },
      },
      h('span', { style: { overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' } },
        `${isCurrent ? '✓ ' : ''}${local.mirror_path ? '📄 ' : ''}${label}`),
      h('span', { style: { opacity: 0.6, fontSize: '11px', flex: 'none' } },
        local.mirror_path ? displayShortPath(local.mirror_path).split('/').pop() : nodeProvenance(doc)))
    }),
    isSessionScoped && activeDoc ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem stet-wb-drawerNew',
      'data-stet-palette-detach': '',
      disabled: Boolean(busyAction),
      onClick: () => { void detachToBlankDraft() },
    }, '+ Blank draft for this thread') : null,
    !isSessionScoped ? h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem stet-wb-drawerNew',
      'data-stet-palette-drawer-new': '',
      disabled: Boolean(busyAction),
      onClick: () => { void createNewEssay() },
    }, busyAction === 'new' ? 'Creating…' : '+ New note') : null,
    h('button', {
      type: 'button',
      role: 'menuitem',
      className: 'stet-wb-drawerItem',
      'data-stet-palette-drawer-open-file': '',
      disabled: Boolean(busyAction),
      onClick: toggleFilePicker,
    }, '📂 Open .md / .txt file…')) : null,

    error ? h('div', { className: 'stet-wb-error', role: 'alert' },
      h('span', null, error),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setError(null) }, 'Dismiss')) : null,

    notice ? h('div', { className: 'stet-wb-notice', role: 'status', 'data-stet-palette-notice': '' },
      h('span', null, notice),
      h('button', { type: 'button', className: 'stet-wb-btn stet-wb-btnQuiet', onClick: () => setNotice(null) }, '×')) : null,

    // Active Draft Body, Lazy Thread-Bound Blank Sheet, or Legacy Empty Prompt
    !activeDoc
      ? (isSessionScoped && !loading && !error
        ? h('div', { className: 'stet-wb-blankStage', 'data-stet-draft-lazy-sheet': '' },
          isSidebarTab ? h('button', {
            type: 'button',
            className: 'stet-wb-iconBtn stet-wb-blankMoreBtn',
            'aria-label': 'More draft options',
            'aria-expanded': moreMenuOpen ? 'true' : 'false',
            'aria-haspopup': 'menu',
            'data-stet-palette-more-toggle': '',
            title: 'Load a file or mount a vault note',
            onClick: () => {
              setAllDrawerOpen(false)
              setFilePickerOpen(false)
              setMoreMenuOpen((open) => !open)
            },
          }, '⋯') : null,
          h('textarea', {
            className: 'stet-wb-lazySheet',
            'aria-label': 'Thread draft',
            'data-stet-draft-lazy-input': '',
            placeholder: 'Start writing, or ask the thread to draft, edit, or load a file here…',
            value: lazyText,
            onChange: (ev) => {
              const nextVal = ev.target.value
              setLazyText(nextVal)
              lazyTextRef.current = nextVal
              pendingLazySelectionRef.current = ev.target.selectionStart ?? nextVal.length
              clearLazyMaterializeTimer()
              if (nextVal.trim().length > 0) {
                lazyMaterializeTimerRef.current = setTimeout(() => {
                  lazyMaterializeTimerRef.current = null
                  void materializeLazyRef.current?.()
                }, 750)
              }
            },
            onBlur: () => {
              if (lazyTextRef.current.trim().length > 0) {
                void materializeLazyRef.current?.()
              }
            },
          }))
        : h('div', { className: 'stet-wb-empty' },
          h('div', null, loading
            ? 'Loading draft…'
            : (error ? 'Could not load drafts.' : 'Cross-thread sketchpad — write notes or open a .md / .txt file to auto-sync.')),
          !loading ? h('div', { style: { display: 'flex', gap: '8px', alignItems: 'center', flexWrap: 'wrap', justifyContent: 'center' } },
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
            }, isSessionScoped ? '+ Start draft' : '+ New note'),
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'data-stet-empty-open-file': '',
              onClick: toggleFilePicker,
            }, '📂 Open file…')) : null))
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
        }, '+ Cite')),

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

        // Full-width Prose Canvas (fixed compact margins, no ghost viewer or side column)
        h('div', { className: 'stet-wb-canvasSplit' },
          h('div', { className: 'stet-wb-prosePane' },
            h('div', { className: 'stet-wb-editorArea' },
              h('div', {
                className: 'stet-wb-cmHost',
                ref: cmHostRef,
                'data-stet-v8-editor-host': activeDoc.id,
                onBlur: () => {
                  markTypingBurstActivity(false)
                  if (shreddingDocIdRef.current === activeDoc?.id || (activeDoc?.id && shreddingDocIds.has(activeDoc.id))) return
                  if (dirtyRef.current) void saveNowRef.current?.()
                },
              })))),

        // Explicit AI Margin Cards (only when an agent proposed inline edits/comments; stacked below prose)
        activeCards.length > 0 ? h('div', {
          className: 'stet-wb-cards',
          'aria-label': 'Proposed AI margin cards',
          'data-stet-v8-margin-cards': activeCards.length,
        },
        activeCards.map((card) => {
          const blockProj = activeProjections.find((b) => b.block_id === card.target_block_id)
          return h(MarginCardRow, {
            key: card.card_id,
            card,
            currentBlockText: blockProj ? blockProj.content : '',
            busy: Boolean(busyAction),
            onResolve: resolveCard,
          })
        })) : null,

        // One-Click Docked Sidebar Graph Drawer (fallback when native `sidebarRight` panel isn't active)
        burstMapOpen && state ? h('aside', {
          className: 'stet-wb-graphDrawer',
          'aria-label': 'Burst and Semantic Map sidebar drawer',
          'data-stet-v8-graph-drawer': '',
          style: graphDrawerWidth ? { width: `${graphDrawerWidth}px` } : undefined,
        },
        h('div', {
          className: 'stet-wb-graphDrawerResize',
          role: 'separator',
          'aria-orientation': 'vertical',
          'aria-label': 'Resize graph drawer width',
          'data-stet-graph-drawer-resize': '',
          'data-dragging': draggingDrawerResize ? 'true' : 'false',
          title: 'Drag left/right to resize drawer width',
          onPointerDown: startDrawerWidthResize,
          onMouseDown: startDrawerWidthResize,
        }),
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
          sessionId: normalizedSessionId,
          compact: true,
          storage: options.storage,
          onGraphMutated: () => refreshField({ force: true }),
        })) : null,

        // Explicit Seam Bridge Footer:
        // - In `sidebar-tab` mode, the thread already sees this Draft live via `<stet_composition>`,
        //   so `Attach draft` is omitted and `Quote selection` appears only when text is selected.
        (!isSidebarTab || hasEditorSelection) ? h('footer', { className: 'stet-wb-footer' },
          h('div', { className: 'stet-wb-seamBtns' },
            h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'data-stet-palette-quote': '',
              title: 'Insert selected passage (or current block) with anchor_tx_id into Head Prompter',
              onClick: () => { void sendToHeadPrompter('quote') },
            }, '↑ Quote selection to prompt'),
            !isSidebarTab ? h('button', {
              type: 'button',
              className: 'stet-wb-btn',
              'data-stet-palette-attach': '',
              title: 'Insert read-only essay snapshot with anchor_tx_id into Head Prompter',
              onClick: () => { void sendToHeadPrompter('essay') },
            }, '📎 Attach essay to prompt') : null,
            !isSessionScoped ? h('button', {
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
            }, chatPinned ? '🔗 Chat pinned' : '🔗 Pin chat') : null)) : null,
      ),
    )
  }

  /**
   * Native DSH right-sidebar (`sidebar.right.pane.tab`) Draft tab body.
   */
  function DraftTabBody(props = {}) {
    const { sessionId, useTabInfo } = props
    const info = typeof useTabInfo === 'function' ? useTabInfo() : null
    const tabVisible = info?.tab?.visible !== false
    const tabIdentity = info?.tab?.contentId || info?.tab?.id || null
    const rawParamDocId = info?.tab?.navigation?.params?.docId
    const initialDocId = typeof rawParamDocId === 'string' && rawParamDocId.trim()
      ? rawParamDocId.trim()
      : null
    return h(EssayWorkbench, {
      sessionId: typeof sessionId === 'string' && sessionId ? sessionId : null,
      tabId: tabIdentity,
      initialDocId,
      mode: 'sidebar-tab',
      tabVisible,
    })
  }

  /**
   * Native DSH right-sidebar (`sidebar.right.pane.tab.title`) Draft tab chip title.
   */
  function DraftTabTitle(props = {}) {
    const { sessionId, useTabInfo } = props
    const info = typeof useTabInfo === 'function' ? useTabInfo() : null
    const snap = usePaletteSnapshot()
    const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    const tabIdentity = info?.tab?.contentId || info?.tab?.id || null
    const tabKey = makeDraftTabKey(sid, tabIdentity)
    const liveMeta = tabKey ? paletteStore.getLiveDraftMeta(tabKey) : null
    const docId = tabIdentity && tabKey
      ? (snap.tabBindings?.[tabKey] || null)
      : (sid ? (snap.sessionBindings?.[sid] || null) : null)
    const docNode = docId && snap.fieldState
      ? snap.fieldState.nodes.find((n) => n && n.id === docId) || null
      : null
    const local = docNode ? parseLocalMeta(docNode) : {}
    const mirrorPath = liveMeta?.mirrorPath || (typeof local.mirror_path === 'string' ? local.mirror_path : '')
    const rawLabel = liveMeta?.title
      || (docNode ? deriveEssayTitle(docNode.content, mirrorPath ? fileBaseTitle(mirrorPath) : (local.title || 'Draft')) : '')
      || 'Draft'
    const shortLabel = rawLabel.length > 26 ? `${rawLabel.slice(0, 25)}\u2026` : rawLabel

    return h('span', { className: 'stet-wb-tabTitleWrap', 'data-stet-draft-tab-title': '' },
      h(DraftTabIcon, { size: 14 }),
      h('span', { className: 'stet-wb-tabTitleText', title: rawLabel }, shortLabel),
      liveMeta?.dirty ? h('span', { className: 'stet-wb-tabDirtyDot', 'aria-label': 'Unsaved changes' }) : null)
  }

  /**
   * Native DSH right-sidebar (`sidebar.right.pane.tab`) Meme Graph panel body.
   * Renders a pure `#meme` graph populated from kept text & ghost cuts with `supersedes` chains,
   * separated from the inspector by a draggable horizontal resize bar.
   */
  function BurstMapTabBody(props = {}) {
    const { sessionId, useTabInfo } = props
    const info = typeof useTabInfo === 'function' ? useTabInfo() : null
    const tabVisible = info?.tab?.visible !== false
    const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    const rawParamDocId = info?.tab?.navigation?.params?.docId
    const paramDocId = typeof rawParamDocId === 'string' && rawParamDocId.trim() ? rawParamDocId.trim() : null
    const snap = usePaletteSnapshot()
    const targetDocId = (sid ? (snap.sessionBindings?.[sid] || null) : null)
      || paramDocId
      || (sid ? null : (snap.activeDocId || null))

    useEffect(() => {
      if (!tabVisible) return
      if (!paletteStore.getSnapshot().fieldState) {
        void paletteStore.fetchFieldState((currentActiveId) => callV8('field_state', {
          scope: 'palette',
          ...(targetDocId || currentActiveId ? { active_doc_id: targetDocId || currentActiveId } : {}),
        })).catch(() => {})
      }
    }, [tabVisible, targetDocId])

    const handleGraphMutated = useCallback(() => {
      void paletteStore.fetchFieldState((currentActiveId) => callV8('field_state', {
        scope: 'palette',
        ...(targetDocId || currentActiveId ? { active_doc_id: targetDocId || currentActiveId } : {}),
      }), { force: true }).catch(() => {})
    }, [targetDocId])

    const handleOpenDraft = useCallback((docId) => {
      if (typeof openDraftDocHandler === 'function') {
        openDraftDocHandler(docId)
      }
    }, [])

    return h('section', {
      className: 'stet-wb stet-wb--sidebarTab',
      'aria-label': 'Stet Meme Graph',
      'data-stet-burst-map-panel': '',
      ...(sid ? { 'data-stet-session-id': sid } : {}),
      ...(targetDocId ? { 'data-stet-active-doc': targetDocId } : {}),
    },
    h('style', null, PALETTE_CSS),
    h(BurstSemanticMap, {
      state: snap.fieldState,
      callV8,
      activeDocId: targetDocId,
      sessionId: sid,
      panelMode: true,
      tabVisible,
      storage: options.storage,
      onOpenEssay: openDraftDocHandler ? handleOpenDraft : undefined,
      onGraphMutated: handleGraphMutated,
    }))
  }

  /**
   * Native DSH right-sidebar (`sidebar.right.pane.tab.title`) Meme Graph tab chip title.
   */
  function BurstMapTabTitle() {
    return h('span', { className: 'stet-wb-tabTitleWrap', 'data-stet-burst-map-tab-title': '' },
      h(BurstMapTabIcon, { size: 14 }),
      h('span', { className: 'stet-wb-tabTitleText', title: 'Meme Graph' }, 'Meme Graph'))
  }

  /**
   * Lightweight `conversation.session.header.actions` coordinator for native `sidebarRight`:
   * 1. Auto-opens the `Draft` tab once per thread (respecting manual close/collapse afterwards).
   * 2. Reveals `Draft` automatically if the agent writes via `stet_composition` while closed.
   * 3. Offers a quiet 1-click `Draft` header button to reopen or focus the Draft tab anytime.
   */
  function createDraftSessionCoordinator({ sidebarRight, headMode, storage } = {}) {
    const store = storage || options.storage || (typeof window !== 'undefined' ? window.localStorage : null)
    const readAutoOpened = () => {
      const list = readJsonStorage(store, PALETTE_AUTO_OPENED_KEY, [])
      return new Set(Array.isArray(list) ? list.filter((s) => typeof s === 'string' && s) : [])
    }
    const markAutoOpened = (sid) => {
      const set = readAutoOpened()
      if (set.has(sid)) return
      set.add(sid)
      const trimmed = [...set].slice(-500)
      writeJsonStorage(store, PALETTE_AUTO_OPENED_KEY, trimmed)
    }

    return function DraftSessionCoordinator(props = {}) {
      const sid = typeof props.sessionId === 'string' && props.sessionId.trim() ? props.sessionId.trim() : null
      const [mode, setMode] = useState(headMode ? headMode.mode : HEAD_MODE_V8)
      const agentRevRef = useRef(null)

      useEffect(() => {
        if (!headMode) return undefined
        const unsub = headMode.subscribe(setMode)
        void headMode.decide(typeof fetch === 'function' ? fetch : undefined)
        return unsub
      }, [])

      // Record active session and respectfully auto-open Draft on first visit to a session.
      useEffect(() => {
        if (mode !== HEAD_MODE_V8 || !sid || !sidebarRight) return undefined
        paletteStore.setLastActiveSessionId(sid)
        if (readAutoOpened().has(sid)) return undefined

        let cancelled = false
        let attempts = 0
        let retryTimer = null

        const tryAutoOpen = () => {
          if (cancelled) return
          let existingTabs = []
          try {
            existingTabs = typeof sidebarRight.tabsIn === 'function'
              ? (sidebarRight.tabsIn(sid) || [])
              : []
          } catch {
            existingTabs = []
          }

          if (existingTabs.some((t) => t && t.kind === STET_DRAFT_TAB_KIND)) {
            markAutoOpened(sid)
            return
          }

          try {
            const soleGuide = existingTabs.length === 1 && existingTabs[0]?.kind === 'guide'
              ? existingTabs[0]
              : null
            if (typeof sidebarRight.openTabIn === 'function') {
              sidebarRight.openTabIn(
                sid,
                STET_DRAFT_TAB_KIND,
                soleGuide ? { replaceTab: soleGuide.id } : {},
              )
            } else if (typeof sidebarRight.openTab === 'function') {
              sidebarRight.openTab(
                STET_DRAFT_TAB_KIND,
                soleGuide ? { replaceTab: soleGuide.id } : {},
              )
            }
            const afterTabs = typeof sidebarRight.tabsIn === 'function'
              ? (sidebarRight.tabsIn(sid) || [])
              : []
            if (afterTabs.some((t) => t && t.kind === STET_DRAFT_TAB_KIND)) {
              markAutoOpened(sid)
              return
            }
          } catch {
            // Session's rightbar store may not be adopted yet; retry briefly.
          }
          if (attempts < 10) {
            attempts += 1
            retryTimer = setTimeout(tryAutoOpen, 120)
          }
        }

        tryAutoOpen()
        return () => {
          cancelled = true
          if (retryTimer !== null) clearTimeout(retryTimer)
        }
      }, [mode, sid])

      // If Draft tab is closed/hidden and the agent writes via `stet_composition`, auto-reveal Draft!
      // Skips polling while Draft tab is already visible (EssayWorkbench owns polling then).
      useEffect(() => {
        if (mode !== HEAD_MODE_V8 || !sid || !sidebarRight || syncPollMs <= 0) return undefined
        let cancelled = false
        const poll = async () => {
          if (cancelled || hasVisibleDraftTab(sid)) return
          try {
            const res = await callV8('composition_sync', { session_id: sid })
            if (cancelled || !res || typeof res.agent_revision !== 'number') return
            const prevRev = lastSeenAgentRevBySession.has(sid)
              ? lastSeenAgentRevBySession.get(sid)
              : agentRevRef.current
            if (prevRev === null) {
              agentRevRef.current = res.agent_revision
              lastSeenAgentRevBySession.set(sid, res.agent_revision)
              return
            }
            if (res.agent_revision <= prevRev) return
            agentRevRef.current = res.agent_revision
            lastSeenAgentRevBySession.set(sid, res.agent_revision)
            if (typeof res.bound_doc_id === 'string' && res.bound_doc_id) {
              const targetDocId = res.bound_doc_id
              paletteStore.bindSession(sid, targetDocId)
              const tabs = typeof sidebarRight.tabsIn === 'function' ? (sidebarRight.tabsIn(sid) || []) : []
              const draftTabs = tabs.filter((t) => t && t.kind === STET_DRAFT_TAB_KIND)
              const matchingTab = draftTabs.find((t) => paletteStore.getTabDocId(makeDraftTabKey(sid, t)) === targetDocId)
              const blankTab = !matchingTab
                ? draftTabs.find((t) => !paletteStore.getTabDocId(makeDraftTabKey(sid, t)))
                : null
              const targetTab = matchingTab || blankTab || null
              if (targetTab) {
                if (!matchingTab) {
                  paletteStore.bindTab(makeDraftTabKey(sid, targetTab), targetDocId, { sessionId: sid })
                }
                if (typeof sidebarRight.isExpanded === 'function' && !sidebarRight.isExpanded()) {
                  sidebarRight.toggleExpanded?.()
                }
                sidebarRight.focus?.(targetTab.id)
              } else {
                sidebarRight.openTabIn?.(sid, STET_DRAFT_TAB_KIND, { params: { docId: targetDocId } })
              }
            } else {
              // Agent cleared/detached the draft while closed — sync binding quietly without popping the tab open.
              paletteStore.bindSession(sid, null)
            }
          } catch {
            // Ignore transient sync errors.
          }
        }
        const timer = setInterval(() => { void poll() }, Math.max(syncPollMs, 2400))
        return () => {
          cancelled = true
          clearInterval(timer)
        }
      }, [mode, sid])

      if (mode !== HEAD_MODE_V8 || !sid || !sidebarRight) return null

      const openDraftTab = () => {
        const tabs = typeof sidebarRight.tabsIn === 'function' ? (sidebarRight.tabsIn(sid) || []) : []
        const soleGuide = tabs.length === 1 && tabs[0]?.kind === 'guide' ? tabs[0] : null
        const draftTabs = tabs.filter((t) => t && t.kind === STET_DRAFT_TAB_KIND)
        if (draftTabs.length > 0) {
          const expanded = typeof sidebarRight.isExpanded === 'function' ? sidebarRight.isExpanded() : true
          const activeTab = typeof sidebarRight.active === 'function' ? sidebarRight.active() : null
          if (!expanded) {
            sidebarRight.toggleExpanded?.()
            sidebarRight.focus?.(draftTabs[draftTabs.length - 1].id)
            return
          }
          if (activeTab && activeTab.kind !== STET_DRAFT_TAB_KIND) {
            sidebarRight.focus?.(draftTabs[draftTabs.length - 1].id)
            return
          }
        }
        // No Draft tab open yet, OR already viewing a Draft tab: open a brand-new blank Draft tab alongside existing ones!
        if (typeof sidebarRight.openTabIn === 'function') {
          sidebarRight.openTabIn(sid, STET_DRAFT_TAB_KIND, soleGuide ? { replaceTab: soleGuide.id } : {})
        } else {
          sidebarRight.openTab?.(STET_DRAFT_TAB_KIND, soleGuide ? { replaceTab: soleGuide.id } : {})
        }
      }

      return h(React.Fragment, null,
        h('style', null, PALETTE_CSS),
        h('button', {
          type: 'button',
          className: 'stet-wb-headerDraftBtn',
          'data-stet-header-draft-btn': '',
          title: 'Open or focus this thread\'s Draft tab in the right panel',
          onClick: openDraftTab,
        },
        h(DraftTabIcon, { size: 14 }),
        h('span', null, 'Draft')))
    }
  }

  /**
   * Zero-height portal anchor (for `conversation.chat.aside` in v8 mode) that portals
   * `<EssayWorkbench />` into `[data-stet-workbench-host]` when available.
   */
  function WorkbenchPortalAnchor() {
    const ownerIdRef = useRef(`wb-aside-${Math.random().toString(36).slice(2)}`)
    const snap = usePaletteSnapshot()
    const hostEl = useWorkbenchHost()
    const [claimed, setClaimed] = useState(false)

    useIsoLayoutEffect(() => {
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
    }, [hostEl, snap.portalOwner])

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

      useIsoLayoutEffect(() => {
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
    DraftTabIcon,
    DraftTabTitle,
    DraftTabBody,
    BurstMapTabIcon,
    BurstMapTabTitle,
    BurstMapTabBody,
    setOpenBurstMapHandler,
    setOpenDraftDocHandler,
    createDraftSessionCoordinator,
    handleDraftTabClosed,
  }
}
