// Live Composition prompt injection & native DSH agent tool (`stet_composition`) for v8 mode.
//
// Bridges the GUI's bottom-left Composition Workbench (`EssayWorkbench`) directly into the DSH
// agent loop so the user can simply prompt e.g.:
//   "read the composition and change all the names Sally to Susan"
// without manual `.md` export or copy-paste:
// 1. `systemPrompt.section` + `systemPrompt.context` (refreshed right before every step via
//    `agent/pre-step`) inject the live active `<stet_composition>` markdown & metadata into the
//    model's runtime context.
// 2. `tools.register` exposes `stet_composition` (`read`, `replace`, `write`, `replace_block`,
//    `create`, `list`) across every DSH preset (`standard`, `ptc`, `cordis`, etc.).
// 3. Writes bump `agent_revision` so the browser's CodeMirror 6 Composition editor hot-applies
//    the updated prose in real time.

import {
  STET_COLLISIONS_PROMPT_NAME,
  STET_COLLISIONS_PROMPT_ORDER,
  createStetFieldTool,
} from './v8-ontology.js'

const MAX_INJECTED_COMPOSITION_CHARS = 12000

export const STET_COMPOSITION_TOOL_NAME = 'stet_composition'
export const STET_COMPOSITION_PROMPT_NAME = 'stet:composition'
export const STET_COMPOSITION_PROMPT_ORDER = 750

export const STET_COMPOSITION_SECTION_TEXT = [
  'Beside the chat prompt input in the DeepSeek Harness Web GUI is the user\'s live Composition workbench (the Stet Essay Palette).',
  'When the user refers to "the composition", "my composition", "the essay", "the draft", or "the composer" — or asks you to read, edit, rewrite, replace names/words, or draft prose in it — use the `stet_composition` tool and the `<stet_composition>` block in the runtime context.',
  'Edits applied through `stet_composition` (`replace`, `write`, `replace_block`, `create`) update the user\'s live Composition editor in the browser immediately; do not write a separate `.md` file on disk unless the user explicitly asks to save or export a file.',
].join(' ')

function parseJsonRecord(raw) {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw
  if (typeof raw !== 'string' || !raw) return {}
  try {
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {}
  } catch {
    return {}
  }
}

function parseLocalMeta(node) {
  const meta = parseJsonRecord(node?.meta_json)
  const local = parseJsonRecord(node?.local_meta_json !== undefined ? node?.local_meta_json : node?.local_meta)
  return { ...meta, ...local }
}

/**
 * Collect every node ID that is `vault_only`, `off_the_record`, or `shredded`, plus its
 * cycle-safe closure across `parent_id` descendants and `causal`/`structural` arrow links
 * (matching `stet-vaultd`'s `node_effective_visibility` boundary).
 */
export function buildVaultOnlyIdSet(state) {
  const vaultOnlyIds = new Set()
  const nodes = Array.isArray(state?.nodes) ? state.nodes : []
  const arrows = Array.isArray(state?.arrows) ? state.arrows : []
  if (nodes.length === 0) return vaultOnlyIds

  const adj = new Map()
  const addEdge = (u, v) => {
    if (!u || !v || u === v) return
    let list = adj.get(u)
    if (!list) {
      list = []
      adj.set(u, list)
    }
    list.push(v)
  }

  const queue = []
  for (const node of nodes) {
    if (!node || typeof node.id !== 'string') continue
    if (typeof node.parent_id === 'string' && node.parent_id) {
      addEdge(node.parent_id, node.id)
    }
    const local = parseLocalMeta(node)
    if (
      node.visibility === 'vault_only'
      || local.off_the_record === true
      || local.shredded === true
    ) {
      if (!vaultOnlyIds.has(node.id)) {
        vaultOnlyIds.add(node.id)
        queue.push(node.id)
      }
    }
  }

  for (const arrow of arrows) {
    if (!arrow || (arrow.role !== 'causal' && arrow.role !== 'structural')) continue
    if (typeof arrow.source_id === 'string' && typeof arrow.target_id === 'string') {
      addEdge(arrow.source_id, arrow.target_id)
      addEdge(arrow.target_id, arrow.source_id)
    }
  }

  let head = 0
  while (head < queue.length) {
    const cur = queue[head]
    head += 1
    const neighbors = adj.get(cur)
    if (!neighbors) continue
    for (const nextId of neighbors) {
      if (!vaultOnlyIds.has(nextId)) {
        vaultOnlyIds.add(nextId)
        queue.push(nextId)
      }
    }
  }

  return vaultOnlyIds
}

function isCompositionNode(node, vaultOnlyIds = null) {
  if (!node || typeof node !== 'object' || typeof node.id !== 'string') return false
  if (node.parent_id) return false
  if (node.visibility === 'vault_only') return false
  if (vaultOnlyIds && vaultOnlyIds.has(node.id)) return false
  const local = parseLocalMeta(node)
  if (local.ui_state === 'pruned' || local.off_the_record === true || local.shredded === true) return false
  return local.essay === true
}

export function deriveCompositionTitle(text, fallback = 'Untitled essay') {
  const firstLine = String(text ?? '')
    .split('\n')
    .map((line) => line.trim())
    .find((line) => line !== '') || ''
  const plain = firstLine
    .replace(/^#{1,6}\s*/, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/[*_`~]/g, '')
    .trim()
  if (plain) return plain.length > 56 ? `${plain.slice(0, 55)}\u2026` : plain
  return fallback
}

export function detectBlockKind(blockText) {
  const raw = typeof blockText === 'string' ? blockText : ''
  if (/^\s{0,3}(`{3,}|~{3,})/.test(raw)) return 'code'
  if (/^\s{0,3}#{1,6}(?:\s+|$)/.test(raw)) return 'heading'
  return 'paragraph'
}

function orderedProjectionsForDoc(state, docId) {
  const rows = Array.isArray(state?.live_projections) ? state.live_projections : []
  return rows
    .filter((row) => row && row.doc_id === docId && typeof row.block_id === 'string')
    .map((row, index) => ({
      doc_id: row.doc_id,
      block_id: row.block_id,
      ordinal: Number.isFinite(Number(row.ordinal)) ? Number(row.ordinal) : index,
      kind: typeof row.kind === 'string' && row.kind ? row.kind : 'paragraph',
      content: typeof row.content === 'string' ? row.content : '',
      updated_at: Number.isFinite(Number(row.updated_at)) ? Number(row.updated_at) : 0,
    }))
    .sort((a, b) => a.ordinal - b.ordinal || a.block_id.localeCompare(b.block_id))
}

function composeMarkdown(docNode, projections) {
  if (Array.isArray(projections) && projections.length > 0) {
    return projections
      .map((block) => {
        const raw = typeof block.content === 'string' ? block.content : ''
        if (block.kind === 'heading' && raw.trim() !== '' && !/^\s{0,3}#{1,6}\s/.test(raw)) {
          return `# ${raw.trim()}`
        }
        return raw
      })
      .join('\n\n')
  }
  return typeof docNode?.content === 'string' ? docNode.content : ''
}

/**
 * Split a Markdown document into paragraph/heading/code blocks for `save_essay_draft`, keeping
 * fenced code blocks intact across blank lines and reusing existing `block_id` anchors by ordinal.
 */
export function splitMarkdownIntoBlocks(markdownText, existingBlocks = []) {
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
    return {
      block_id: blockId,
      ordinal: index,
      kind: detectBlockKind(chunk),
      content: chunk,
    }
  })
}

function summarizeEssays(state, preferredActiveId) {
  const vaultOnlyIds = buildVaultOnlyIdSet(state)
  const nodes = Array.isArray(state?.nodes)
    ? state.nodes.filter((node) => isCompositionNode(node, vaultOnlyIds))
    : []
  const items = nodes.map((node) => {
    const local = parseLocalMeta(node)
    const projections = orderedProjectionsForDoc(state, node.id)
    const markdown = composeMarkdown(node, projections)
    const title = deriveCompositionTitle(markdown, local.title || 'Untitled essay')
    const latestProjAt = projections.reduce((max, p) => Math.max(max, Number(p.updated_at) || 0), 0)
    const lastActiveAt = Number(local.last_active_at) || 0
    const updatedAt = Math.max(lastActiveAt, latestProjAt, Number(node.created_at) || 0)
    return {
      node,
      local,
      docId: node.id,
      title,
      markdown,
      projections,
      lastActiveAt,
      updatedAt,
    }
  })

  items.sort((a, b) => (Number(a.node.created_at) || 0) - (Number(b.node.created_at) || 0)
    || a.docId.localeCompare(b.docId))

  let active = null
  if (preferredActiveId && !vaultOnlyIds.has(preferredActiveId)) {
    active = items.find((item) => item.docId === preferredActiveId) || null
  }
  if (!active && items.length > 0) {
    active = items
      .slice()
      .sort((a, b) => b.lastActiveAt - a.lastActiveAt || b.updatedAt - a.updatedAt)[0]
  }
  return { items, active, vaultOnlyIds }
}

function formatPromptContextSnapshot({ items, active }) {
  if (!active) {
    return [
      `<stet_composition active_doc_id="none" total_compositions="${items.length}">`,
      'No composition is currently open in the GUI Composition workbench. Use `stet_composition` with `action: "create"` if the user asks to draft a new composition.',
      '</stet_composition>',
    ].join('\n')
  }

  const rawBody = active.markdown || ''
  const truncated = rawBody.length > MAX_INJECTED_COMPOSITION_CHARS
  const visibleBody = truncated
    ? `${rawBody.slice(0, MAX_INJECTED_COMPOSITION_CHARS)}\n\n[...truncated — call stet_composition({ action: "read" }) for full text]`
    : rawBody

  return [
    `<stet_composition active_doc_id=${JSON.stringify(active.docId)} title=${JSON.stringify(active.title)} block_count="${active.projections.length || 1}" total_compositions="${items.length}">`,
    visibleBody,
    '</stet_composition>',
  ].join('\n')
}

function unwrapHostCall(envelope) {
  if (envelope && envelope.ok === true) return envelope.value
  const message = envelope?.error?.message || 'Stet v8 vault request failed.'
  const err = new Error(message)
  if (envelope?.error?.code) err.code = envelope.error.code
  throw err
}

let agentPulseSeq = 0

export function computeSpanInsertedBytes(prevText, nextText) {
  const prev = String(prevText ?? '')
  const next = String(nextText ?? '')
  if (prev === next) return 0
  let prefix = 0
  const minLen = Math.min(prev.length, next.length)
  while (prefix < minLen && prev.charCodeAt(prefix) === next.charCodeAt(prefix)) {
    prefix += 1
  }
  let suffix = 0
  while (
    suffix < (minLen - prefix)
    && prev.charCodeAt(prev.length - 1 - suffix) === next.charCodeAt(next.length - 1 - suffix)
  ) {
    suffix += 1
  }
  const insertedSlice = next.slice(prefix, next.length - suffix)
  return Buffer.byteLength(insertedSlice, 'utf8')
}

export function computeAgentTraceAccounting({
  action,
  prevBlocks = [],
  nextBlocks = [],
  prevAgentBlocks = [],
  findStr = '',
  replaceStr = '',
  replaceAll = true,
  nowMs = Date.now(),
}) {
  const prevByBlockId = new Map()
  for (const b of prevBlocks) {
    if (b && typeof b.block_id === 'string') {
      prevByBlockId.set(b.block_id, String(b.content ?? ''))
    }
  }
  const existingAgentSet = new Set(
    Array.isArray(prevAgentBlocks) ? prevAgentBlocks.filter((id) => typeof id === 'string') : [],
  )

  const agentBlocksPatch = {}
  const pulseEvents = []
  const hwTsUs = Math.max(1, Math.trunc(nowMs * 1000))
  let firstMatchRemaining = !replaceAll

  for (const block of nextBlocks) {
    const content = String(block.content ?? '')
    const totalBytes = Buffer.byteLength(content, 'utf8')
    const hasPrev = prevByBlockId.has(block.block_id)
    const prev = hasPrev ? prevByBlockId.get(block.block_id) : ''

    let insertedBytes = 0
    if (action === 'create' || !hasPrev) {
      insertedBytes = totalBytes
      agentBlocksPatch[block.block_id] = true
    } else if (prev === content) {
      insertedBytes = 0
    } else if (action === 'replace' && findStr.length > 0) {
      let matchCount = 0
      if (replaceAll) {
        matchCount = prev.split(findStr).length - 1
      } else if (firstMatchRemaining && prev.includes(findStr)) {
        matchCount = 1
        firstMatchRemaining = false
      }
      insertedBytes = matchCount > 0
        ? matchCount * Buffer.byteLength(replaceStr, 'utf8')
        : computeSpanInsertedBytes(prev, content)
      if (!existingAgentSet.has(block.block_id)) {
        agentBlocksPatch[block.block_id] = totalBytes > 0 && insertedBytes * 2 >= totalBytes
      }
    } else {
      const isDefaultPlaceholder = (prev === '' || prev === '# Untitled essay') && content !== prev
      if (isDefaultPlaceholder) {
        insertedBytes = totalBytes
        agentBlocksPatch[block.block_id] = true
      } else {
        insertedBytes = computeSpanInsertedBytes(prev, content)
        if (!existingAgentSet.has(block.block_id)) {
          agentBlocksPatch[block.block_id] = totalBytes > 0 && insertedBytes * 2 >= totalBytes
        }
      }
    }

    if (insertedBytes > 0) {
      pulseEvents.push({
        seq: pulseEvents.length + 1,
        node_id: block.block_id,
        hw_ts_us: hwTsUs,
        kind: 'paste',
        payload: {
          byte_length: insertedBytes,
          line_count: Math.max(1, content.split('\n').length),
        },
      })
    }
  }

  return { agentBlocksPatch, pulseEvents }
}

async function recordAgentPulseIfAny(hostCall, docId, pulseEvents, nowMs = Date.now()) {
  if (!Array.isArray(pulseEvents) || pulseEvents.length === 0) return
  agentPulseSeq += 1
  const res = await hostCall('ingest_trace', {
    batch: {
      schema: 'stet.trace.batch.v1',
      session_id: `stet_agent:${nowMs}_${agentPulseSeq}`,
      doc_id: docId,
      batch_seq: 0,
      events: pulseEvents,
    },
  })
  if (res && res.ok === false && res.error?.code && res.error.code !== 'unknown_method') {
    unwrapHostCall(res)
  }
}

/**
 * Shared coordinator between `/api/stet-v8` (browser workbench), DSH `systemPrompt` injection,
 * and the `stet_composition` agent tool.
 */
export function createCompositionBridge({ getHostCall, logger = console } = {}) {
  let hostCallFn = typeof getHostCall === 'function' ? null : null
  void hostCallFn
  let activeDocId = null
  let pinnedChatDocId = null
  let agentRevision = 0
  let toolRunSeq = 0
  const recentToolTouches = []
  const MAX_TOOL_TOUCHES = 48
  let promptContextText = formatPromptContextSnapshot({ items: [], active: null })
  let refreshInFlight = null

  const resolveHostCall = () => (typeof getHostCall === 'function' ? getHostCall() : null)

  async function refreshFromVault() {
    const hostCall = resolveHostCall()
    if (typeof hostCall !== 'function') return null
    if (refreshInFlight) return refreshInFlight
    refreshInFlight = (async () => {
      try {
        const state = unwrapHostCall(await hostCall('field_state', {}))
        const summary = summarizeEssays(state, activeDocId)
        if (pinnedChatDocId && summary.vaultOnlyIds.has(pinnedChatDocId)) {
          pinnedChatDocId = null
        }
        if (summary.active && !activeDocId) {
          activeDocId = summary.active.docId
        } else if (activeDocId && !summary.items.some((item) => item.docId === activeDocId)) {
          activeDocId = summary.active ? summary.active.docId : null
        }
        promptContextText = formatPromptContextSnapshot(summary)
        return { state, ...summary }
      } catch (err) {
        logger?.warn?.('[stet-composition] vault refresh failed:', err?.message || err)
        return null
      } finally {
        refreshInFlight = null
      }
    })()
    return refreshInFlight
  }

  return {
    get activeDocId() {
      return activeDocId
    },
    get pinnedChatDocId() {
      return pinnedChatDocId
    },
    get agentRevision() {
      return agentRevision
    },
    getPromptContextText() {
      return promptContextText
    },
    syncSnapshot() {
      return {
        active_doc_id: activeDocId,
        agent_revision: agentRevision,
        ...(pinnedChatDocId ? { pinned_chat_doc_id: pinnedChatDocId } : {}),
      }
    },
    setActiveFromBrowser(docId) {
      if (typeof docId === 'string' && docId.trim()) {
        activeDocId = docId.trim()
      }
      void refreshFromVault()
    },
    setPinnedChatFromBrowser(docId, pinned) {
      if (pinned === true && typeof docId === 'string' && docId.trim()) {
        pinnedChatDocId = docId.trim()
      } else if (pinned === false && (!docId || pinnedChatDocId === docId.trim())) {
        pinnedChatDocId = null
      }
      return pinnedChatDocId
    },
    recordToolTouch(touch = {}) {
      if (!touch || typeof touch.doc_id !== 'string' || !touch.doc_id.trim()) return
      toolRunSeq += 1
      recentToolTouches.push({
        run_id: `comp_${Date.now()}_${toolRunSeq}`,
        timestamp_ms: Number.isFinite(touch.timestamp_ms) ? touch.timestamp_ms : Date.now(),
        action: typeof touch.action === 'string' ? touch.action : 'read',
        doc_id: touch.doc_id.trim(),
        block_ids: Array.isArray(touch.block_ids) ? touch.block_ids.filter((b) => typeof b === 'string' && b) : [],
        before_head_hash: typeof touch.before_head_hash === 'string' ? touch.before_head_hash : undefined,
        after_head_hash: typeof touch.after_head_hash === 'string' ? touch.after_head_hash : undefined,
      })
      while (recentToolTouches.length > MAX_TOOL_TOUCHES) recentToolTouches.shift()
    },
    drainTurnTouches({ startedAtMs = 0, endedAtMs = Date.now() } = {}) {
      const low = Math.max(0, Number(startedAtMs) - 5_000)
      const high = Number(endedAtMs) + 5_000
      const matched = []
      for (let i = recentToolTouches.length - 1; i >= 0; i -= 1) {
        const entry = recentToolTouches[i]
        if (entry.timestamp_ms >= low && entry.timestamp_ms <= high) {
          matched.unshift(entry)
          recentToolTouches.splice(i, 1)
        }
      }
      const engaged_refs = []
      const tool_events = []
      for (const m of matched) {
        const isEdit = m.action === 'write' || m.action === 'replace' || m.action === 'replace_block' || m.action === 'create'
        engaged_refs.push({
          doc_id: m.doc_id,
          kind: isEdit ? 'composition_edit' : 'composition_read',
          action: m.action,
          block_ids: m.block_ids,
          ...(m.before_head_hash ? { before_head_hash: m.before_head_hash } : {}),
          ...(m.after_head_hash ? { after_head_hash: m.after_head_hash } : {}),
        })
        tool_events.push(
          {
            run_id: m.run_id,
            seq: 0,
            event_type: 'tool_call',
            payload: { tool: STET_COMPOSITION_TOOL_NAME, action: m.action, doc_id: m.doc_id, block_ids: m.block_ids },
            created_at: m.timestamp_ms,
          },
          {
            run_id: m.run_id,
            seq: 1,
            event_type: 'tool_result',
            payload: {
              tool: STET_COMPOSITION_TOOL_NAME,
              action: m.action,
              doc_id: m.doc_id,
              after_head_hash: m.after_head_hash || null,
            },
            created_at: m.timestamp_ms,
          },
        )
      }
      if (pinnedChatDocId && !engaged_refs.some((r) => r.doc_id === pinnedChatDocId)) {
        engaged_refs.push({
          doc_id: pinnedChatDocId,
          kind: 'pinned_chat',
        })
      }
      return { engaged_refs, tool_events }
    },
    notifyBrowserWrite(docId) {
      if (typeof docId === 'string' && docId.trim()) {
        activeDocId = docId.trim()
      }
      void refreshFromVault()
    },
    bumpAgentRevision(docId) {
      if (typeof docId === 'string' && docId.trim()) {
        activeDocId = docId.trim()
      }
      agentRevision += 1
      return agentRevision
    },
    refreshFromVault,
    resolveHostCall,
  }
}

const BLOCK_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['block_id', 'ordinal', 'kind', 'content'],
  properties: {
    block_id: { type: 'string' },
    ordinal: { type: 'integer' },
    kind: { type: 'string' },
    content: { type: 'string' },
  },
}

const LIST_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['doc_id', 'title', 'active', 'block_count'],
  properties: {
    doc_id: { type: 'string' },
    title: { type: 'string' },
    active: { type: 'boolean' },
    block_count: { type: 'integer' },
  },
}

const COMPOSITION_OUTPUT_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['ok', 'action', 'message'],
  properties: {
    ok: { type: 'boolean' },
    action: { type: 'string' },
    message: { type: 'string' },
    doc_id: { type: 'string' },
    title: { type: 'string' },
    markdown: { type: 'string' },
    replacements: { type: 'integer' },
    block_count: { type: 'integer' },
    blocks: { type: 'array', items: BLOCK_ITEM_SCHEMA },
    compositions: { type: 'array', items: LIST_ITEM_SCHEMA },
  },
}

/**
 * Build the native DSH `stet_composition` tool.
 */
export function createStetCompositionTool(bridge) {
  if (!bridge || typeof bridge.refreshFromVault !== 'function') {
    throw new TypeError('createStetCompositionTool requires a composition bridge')
  }

  return {
    name: STET_COMPOSITION_TOOL_NAME,
    host: 'independent',
    description:
      'Read, edit, search-and-replace, create, or list essays in the user\'s live Stet Composition workbench in the GUI. Omit doc_id to operate on the currently active composition open below the prompt box. Use action="read" to inspect the full markdown and block ids; action="replace" with find and replace (e.g. find="Sally", replace="Susan") to replace text across the composition; action="write" with markdown to rewrite or update the full composition; action="replace_block" with block_id and markdown to update one block; action="create" with markdown to create and open a new public composition; action="list" to list all compositions. Every write updates the live GUI editor immediately.',
    parameters: {
      type: 'object',
      additionalProperties: false,
      required: ['action'],
      properties: {
        action: {
          type: 'string',
          enum: ['read', 'replace', 'write', 'replace_block', 'create', 'list'],
          description: 'Operation to perform on the live Stet composition.',
        },
        doc_id: {
          type: 'string',
          description: 'Optional composition doc_id (or exact title). Omit to target the currently active composition in the GUI.',
        },
        find: {
          type: 'string',
          description: 'Exact substring to find when action="replace" (non-empty).',
        },
        replace: {
          type: 'string',
          description: 'Replacement text when action="replace" (may be empty string to delete matches).',
        },
        replace_all: {
          type: 'boolean',
          description: 'When action="replace", replace all occurrences (default true) or only the first occurrence (false).',
        },
        markdown: {
          type: 'string',
          description: 'Full Markdown content for action="write" or action="create", or replacement block text for action="replace_block".',
        },
        block_id: {
          type: 'string',
          description: 'Target block_id (e.g. "b_1") when action="replace_block".',
        },
        title: {
          type: 'string',
          description: 'Optional explicit title override for action="create" or action="write".',
        },
      },
    },
    output: {
      schema: COMPOSITION_OUTPUT_SCHEMA,
      render: (_args, value) => [
        {
          type: 'text',
          text: value.markdown !== undefined
            ? `${value.message}\n\n${value.markdown}`
            : JSON.stringify(value),
        },
      ],
    },
    async execute(args = {}) {
      const action = typeof args.action === 'string' ? args.action : ''
      const hostCall = bridge.resolveHostCall()
      if (typeof hostCall !== 'function') {
        return {
          ok: false,
          action: action || 'unknown',
          message: 'Stet composition host route is not ready yet.',
        }
      }

      const snapshot = await bridge.refreshFromVault()
      if (!snapshot) {
        return {
          ok: false,
          action,
          message: 'Could not read composition state from stet-vaultd.',
        }
      }

      const resolveTarget = () => {
        const requested = typeof args.doc_id === 'string' ? args.doc_id.trim() : ''
        const vaultOnlyIds = snapshot.vaultOnlyIds
        if (!requested) {
          return snapshot.active && !vaultOnlyIds?.has(snapshot.active.docId)
            ? snapshot.active
            : null
        }
        if (vaultOnlyIds?.has(requested)) return null
        return (
          snapshot.items.find((item) => !vaultOnlyIds?.has(item.docId) && item.docId === requested)
          || snapshot.items.find((item) => !vaultOnlyIds?.has(item.docId) && item.title.toLowerCase() === requested.toLowerCase())
          || null
        )
      }

      if (action === 'list') {
        const compositions = snapshot.items.map((item) => ({
          doc_id: item.docId,
          title: item.title,
          active: snapshot.active ? item.docId === snapshot.active.docId : false,
          block_count: item.projections.length || 1,
        }))
        return {
          ok: true,
          action: 'list',
          message: compositions.length === 0
            ? 'No compositions exist in the Stet palette yet.'
            : `Found ${compositions.length} composition(s); active: ${snapshot.active ? `${snapshot.active.title} (${snapshot.active.docId})` : 'none'}.`,
          compositions,
        }
      }

      if (action === 'create') {
        const rawMarkdown = typeof args.markdown === 'string' && args.markdown.trim()
          ? args.markdown.replace(/\r\n?/g, '\n')
          : `# ${typeof args.title === 'string' && args.title.trim() ? args.title.trim() : 'Untitled essay'}\n\n`
        const title = typeof args.title === 'string' && args.title.trim()
          ? args.title.trim()
          : deriveCompositionTitle(rawMarkdown, 'Untitled essay')
        const nowMs = Date.now()
        const blocks = splitMarkdownIntoBlocks(rawMarkdown, [])
        const { agentBlocksPatch, pulseEvents } = computeAgentTraceAccounting({
          action: 'create',
          prevBlocks: [],
          nextBlocks: blocks,
          nowMs,
        })
        const localMeta = {
          essay: true,
          pinned: true,
          title,
          last_active_at: nowMs,
        }
        const created = unwrapHostCall(await hostCall('create_document', {
          text: rawMarkdown,
          kind: 'motif',
          visibility: 'public',
          local_meta: localMeta,
        }))
        const savedCreate = unwrapHostCall(await hostCall('save_essay_draft', {
          doc_id: created.id,
          blocks,
          local_meta: { ...localMeta, agent_blocks_patch: agentBlocksPatch },
        }))
        await recordAgentPulseIfAny(hostCall, created.id, pulseEvents, nowMs)
        bridge.recordToolTouch?.({
          action: 'create',
          doc_id: created.id,
          block_ids: blocks.map((b) => b.block_id),
          after_head_hash: savedCreate?.head_hash,
          timestamp_ms: nowMs,
        })
        bridge.bumpAgentRevision(created.id)
        await bridge.refreshFromVault()
        return {
          ok: true,
          action: 'create',
          doc_id: created.id,
          title,
          markdown: rawMarkdown,
          block_count: blocks.length,
          blocks: blocks.map((b) => ({
            block_id: b.block_id,
            ordinal: b.ordinal,
            kind: b.kind,
            content: b.content,
          })),
          message: `Created and opened composition "${title}" (${created.id}) with ${blocks.length} block(s).`,
        }
      }

      const target = resolveTarget()
      if (!target) {
        return {
          ok: false,
          action,
          message: args.doc_id
            ? `No composition found matching "${args.doc_id}". Call stet_composition({ action: "list" }) to see available compositions.`
            : 'No active composition is open in the workbench yet. Call stet_composition({ action: "create", markdown: "..." }) to create one.',
        }
      }

      if (action === 'read') {
        const blocks = (target.projections.length > 0
          ? target.projections
          : splitMarkdownIntoBlocks(target.markdown, [])
        ).map((b, idx) => ({
          block_id: b.block_id,
          ordinal: Number.isFinite(Number(b.ordinal)) ? Number(b.ordinal) : idx,
          kind: b.kind || 'paragraph',
          content: b.content ?? '',
        }))
        bridge.recordToolTouch?.({
          action: 'read',
          doc_id: target.docId,
          block_ids: blocks.map((b) => b.block_id),
        })
        return {
          ok: true,
          action: 'read',
          doc_id: target.docId,
          title: target.title,
          markdown: target.markdown,
          block_count: blocks.length,
          blocks,
          message: `Read composition "${target.title}" (${target.docId}, ${blocks.length} block(s)).`,
        }
      }

      if (action === 'replace') {
        const findStr = typeof args.find === 'string' ? args.find : ''
        if (findStr.length === 0) {
          return {
            ok: false,
            action: 'replace',
            doc_id: target.docId,
            title: target.title,
            message: 'Parameter "find" must be a non-empty string for action="replace".',
          }
        }
        const replaceStr = typeof args.replace === 'string' ? args.replace : ''
        const replaceAll = args.replace_all !== false
        const currentMarkdown = target.markdown

        let nextMarkdown = currentMarkdown
        let count = 0
        if (replaceAll) {
          const parts = currentMarkdown.split(findStr)
          count = parts.length - 1
          if (count > 0) nextMarkdown = parts.join(replaceStr)
        } else {
          const at = currentMarkdown.indexOf(findStr)
          if (at !== -1) {
            count = 1
            nextMarkdown = currentMarkdown.slice(0, at) + replaceStr + currentMarkdown.slice(at + findStr.length)
          }
        }

        if (count === 0) {
          return {
            ok: true,
            action: 'replace',
            doc_id: target.docId,
            title: target.title,
            markdown: currentMarkdown,
            replacements: 0,
            block_count: target.projections.length || 1,
            message: `No occurrences of "${findStr}" were found in "${target.title}".`,
          }
        }

        const nowMs = Date.now()
        const prevBlocks = target.projections.length > 0
          ? target.projections
          : splitMarkdownIntoBlocks(currentMarkdown, [])
        const blocks = splitMarkdownIntoBlocks(nextMarkdown, prevBlocks)
        const { agentBlocksPatch, pulseEvents } = computeAgentTraceAccounting({
          action: 'replace',
          prevBlocks,
          nextBlocks: blocks,
          prevAgentBlocks: target.local.agent_blocks,
          findStr,
          replaceStr,
          replaceAll,
          nowMs,
        })
        const nextTitle = deriveCompositionTitle(nextMarkdown, target.local.title || target.title)
        const localMeta = {
          ...target.local,
          essay: true,
          pinned: true,
          title: nextTitle,
          last_active_at: nowMs,
          agent_blocks_patch: agentBlocksPatch,
        }
        const savedReplace = unwrapHostCall(await hostCall('save_essay_draft', {
          doc_id: target.docId,
          blocks,
          local_meta: localMeta,
        }))
        await recordAgentPulseIfAny(hostCall, target.docId, pulseEvents, nowMs)
        bridge.recordToolTouch?.({
          action: 'replace',
          doc_id: target.docId,
          block_ids: Object.keys(agentBlocksPatch).filter((k) => agentBlocksPatch[k] === true),
          after_head_hash: savedReplace?.head_hash,
          timestamp_ms: nowMs,
        })
        bridge.bumpAgentRevision(target.docId)
        await bridge.refreshFromVault()

        return {
          ok: true,
          action: 'replace',
          doc_id: target.docId,
          title: nextTitle,
          markdown: nextMarkdown,
          replacements: count,
          block_count: blocks.length,
          blocks,
          message: `Replaced ${count} occurrence(s) of "${findStr}" with "${replaceStr}" in "${nextTitle}".`,
        }
      }

      if (action === 'write') {
        if (typeof args.markdown !== 'string') {
          return {
            ok: false,
            action: 'write',
            doc_id: target.docId,
            title: target.title,
            message: 'Parameter "markdown" is required for action="write".',
          }
        }
        const nowMs = Date.now()
        const prevBlocks = target.projections.length > 0
          ? target.projections
          : splitMarkdownIntoBlocks(target.markdown, [])
        const nextMarkdown = args.markdown.replace(/\r\n?/g, '\n')
        const blocks = splitMarkdownIntoBlocks(nextMarkdown, prevBlocks)
        const { agentBlocksPatch, pulseEvents } = computeAgentTraceAccounting({
          action: 'write',
          prevBlocks,
          nextBlocks: blocks,
          prevAgentBlocks: target.local.agent_blocks,
          nowMs,
        })
        const nextTitle = typeof args.title === 'string' && args.title.trim()
          ? args.title.trim()
          : deriveCompositionTitle(nextMarkdown, target.local.title || target.title)
        const localMeta = {
          ...target.local,
          essay: true,
          pinned: true,
          title: nextTitle,
          last_active_at: nowMs,
          agent_blocks_patch: agentBlocksPatch,
        }
        const savedWrite = unwrapHostCall(await hostCall('save_essay_draft', {
          doc_id: target.docId,
          blocks,
          local_meta: localMeta,
        }))
        await recordAgentPulseIfAny(hostCall, target.docId, pulseEvents, nowMs)
        bridge.recordToolTouch?.({
          action: 'write',
          doc_id: target.docId,
          block_ids: Object.keys(agentBlocksPatch).filter((k) => agentBlocksPatch[k] === true),
          after_head_hash: savedWrite?.head_hash,
          timestamp_ms: nowMs,
        })
        bridge.bumpAgentRevision(target.docId)
        await bridge.refreshFromVault()

        return {
          ok: true,
          action: 'write',
          doc_id: target.docId,
          title: nextTitle,
          markdown: nextMarkdown,
          block_count: blocks.length,
          blocks,
          message: `Updated composition "${nextTitle}" (${blocks.length} block(s)).`,
        }
      }

      if (action === 'replace_block') {
        const blockId = typeof args.block_id === 'string' ? args.block_id.trim() : ''
        if (!blockId || typeof args.markdown !== 'string') {
          return {
            ok: false,
            action: 'replace_block',
            doc_id: target.docId,
            title: target.title,
            message: 'Parameters "block_id" and "markdown" are required for action="replace_block".',
          }
        }
        const existing = target.projections.length > 0
          ? target.projections
          : splitMarkdownIntoBlocks(target.markdown, [])
        const idx = existing.findIndex((b) => b.block_id === blockId)
        if (idx === -1) {
          return {
            ok: false,
            action: 'replace_block',
            doc_id: target.docId,
            title: target.title,
            message: `Block "${blockId}" was not found in "${target.title}". Available blocks: ${existing.map((b) => b.block_id).join(', ')}.`,
          }
        }
        const replacementChunk = args.markdown.replace(/\r\n?/g, '\n').trim()
        const blocks = existing.map((b, i) => (i === idx
          ? {
              block_id: b.block_id,
              ordinal: i,
              kind: detectBlockKind(replacementChunk),
              content: replacementChunk,
            }
          : {
              block_id: b.block_id,
              ordinal: i,
              kind: b.kind || detectBlockKind(b.content),
              content: b.content,
            }))
        const nowMs = Date.now()
        const { agentBlocksPatch, pulseEvents } = computeAgentTraceAccounting({
          action: 'replace_block',
          prevBlocks: existing,
          nextBlocks: blocks,
          prevAgentBlocks: target.local.agent_blocks,
          nowMs,
        })
        const nextMarkdown = blocks.map((b) => b.content).join('\n\n')
        const nextTitle = deriveCompositionTitle(nextMarkdown, target.local.title || target.title)
        const localMeta = {
          ...target.local,
          essay: true,
          pinned: true,
          title: nextTitle,
          last_active_at: nowMs,
          agent_blocks_patch: agentBlocksPatch,
        }
        const savedBlock = unwrapHostCall(await hostCall('save_essay_draft', {
          doc_id: target.docId,
          blocks,
          local_meta: localMeta,
        }))
        await recordAgentPulseIfAny(hostCall, target.docId, pulseEvents, nowMs)
        bridge.recordToolTouch?.({
          action: 'replace_block',
          doc_id: target.docId,
          block_ids: [blockId],
          after_head_hash: savedBlock?.head_hash,
          timestamp_ms: nowMs,
        })
        bridge.bumpAgentRevision(target.docId)
        await bridge.refreshFromVault()

        return {
          ok: true,
          action: 'replace_block',
          doc_id: target.docId,
          title: nextTitle,
          markdown: nextMarkdown,
          block_count: blocks.length,
          blocks,
          message: `Updated block ${blockId} in "${nextTitle}".`,
        }
      }

      return {
        ok: false,
        action,
        message: `Unknown action "${action}". Expected read, replace, write, replace_block, create, or list.`,
      }
    },
  }
}

/**
 * Register the `stet_composition` native tool, `systemPrompt` section + live `<stet_composition>`
 * runtime context, and pre-step vault refresh on a Cordis Host context.
 */
export function registerCompositionAgentIntegration(ctx, bridge, ontologyCompiler = null) {
  if (!ctx || !bridge) return

  if (typeof ctx.inject === 'function') {
    ctx.inject(['tools'], (toolsCtx) => {
      const tools = toolsCtx.tools ?? toolsCtx.get?.('tools')
      if (!tools || typeof tools.register !== 'function') return
      const compTool = createStetCompositionTool(bridge)
      toolsCtx.effect(() => tools.register(compTool), `stet: tool ${compTool.name}`)
      const fieldTool = createStetFieldTool({
        getHostCall: () => bridge.resolveHostCall(),
        getActiveDocId: () => bridge.activeDocId,
      })
      toolsCtx.effect(() => tools.register(fieldTool), `stet: tool ${fieldTool.name}`)
    })

    ctx.inject(['systemPrompt'], (promptCtx) => {
      const sp = promptCtx.systemPrompt ?? promptCtx.get?.('systemPrompt')
      if (!sp) return
      if (typeof sp.section === 'function') {
        sp.section({
          name: STET_COMPOSITION_PROMPT_NAME,
          order: STET_COMPOSITION_PROMPT_ORDER,
          interpolate: false,
          text: () => STET_COMPOSITION_SECTION_TEXT,
          retirement: 'The Stet composition workbench instructions no longer apply.',
        })
      }
      if (typeof sp.context === 'function') {
        sp.context({
          name: STET_COMPOSITION_PROMPT_NAME,
          order: STET_COMPOSITION_PROMPT_ORDER,
          interpolate: false,
          text: () => bridge.getPromptContextText(),
        })
        if (ontologyCompiler) {
          sp.context({
            name: STET_COLLISIONS_PROMPT_NAME,
            order: STET_COLLISIONS_PROMPT_ORDER,
            interpolate: false,
            text: () => ontologyCompiler.getCollisionsPromptText(),
          })
        }
      }
    })
  }

  if (typeof ctx.on === 'function') {
    ctx.on(
      'agent/pre-step',
      async (payload, next) => {
        await bridge.refreshFromVault()
        if (ontologyCompiler) {
          const sel = payload?.modelSelection
          if (sel && sel.provider && sel.model) {
            ontologyCompiler.rememberWorkingRoute(sel.provider, sel.model)
          }
          const msgs = Array.isArray(payload?.messages) ? payload.messages : []
          let promptText = ''
          for (let i = msgs.length - 1; i >= 0; i -= 1) {
            const m = msgs[i]
            if (!m || m.role !== 'user') continue
            if (Array.isArray(m.content)) {
              promptText = m.content
                .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
                .map((b) => b.text)
                .join('\n')
                .trim()
            } else if (typeof m.content === 'string') {
              promptText = m.content.trim()
            }
            if (promptText) break
          }
          await ontologyCompiler.refreshPreStepCollisions({
            promptText,
            activeDocId: bridge.activeDocId,
            sessionId: payload?.agent?.session?.id ?? null,
          })
        }
        return next()
      },
      { prepend: true },
    )
  }
}
