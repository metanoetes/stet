// Pure v8 Field view model for the DSH thread head.
//
// v8 stores immutable content nodes, weighted arrows and a mutable live-projection scratchpad.
// This module turns the daemon's `field_state` payload into the Reddit-shaped tree the UI needs:
// child branches, multi-parent merge pills, pruned stubs, associative backlink flairs and Reader
// Mode eligibility. It has no DOM, network or React dependency and is covered by Vitest.

export const FIELD_API = '/api/stet-v8'

export async function callFieldHost(method, params = {}, fetchImpl = globalThis.fetch) {
  if (typeof fetchImpl !== 'function') throw new Error('fetch is unavailable')
  const response = await fetchImpl(FIELD_API, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
    credentials: 'same-origin',
    body: JSON.stringify({ method, params }),
  })
  let payload = null
  try { payload = await response.json() } catch { payload = null }
  if (!response.ok) {
    throw new Error(`Stet v8 host answered HTTP ${response.status}`)
  }
  if (!payload || payload.ok !== true) {
    const error = payload && payload.error ? payload.error : {}
    const failure = new Error(error.message || 'The Stet v8 host refused the request.')
    failure.code = error.code
    throw failure
  }
  return payload.value
}

export const ARROW_ROLES = Object.freeze([
  'causal', 'structural', 'compilation', 'associative', 'preference',
])

export const CAUSAL_PARENT_TYPES = Object.freeze(['replies_to', 'forks_from', 'merges'])

export const ASSOCIATIVE_FLAIR_TYPES = Object.freeze([
  'tagged_with', 'aliases', 'supports', 'contradicts', 'synthesizes', 'abstracts',
  'supersedes', 'prefers', 'rejects',
])

export const CORE_ARROW_TYPES_BY_ROLE = Object.freeze({
  causal: Object.freeze(['replies_to', 'forks_from', 'merges']),
  structural: Object.freeze(['contains', 'span_of', 'member_of']),
  compilation: Object.freeze(['compiles_from', 'interprets', 'distills']),
  associative: Object.freeze([
    'tagged_with', 'aliases', 'supports', 'contradicts', 'synthesizes', 'abstracts', 'supersedes',
  ]),
  preference: Object.freeze(['prefers', 'rejects']),
})

export const NAMESPACED_PREDICATE_RE = /^[a-z][a-z0-9_-]*:[a-z][a-z0-9_-]*$/

export const VISIBILITY_OPTIONS = Object.freeze([
  Object.freeze({ value: 'public', icon: '\uD83C\uDF10', label: 'Public', pill: '\uD83C\uDF10 Public' }),
])

export const ACTIVE_MODE_PROFILES = Object.freeze([
  Object.freeze({ value: 'summoned', label: 'Summoned' }),
  Object.freeze({ value: 'drafting', label: 'Drafting' }),
  Object.freeze({ value: 'revising', label: 'Revising' }),
])

export function isValidArrowType(role, type) {
  if (!ARROW_ROLES.includes(role) || typeof type !== 'string') return false
  const trimmed = type.trim()
  if (!trimmed) return false
  const core = CORE_ARROW_TYPES_BY_ROLE[role] || []
  if (core.includes(trimmed)) return true
  return role === 'associative' && NAMESPACED_PREDICATE_RE.test(trimmed)
}

function parseJsonRecord(raw) {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw
  if (typeof raw !== 'string' || !raw || raw === '{}') return {}
  try {
    const value = JSON.parse(raw)
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {}
  } catch {
    return {}
  }
}

export function parseNodeMeta(node) {
  return parseJsonRecord(node && node.meta_json)
}

export function parseLocalMeta(node) {
  const meta = parseNodeMeta(node)
  const local = parseJsonRecord(node && (node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta))
  return { ...meta, ...local }
}

export function parseArrowMeta(arrow) {
  return parseJsonRecord(arrow && arrow.meta_json)
}

export function nodeProvenance(node) {
  const meta = parseNodeMeta(node)
  if (meta && meta.trace && typeof meta.trace === 'object' && meta.trace.schema === 'stet.trace.v1') {
    return 'traced'
  }
  if (node && typeof node.author_sig === 'string' && node.author_sig.trim() !== '') {
    return 'signed'
  }
  return 'migrated'
}

export function isDshTurnNode(node) {
  if (!node || typeof node !== 'object') return false
  if (node.kind === 'turn_user' || node.kind === 'turn_assistant') return true
  const rawLocal = node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta
  if (typeof rawLocal === 'string') {
    if (rawLocal.includes('dsh') && parseJsonRecord(rawLocal).board === 'dsh') return true
  } else if (rawLocal && typeof rawLocal === 'object' && rawLocal.board === 'dsh') {
    return true
  }
  const rawMeta = node.meta_json
  if (typeof rawMeta === 'string') {
    if (rawMeta.includes('dsh') && parseJsonRecord(rawMeta).board === 'dsh') return true
  } else if (rawMeta && typeof rawMeta === 'object' && rawMeta.board === 'dsh') {
    return true
  }
  return false
}

export function isBurstSnapshotNode(node) {
  if (!node || typeof node !== 'object' || node.kind !== 'snapshot') return false
  const meta = parseNodeMeta(node)
  if (meta.snapshot_role === 'l2_burst' || meta.burst) return true
  const local = parseLocalMeta(node)
  return local.board === 'burst'
}

export function splitDshFieldState(state, showDshTurns = false, showBursts = false) {
  const normalized = state && Array.isArray(state.nodes) ? state : normalizeFieldState(state)
  let localDshCount = 0
  let localBurstCount = 0
  const keptNodes = []
  for (const node of normalized.nodes) {
    if (isDshTurnNode(node)) {
      localDshCount += 1
      if (showDshTurns) keptNodes.push(node)
    } else if (isBurstSnapshotNode(node)) {
      localBurstCount += 1
      if (showBursts) keptNodes.push(node)
    } else {
      keptNodes.push(node)
    }
  }
  const counts = normalized.counts && typeof normalized.counts === 'object' ? normalized.counts : null
  const dshCount = Math.max(localDshCount, Number(counts?.dsh_turn_count) || 0)
  const burstCount = Math.max(localBurstCount, Number(counts?.burst_count) || 0)
  if ((showDshTurns || localDshCount === 0) && (showBursts || localBurstCount === 0)) {
    return { state: normalized, dshTurnCount: dshCount, burstCount }
  }
  const keptIds = new Set(keptNodes.map((node) => node.id))
  const keptArrows = normalized.arrows.filter(
    (arrow) => keptIds.has(arrow.source_id) && keptIds.has(arrow.target_id),
  )
  return {
    state: {
      ...normalized,
      nodes: keptNodes,
      arrows: keptArrows,
    },
    dshTurnCount: dshCount,
    burstCount,
  }
}

export function isEssayNode(node) {
  if (!node || typeof node !== 'object' || typeof node.id !== 'string') return false
  if (node.parent_id) return false
  return parseLocalMeta(node).essay === true
}

export function deriveEssayTitle(text, fallback = 'Untitled essay') {
  const firstLine = String(text == null ? '' : text)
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

export function normalizeFieldState(value) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) {
    throw new Error('The Stet v8 host returned an unexpected field_state.')
  }
  const nodes = Array.isArray(value.nodes)
    ? value.nodes.filter((node) => node && typeof node === 'object' && typeof node.id === 'string')
    : []
  const arrows = Array.isArray(value.arrows)
    ? value.arrows.filter((arrow) => arrow && typeof arrow === 'object'
      && typeof arrow.id === 'string'
      && typeof arrow.source_id === 'string'
      && typeof arrow.target_id === 'string')
    : []
  const live = Array.isArray(value.live_projections)
    ? value.live_projections.filter((row) => row && typeof row === 'object'
      && typeof row.doc_id === 'string' && typeof row.block_id === 'string')
    : []
  const marginCards = Array.isArray(value.margin_cards)
    ? value.margin_cards.filter((card) => card && typeof card === 'object'
      && typeof card.card_id === 'string' && typeof card.node_id === 'string')
    : []
  const delegations = Array.isArray(value.delegations)
    ? value.delegations.filter((row) => row && typeof row === 'object')
    : []
  const attestations = Array.isArray(value.attestations)
    ? value.attestations.filter((row) => row && typeof row === 'object')
    : []
  const dpoPairs = Array.isArray(value.dpo_pairs)
    ? value.dpo_pairs.filter((row) => row && typeof row === 'object' && typeof row.id === 'string')
    : []
  const activeProfile = typeof value.active_profile === 'string'
    && ['summoned', 'drafting', 'revising'].includes(value.active_profile)
    ? value.active_profile
    : 'summoned'
  const modelPosture = value.model_posture && typeof value.model_posture === 'object' && !Array.isArray(value.model_posture)
    ? value.model_posture
    : null
  const modelRouting = value.model_routing && typeof value.model_routing === 'object' && !Array.isArray(value.model_routing)
    ? value.model_routing
    : null
  const scoped = typeof value.scoped === 'string' && value.scoped.trim() ? value.scoped.trim() : null
  const counts = value.counts && typeof value.counts === 'object' && !Array.isArray(value.counts)
    ? value.counts
    : null
  return {
    author_pubkey: typeof value.author_pubkey === 'string' ? value.author_pubkey : null,
    schema_version: Number.isFinite(Number(value.schema_version)) ? Number(value.schema_version) : 8,
    active_profile: activeProfile,
    ...(scoped ? { scoped } : {}),
    ...(counts ? { counts } : {}),
    nodes,
    arrows,
    live_projections: live,
    margin_cards: marginCards,
    delegations,
    attestations,
    dpo_pairs: dpoPairs,
    model_posture: modelPosture,
    model_routing: modelRouting,
  }
}

export function nodeUiState(node) {
  const local = parseLocalMeta(node)
  return typeof local.ui_state === 'string' ? local.ui_state : null
}

export function isPrunedNode(node, arrows) {
  if (!node || typeof node.id !== 'string') return false
  if (nodeUiState(node) === 'pruned') return true
  return (Array.isArray(arrows) ? arrows : []).some((arrow) =>
    arrow.role === 'causal' && arrow.type === 'replies_to'
      && arrow.source_id === node.id && arrow.status === 'pruned')
}

export function nodeTitle(node, max = 72) {
  const text = node && typeof node.content === 'string' ? node.content : ''
  const line = text.split('\n').map((part) => part.trim()).find(Boolean) || 'Untitled'
  return line.length > max ? `${line.slice(0, max - 1)}…` : line
}

function compareNode(a, b) {
  const at = Number(a.created_at) || 0
  const bt = Number(b.created_at) || 0
  if (at !== bt) return at - bt
  return String(a.id).localeCompare(String(b.id))
}

/**
 * Build the thread forest and side indexes from normalized field state.
 * @returns {{ nodesById: Map<string, object>, roots: object[], childrenByParent: Map<string, object[]>, parentsByNode: Map<string, string[]>, mergeParentsByNode: Map<string, string[]>, backlinksByNode: Map<string, object[]>, prunedIds: Set<string>, cycleBroken: string[] }}
 */
export function buildFieldThread(state) {
  const normalized = state && Array.isArray(state.nodes) ? state : normalizeFieldState(state)
  const nodesById = new Map(normalized.nodes.map((node) => [node.id, node]))
  const parentsByNode = new Map()
  const mergeParentsByNode = new Map()
  const childrenByParent = new Map()
  const backlinksByNode = new Map()
  const prunedIds = new Set()

  const addParent = (child, parent, merge = false) => {
    if (!nodesById.has(parent) || parent === child) return
    let parents = parentsByNode.get(child)
    if (!parents) { parents = []; parentsByNode.set(child, parents) }
    if (!parents.includes(parent)) parents.push(parent)
    if (merge) {
      let merges = mergeParentsByNode.get(child)
      if (!merges) { merges = []; mergeParentsByNode.set(child, merges) }
      if (!merges.includes(parent)) merges.push(parent)
    }
    let children = childrenByParent.get(parent)
    if (!children) { children = []; childrenByParent.set(parent, children) }
    if (!children.includes(child)) children.push(child)
  }

  const prunedReplySourceIds = new Set()
  for (const arrow of normalized.arrows) {
    if (
      arrow.role === 'causal'
      && arrow.type === 'replies_to'
      && arrow.status === 'pruned'
    ) {
      prunedReplySourceIds.add(arrow.source_id)
    }
  }

  for (const node of normalized.nodes) {
    if (node.parent_id) addParent(node.id, node.parent_id)
    if (nodeUiState(node) === 'pruned' || prunedReplySourceIds.has(node.id)) {
      prunedIds.add(node.id)
    }
  }

  for (const arrow of normalized.arrows) {
    if (!nodesById.has(arrow.source_id) || !nodesById.has(arrow.target_id)) continue
    if (arrow.role === 'causal' && CAUSAL_PARENT_TYPES.includes(arrow.type)) {
      addParent(arrow.source_id, arrow.target_id, arrow.type === 'merges')
      continue
    }
    if ((arrow.role === 'associative' || arrow.role === 'preference') && arrow.status !== 'pruned' && (arrow.weight === undefined || arrow.weight >= 0)) {
      const addBacklink = (from, to, direction) => {
        let list = backlinksByNode.get(from)
        if (!list) { list = []; backlinksByNode.set(from, list) }
        list.push({ arrow, direction, node_id: to, type: arrow.type })
      }
      addBacklink(arrow.source_id, arrow.target_id, 'out')
      addBacklink(arrow.target_id, arrow.source_id, 'in')
    }
  }

  for (const children of childrenByParent.values()) children.sort((a, b) => compareNode(nodesById.get(a), nodesById.get(b)))
  for (const parents of parentsByNode.values()) {
    const byId = (a, b) => compareNode(nodesById.get(a), nodesById.get(b))
    parents.sort(byId)
  }
  for (const parents of mergeParentsByNode.values()) {
    parents.sort((a, b) => compareNode(nodesById.get(a), nodesById.get(b)))
  }
  // A merge has all of its parents; an explicit `merges` arrow is the signal that the node is a
  // multi-parent synthesis rather than an ordinary single-parent reply.
  for (const childId of [...mergeParentsByNode.keys()]) {
    mergeParentsByNode.set(childId, (parentsByNode.get(childId) || []).slice())
  }
  for (const list of backlinksByNode.values()) {
    list.sort((a, b) => String(a.arrow.id).localeCompare(String(b.arrow.id)))
  }

  const all = normalized.nodes.slice().sort(compareNode)
  const roots = all.filter((node) => !(parentsByNode.get(node.id) || []).length)
  const rootIds = new Set(roots.map((node) => node.id))
  const cycleBroken = []
  const cycleBrokenSet = new Set()
  // Break BOTH unreachable causal cycles AND cycles reachable from a root via 3-color DFS so
  // the resulting `(roots, childrenByParent)` forest is strictly acyclic and never overflows
  // the React render stack.
  const color = new Map() // 0/undef = white, 1 = gray (on active stack), 2 = black (done)
  const breakEdge = (parentId, childId) => {
    const ch = childrenByParent.get(parentId)
    if (ch) childrenByParent.set(parentId, ch.filter((id) => id !== childId))
    const ps = parentsByNode.get(childId)
    if (ps) {
      const nextPs = ps.filter((id) => id !== parentId)
      if (nextPs.length === 0) parentsByNode.delete(childId)
      else parentsByNode.set(childId, nextPs)
    }
    const mp = mergeParentsByNode.get(childId)
    if (mp) {
      const nextMp = mp.filter((id) => id !== parentId)
      if (nextMp.length < 2) mergeParentsByNode.delete(childId)
      else mergeParentsByNode.set(childId, nextMp)
    }
    if (!cycleBrokenSet.has(childId)) {
      cycleBrokenSet.add(childId)
      cycleBroken.push(childId)
    }
  }
  const dfsBreakCycles = (startId) => {
    const stack = [{ id: startId, idx: 0 }]
    color.set(startId, 1)
    while (stack.length > 0) {
      const frame = stack[stack.length - 1]
      const children = childrenByParent.get(frame.id) || []
      if (frame.idx >= children.length) {
        color.set(frame.id, 2)
        stack.pop()
        continue
      }
      const childId = children[frame.idx]
      const childColor = color.get(childId) || 0
      if (childColor === 1) {
        // Back-edge to an active ancestor: remove `(frame.id -> childId)` without advancing idx
        // because `childrenByParent.get(frame.id)` just shrank.
        breakEdge(frame.id, childId)
        continue
      }
      frame.idx += 1
      if (childColor === 0) {
        color.set(childId, 1)
        stack.push({ id: childId, idx: 0 })
      }
    }
  }

  for (const root of roots) {
    if ((color.get(root.id) || 0) === 0) dfsBreakCycles(root.id)
  }
  for (const node of all) {
    if ((color.get(node.id) || 0) === 0 && !rootIds.has(node.id)) {
      // Unreachable cycle component: promote this node to a root, detach its parents, then DFS.
      for (const parentId of (parentsByNode.get(node.id) || []).slice()) {
        breakEdge(parentId, node.id)
      }
      parentsByNode.delete(node.id)
      mergeParentsByNode.delete(node.id)
      if (!cycleBrokenSet.has(node.id)) {
        cycleBrokenSet.add(node.id)
        cycleBroken.push(node.id)
      }
      rootIds.add(node.id)
      roots.push(node)
      dfsBreakCycles(node.id)
    }
  }
  roots.sort(compareNode)

  return {
    nodesById,
    roots,
    childrenByParent,
    parentsByNode,
    mergeParentsByNode,
    backlinksByNode,
    prunedIds,
    cycleBroken,
  }
}

/**
 * Reader Mode omits bodies of pruned nodes but keeps them as stubs and never drops their children.
 */
export function readerNodeBody(node, state, prunedIds) {
  const pruned = prunedIds instanceof Set
    ? prunedIds.has(node.id)
    : isPrunedNode(node, state?.arrows || [])
  if (pruned) return ''
  return typeof node.content === 'string' ? node.content : ''
}

/**
 * A compact label for the live scratchpad state. The UI never lets a settled node's content be
 * silently overwritten: a live block is shown as a draft badge until an explicit settle.
 */
export function liveDraftBlocks(state) {
  const normalized = state && Array.isArray(state.nodes) ? state : normalizeFieldState(state)
  const known = new Set(normalized.nodes.map((node) => node.id))
  return normalized.live_projections.filter((row) => known.has(row.doc_id)).map((row) => ({
    doc_id: row.doc_id,
    block_id: row.block_id,
    kind: row.kind,
    content: row.content,
    head_hash: row.head_hash,
    updated_at: row.updated_at,
  }))
}

/** The block id the v8 Field composer writes its draft to under a node. */
export const COMPOSER_DRAFT_BLOCK = 'draft'

/**
 * Index the live drafts by their document node, newest first, so each node card can show the
 * drafts attached to it. Keys are node ids present in the field state.
 * @returns {Map<string, object[]>}
 */
export function draftsByDocument(state) {
  const groups = new Map()
  for (const draft of liveDraftBlocks(state)) {
    let list = groups.get(draft.doc_id)
    if (!list) { list = []; groups.set(draft.doc_id, list) }
    list.push(draft)
  }
  for (const list of groups.values()) {
    list.sort((a, b) => (Number(b.updated_at) || 0) - (Number(a.updated_at) || 0)
      || String(a.block_id).localeCompare(String(b.block_id)))
  }
  return groups
}

/**
 * Return ordered `live_projections` blocks for a specific document in reading order (`ordinal` ascending).
 */
export function orderedDocProjections(state, docId) {
  if (!state || typeof docId !== 'string' || !docId) return []
  const rows = Array.isArray(state.live_projections) ? state.live_projections : []
  return rows
    .filter((row) => row && typeof row === 'object' && row.doc_id === docId && typeof row.block_id === 'string')
    .map((row, index) => ({
      doc_id: row.doc_id,
      block_id: row.block_id,
      ordinal: Number.isFinite(Number(row.ordinal)) ? Number(row.ordinal) : index,
      kind: typeof row.kind === 'string' && row.kind ? row.kind : 'paragraph',
      content: typeof row.content === 'string' ? row.content : '',
      head_hash: typeof row.head_hash === 'string' ? row.head_hash : '',
      updated_at: Number.isFinite(Number(row.updated_at)) ? Number(row.updated_at) : 0,
    }))
    .sort((a, b) => a.ordinal - b.ordinal || a.block_id.localeCompare(b.block_id))
}

/**
 * Reconstruct full Markdown body from ordered `live_projections` blocks (or fall back to `node.content`).
 */
export function composeEssayMarkdown(docNode, projections) {
  const list = Array.isArray(projections) ? projections : []
  if (list.length > 0) {
    return list.map((block) => {
      const raw = typeof block.content === 'string' ? block.content : ''
      if (block.kind === 'heading' && raw.trim() !== '' && !/^\s{0,3}#{1,6}\s/.test(raw)) {
        return `# ${raw.trim()}`
      }
      return raw
    }).join('\n\n')
  }
  return docNode && typeof docNode.content === 'string' ? docNode.content : ''
}

/**
 * Open `proposed` margin cards targeting `docId`.
 */
export function proposedMarginCardsForDoc(state, docId) {
  if (!state || typeof docId !== 'string' || !docId) return []
  const cards = Array.isArray(state.margin_cards) ? state.margin_cards : []
  return cards
    .filter((card) => card && card.node_id === docId && (card.status || 'proposed') === 'proposed')
    .slice()
    .sort((a, b) => (Number(a.created_at) || 0) - (Number(b.created_at) || 0)
      || String(a.card_id).localeCompare(String(b.card_id)))
}

/* --------------------- Unified Paragraph-Anchored Margin Attachments */

export const MARGIN_ATTACHMENT_TYPES = Object.freeze({
  AI: 'AI',
  CROSSOVER: 'CROSSOVER',
  SELF_ECHO: 'SELF_ECHO',
})

const MARGIN_STOPWORDS = new Set([
  'about', 'after', 'again', 'against', 'always', 'among', 'around', 'because', 'before',
  'being', 'between', 'could', 'every', 'first', 'found', 'great', 'having', 'house',
  'however', 'into', 'large', 'might', 'never', 'other', 'place', 'point', 'right',
  'should', 'since', 'small', 'still', 'study', 'their', 'there', 'these', 'thing',
  'think', 'those', 'though', 'three', 'through', 'under', 'until', 'using', 'where',
  'which', 'while', 'without', 'world', 'would', 'write', 'writing', 'years',
])

const NEGATION_POLARITY_RE = /\b(not|never|cannot|can't|won't|don't|doesn't|isn't|aren't|fails?|rejects?|against|instead of|rather than|myth|false|wrong|illusory|impossible|opposes?)\b/i

export function sanitizePeerHandle(rawLabel, fallback = 'peer') {
  const clean = String(rawLabel ?? '')
    .trim()
    .replace(/^@+/, '')
    .replace(/[^a-zA-Z0-9._-]/g, '_')
    .slice(0, 40)
  return clean || fallback
}

/**
 * Unambiguous textual provenance badge shared across Margin Rail and Thread AI surfaces:
 * `[peer: @name]`, `[your canon]`, or `[bot: model]`.
 */
export function formatProvenanceBadge({
  trust = null,
  authorRole = 'human',
  peerLabel = null,
  model = null,
} = {}) {
  if (trust === 'untrusted_peer') {
    return `[peer: @${sanitizePeerHandle(peerLabel)}]`
  }
  const role = String(authorRole || 'human').toLowerCase()
  if (role === 'bot' || role === 'proxy_sim') {
    const cleanModel = String(model || '').trim().replace(/[\r\n\[\]]+/g, '') || 'model'
    return `[bot: ${cleanModel}]`
  }
  if (role === 'human_accepted_ai') {
    const cleanModel = String(model || '').trim().replace(/[\r\n\[\]]+/g, '') || 'composition'
    return `[bot: ${cleanModel}]`
  }
  return '[your canon]'
}

/**
 * Strictly verify that `quote` is an exact verbatim substring of `sourceContent`
 * (normalizing only CRLF -> LF line endings).
 */
export function verifyPeerQuoteSubstring(quote, sourceContent) {
  const src = String(sourceContent ?? '').replace(/\r\n?/g, '\n')
  const q = String(quote ?? '').replace(/\r\n?/g, '\n').trim()
  if (!q || !src) return { verified: false, quote: '' }
  return { verified: src.includes(q), quote: q }
}

/**
 * Extract an exact contiguous verbatim substring of `sourceContent` (never inserting
 * synthetic ellipses inside the quote, so `verifyPeerQuoteSubstring` always passes).
 */
export function extractVerbatimExcerpt(sourceContent, maxChars = 220) {
  const src = String(sourceContent ?? '').replace(/\r\n?/g, '\n').trim()
  if (!src) return ''
  if (src.length <= maxChars) return src
  const windowStr = src.slice(0, maxChars)
  const sentEnd = Math.max(
    windowStr.lastIndexOf('. '),
    windowStr.lastIndexOf('! '),
    windowStr.lastIndexOf('? '),
    windowStr.lastIndexOf('\n'),
  )
  if (sentEnd >= Math.floor(maxChars * 0.45)) {
    return src.slice(0, sentEnd + 1).trim()
  }
  const spaceIdx = windowStr.lastIndexOf(' ')
  if (spaceIdx >= Math.floor(maxChars * 0.5)) {
    return src.slice(0, spaceIdx).trim()
  }
  return windowStr.trim()
}

function normalizeMarginMeme(raw) {
  return String(raw ?? '')
    .trim()
    .replace(/^#+/, '')
    .replace(/_/g, ' ')
    .replace(/\s+/g, ' ')
    .toLowerCase()
}

function extractSubstantiveTokens(text) {
  const matches = String(text ?? '').toLowerCase().match(/[a-z][a-z0-9'-]{3,}/g) || []
  const out = new Set()
  for (const tok of matches) {
    const clean = tok.replace(/^'+|'+$/g, '')
    if (clean.length >= 5 && !MARGIN_STOPWORDS.has(clean)) {
      out.add(clean)
    }
  }
  return out
}

function extractInlineBlockMemes(text) {
  const found = new Set()
  const raw = String(text ?? '')
  for (const m of raw.matchAll(/(?:^|[\s(])#([a-zA-Z][a-zA-Z0-9_-]{1,40})/g)) {
    const norm = normalizeMarginMeme(m[1])
    if (norm) found.add(norm)
  }
  for (const m of raw.matchAll(/\[\[([^\]\n]{2,56})\]\]/g)) {
    const norm = normalizeMarginMeme(m[1])
    if (norm) found.add(norm)
  }
  return found
}

function isLocusInhibited(inhibitedSet, keys) {
  if (!inhibitedSet || typeof inhibitedSet.has !== 'function' || inhibitedSet.size === 0) return false
  for (const k of keys) {
    if (k && inhibitedSet.has(k)) return true
  }
  return false
}

/**
 * Build unified paragraph-anchored (`block_id`) Margin Attachments combining:
 * - `AI`: open `margin_card_proposals` (`COMMENT` / `INLINE_EDIT`)
 * - `CROSSOVER`: verified peer shards (`trust="untrusted_peer"`) typed as `homology` (`≈`) or
 *   `fault_line` (`⚡`) with substring-verified verbatim quotes and `[peer: @label]` badges
 * - `SELF_ECHO`: the user's own superseded prior drafts or deleted `ghost_hits` / cuts touching
 *   the same `#meme` or block locus
 */
export function buildParagraphMarginAttachments({
  docId = '',
  blocks = [],
  state = null,
  peerSlices = [],
  superpositions = {},
  ghostModel = null,
  inhibitedLoci = null,
  activeMemes = [],
} = {}) {
  const inhibited = inhibitedLoci instanceof Set
    ? inhibitedLoci
    : new Set(Array.isArray(inhibitedLoci) ? inhibitedLoci : [])

  const normalizedBlocks = (Array.isArray(blocks) ? blocks : [])
    .filter((b) => b && typeof b.block_id === 'string')
    .map((b, idx) => ({
      block_id: b.block_id,
      ordinal: Number.isFinite(Number(b.ordinal)) ? Number(b.ordinal) : idx,
      kind: b.kind || 'paragraph',
      content: String(b.content ?? ''),
    }))

  const byBlock = new Map()
  for (const b of normalizedBlocks) byBlock.set(b.block_id, [])
  const fallbackBlockId = normalizedBlocks[0]?.block_id || 'b_0'

  const pushAttachment = (att) => {
    const bid = byBlock.has(att.block_id) ? att.block_id : fallbackBlockId
    const entry = { ...att, block_id: bid }
    let list = byBlock.get(bid)
    if (!list) {
      list = []
      byBlock.set(bid, list)
    }
    list.push(entry)
  }

  // 1. AI Margin Cards (`margin_card_proposals`)
  const openCards = state && docId ? proposedMarginCardsForDoc(state, docId) : []
  for (const card of openCards) {
    const modelLabel = card.model || card.kind || 'active'
    pushAttachment({
      id: `ai:${card.card_id}`,
      type: MARGIN_ATTACHMENT_TYPES.AI,
      subtype: card.action || 'COMMENT',
      glyph: card.action === 'INLINE_EDIT' ? '✎' : '✦',
      block_id: card.target_block_id || fallbackBlockId,
      locus_key: `${card.target_block_id || fallbackBlockId}::ai:${card.card_id}`,
      memes: [],
      provenance_badge: formatProvenanceBadge({ authorRole: 'bot', model: modelLabel }),
      card,
    })
  }

  // Prepare per-block `#meme` & domain-token index
  const essayMemeLabels = (Array.isArray(activeMemes) ? activeMemes : [])
    .map((m) => normalizeMarginMeme(typeof m === 'string' ? m : m?.label))
    .filter(Boolean)
  const blockProfiles = normalizedBlocks.map((b) => {
    const lower = b.content.toLowerCase()
    const inlineMemes = extractInlineBlockMemes(b.content)
    const matchedEssayMemes = new Set(inlineMemes)
    const tokens = extractSubstantiveTokens(b.content)
    for (const label of essayMemeLabels) {
      if (lower.includes(label)) {
        matchedEssayMemes.add(label)
      } else {
        const labelTokens = label.split(/\s+/).filter((t) => t.length >= 4)
        if (labelTokens.length > 0 && labelTokens.some((t) => tokens.has(t))) {
          matchedEssayMemes.add(label)
        }
      }
    }
    return {
      block: b,
      lower,
      memes: matchedEssayMemes,
      tokens,
      hasNegation: NEGATION_POLARITY_RE.test(b.content),
    }
  })

  // 2. CROSSOVER attachments from verified loaded `peerSlices` (`trust="untrusted_peer"`)
  const slicesList = Array.isArray(peerSlices) ? peerSlices : []
  for (const slice of slicesList) {
    if (!slice || typeof slice.slice_id !== 'string') continue
    if (slice.trust && slice.trust !== 'untrusted_peer') continue
    const sliceId = slice.slice_id
    const peerLabel = sanitizePeerHandle(slice.label || sliceId)
    const peerPubkey = typeof slice.peer_pubkey === 'string' ? slice.peer_pubkey : ''
    const sup = superpositions && typeof superpositions === 'object' ? superpositions[sliceId] : null
    const faultLineMemes = new Set(
      (sup?.cross_slice_diff?.fault_lines || [])
        .map((f) => normalizeMarginMeme(f))
        .filter(Boolean),
    )
    const constructiveMemes = new Set(
      (sup?.cross_slice_diff?.constructive_memes || [])
        .map((m) => normalizeMarginMeme(m))
        .filter(Boolean),
    )
    const peerArrows = Array.isArray(slice.arrows) ? slice.arrows : []
    const contestedPeerNodeIds = new Set()
    for (const a of peerArrows) {
      if (!a) continue
      if (a.type === 'contradicts' || a.type === 'rejects') {
        if (a.source_id) contestedPeerNodeIds.add(a.source_id)
        if (a.target_id) contestedPeerNodeIds.add(a.target_id)
      }
    }
    const peerNodes = (Array.isArray(slice.nodes) ? slice.nodes : []).filter(
      (n) => n && typeof n.id === 'string' && n.kind !== 'meme' && typeof n.content === 'string' && n.content.trim().length >= 12,
    )

    for (const prof of blockProfiles) {
      if (prof.block.content.trim().length < 10) continue
      const candidates = []
      for (const pNode of peerNodes) {
        const pMemes = new Set([
          ...(Array.isArray(pNode.memes) ? pNode.memes.map(normalizeMarginMeme).filter(Boolean) : []),
          ...extractInlineBlockMemes(pNode.content),
        ])
        for (const sm of Array.isArray(slice.memes) ? slice.memes : []) {
          const norm = normalizeMarginMeme(sm)
          if (norm && pNode.content.toLowerCase().includes(norm)) pMemes.add(norm)
        }
        const sharedMemes = []
        for (const m of prof.memes) {
          if (pMemes.has(m)) sharedMemes.push(m)
        }
        // Also match if block contains a superposition constructive/fault-line meme present on the peer node
        for (const m of pMemes) {
          if (
            !sharedMemes.includes(m)
            && (faultLineMemes.has(m) || constructiveMemes.has(m))
            && (prof.lower.includes(m) || essayMemeLabels.includes(m))
          ) {
            sharedMemes.push(m)
          }
        }
        const pTokens = extractSubstantiveTokens(pNode.content)
        const sharedTokens = []
        for (const tok of prof.tokens) {
          if (pTokens.has(tok)) sharedTokens.push(tok)
        }
        const score = sharedMemes.length * 4 + sharedTokens.length
        if (sharedMemes.length === 0 && sharedTokens.length < 2) continue

        const locusKeys = [
          `block:${prof.block.block_id}`,
          `peer:${pNode.id}`,
          `${prof.block.block_id}::peer:${pNode.id}`,
          ...sharedMemes.flatMap((m) => [`meme:${m}`, `${prof.block.block_id}::${m}`]),
        ]
        if (isLocusInhibited(inhibited, locusKeys)) continue

        const isFaultLine = sharedMemes.some((m) => faultLineMemes.has(m))
          || contestedPeerNodeIds.has(pNode.id)
          || (prof.hasNegation !== NEGATION_POLARITY_RE.test(pNode.content) && score >= 3)

        const quote = extractVerbatimExcerpt(pNode.content, 240)
        if (!verifyPeerQuoteSubstring(quote, pNode.content).verified) continue

        candidates.push({
          score: score + (isFaultLine ? 1.5 : 0),
          attachment: {
            id: `xover:${prof.block.block_id}:${sliceId}:${pNode.id}`,
            type: MARGIN_ATTACHMENT_TYPES.CROSSOVER,
            subtype: isFaultLine ? 'fault_line' : 'homology',
            glyph: isFaultLine ? '⚡' : '≈',
            block_id: prof.block.block_id,
            locus_key: sharedMemes[0] ? `${prof.block.block_id}::${sharedMemes[0]}` : `${prof.block.block_id}::peer:${pNode.id}`,
            memes: sharedMemes.slice(0, 4),
            matched_terms: sharedTokens.slice(0, 4),
            provenance_badge: formatProvenanceBadge({ trust: 'untrusted_peer', peerLabel }),
            slice_id: sliceId,
            peer_label: peerLabel,
            peer_pubkey: pNode.author_pubkey || peerPubkey,
            peer_node_id: pNode.id,
            peer_quote: quote,
            peer_source_content: pNode.content,
            peer_trust: 'untrusted_peer',
            reason: isFaultLine
              ? `Fault line with @${peerLabel}${sharedMemes[0] ? ` on #${sharedMemes[0]}` : ''}`
              : `Homology with @${peerLabel}${sharedMemes[0] ? ` on #${sharedMemes[0]}` : ''}`,
          },
        })
      }
      candidates.sort((a, b) => b.score - a.score || a.attachment.id.localeCompare(b.attachment.id))
      for (const top of candidates.slice(0, 2)) {
        pushAttachment(top.attachment)
      }
    }
  }

  // 3. SELF_ECHO / GHOST attachments (superseded prior drafts + negative-space cuts / ghost_hits)
  const nodes = Array.isArray(state?.nodes) ? state.nodes : []
  const arrows = Array.isArray(state?.arrows) ? state.arrows : []
  const nodesById = new Map(nodes.map((n) => [n.id, n]))
  const supersededIds = new Set()
  const ghostMemesCount = new Map()
  for (const a of arrows) {
    if (!a || a.status === 'pruned') continue
    if (a.role === 'associative' && a.type === 'supersedes' && a.target_id) {
      supersededIds.add(a.target_id)
    }
    if (a.role === 'associative' && a.type === 'tagged_with' && (Number(a.ghost_hits) || 0) > 0) {
      const target = nodesById.get(a.target_id)
      if (target?.kind === 'meme') {
        const lbl = normalizeMarginMeme(target.content)
        if (lbl) ghostMemesCount.set(lbl, (ghostMemesCount.get(lbl) || 0) + Number(a.ghost_hits))
      }
    }
  }

  const seenEchoText = new Set()
  const docOwnedNodeIds = new Set()
  if (docId) docOwnedNodeIds.add(docId)
  for (const n of nodes) {
    if (n && typeof n.id === 'string' && docId && n.parent_id === docId) {
      docOwnedNodeIds.add(n.id)
    }
  }
  const isNodeSuppressed = (n) => {
    if (!n || typeof n !== 'object') return true
    if (n.visibility === 'vault_only') return true
    const local = parseLocalMeta(n)
    return local.ui_state === 'pruned' || local.shredded === true || local.off_the_record === true
  }
  // 3a. Superseded prior canon blocks / drafts (never pull shredded, pruned, or vault_only drafts)
  const priorBlocks = nodes.filter((n) => {
    if (!n || typeof n.id !== 'string' || n.kind === 'meme' || n.kind === 'tool_run') return false
    if (n.id === docId) return false
    if (isNodeSuppressed(n)) return false
    const content = String(n.content ?? '').trim()
    if (content.length < 12) return false
    if (supersededIds.has(n.id)) return true
    if (n.parent_id === docId && n.kind === 'block') return true
    return false
  })

  for (const prior of priorBlocks) {
    const priorMeta = parseNodeMeta(prior)
    const priorBlockHint = priorMeta?.settled_from?.block_id || priorMeta?.block_id || null
    const priorTokens = extractSubstantiveTokens(prior.content)
    const priorMemes = extractInlineBlockMemes(prior.content)
    for (const a of arrows) {
      if (a && a.source_id === prior.id && a.type === 'tagged_with') {
        const m = nodesById.get(a.target_id)
        if (m?.kind === 'meme') priorMemes.add(normalizeMarginMeme(m.content))
      }
    }
    let bestProfile = null
    let bestScore = 0
    for (const prof of blockProfiles) {
      if (prof.block.content.trim() === prior.content.trim()) continue
      let score = 0
      if (priorBlockHint && prof.block.block_id === priorBlockHint) score += 6
      for (const m of prof.memes) {
        if (priorMemes.has(m)) score += 4
      }
      for (const tok of prof.tokens) {
        if (priorTokens.has(tok)) score += 1
      }
      if (score > bestScore && score >= 2) {
        bestScore = score
        bestProfile = prof
      }
    }
    if (!bestProfile) continue
    const sharedMemes = [...bestProfile.memes].filter((m) => priorMemes.has(m))
    const keyText = `${bestProfile.block.block_id}:${prior.content.trim().toLowerCase()}`
    if (seenEchoText.has(keyText)) continue
    const locusKeys = [
      `block:${bestProfile.block.block_id}`,
      `echo:${prior.id}`,
      `${bestProfile.block.block_id}::echo:${prior.id}`,
      ...sharedMemes.flatMap((m) => [`meme:${m}`, `${bestProfile.block.block_id}::${m}`]),
    ]
    if (isLocusInhibited(inhibited, locusKeys)) continue
    seenEchoText.add(keyText)

    const quote = extractVerbatimExcerpt(prior.content, 220)
    const isSuperseded = supersededIds.has(prior.id)
    pushAttachment({
      id: `echo:${bestProfile.block.block_id}:${prior.id}`,
      type: MARGIN_ATTACHMENT_TYPES.SELF_ECHO,
      subtype: isSuperseded ? 'superseded_draft' : 'prior_edition',
      glyph: '↺',
      block_id: bestProfile.block.block_id,
      locus_key: sharedMemes[0] ? `${bestProfile.block.block_id}::${sharedMemes[0]}` : `${bestProfile.block.block_id}::echo:${prior.id}`,
      memes: sharedMemes.slice(0, 4),
      provenance_badge: formatProvenanceBadge({ authorRole: prior.author_role || 'human' }),
      echo_node_id: prior.id,
      echo_text: quote,
      echo_source: isSuperseded
        ? 'Superseded prior draft'
        : (priorMeta?.settled_from?.edition ? `Edition ${priorMeta.settled_from.edition} block` : 'Prior canon block'),
      ghost_hits: 0,
    })
  }

  // 3b. Negative-space cuts / `ghost_hits` strictly scoped to `docId` (never leak cuts from other drafts!)
  const docScopedDpoPairs = (Array.isArray(state?.dpo_pairs) ? state.dpo_pairs : []).filter((p) => {
    if (!p || typeof p.rejected_text !== 'string' || p.rejected_text.trim().length < 10) return false
    if (!docId) return true
    if (typeof p.meme_or_node_id === 'string' && docOwnedNodeIds.has(p.meme_or_node_id)) return true
    if (typeof p.prompt_context === 'string' && p.prompt_context.includes(docId)) return true
    return false
  })
  const rawCuts = [
    ...(Array.isArray(ghostModel?.cuts) ? ghostModel.cuts : []),
    ...docScopedDpoPairs.map((p) => ({
      text: p.rejected_text.trim(),
      source: p.signal_source || 'dpo_pair',
      detail: p.signal_source || 'cut',
    })),
  ]
  for (let i = 0; i < rawCuts.length; i += 1) {
    const cut = rawCuts[i]
    const cutText = String(cut?.text ?? '').trim()
    if (cutText.length < 10) continue
    const cutTokens = extractSubstantiveTokens(cutText)
    const cutMemes = extractInlineBlockMemes(cutText)
    let bestProfile = null
    let bestScore = 0
    for (const prof of blockProfiles) {
      if (prof.block.content.includes(cutText)) continue
      let score = 0
      for (const m of prof.memes) {
        if (cutMemes.has(m) || cutText.toLowerCase().includes(m)) score += 4
        if (ghostMemesCount.has(m)) score += 2
      }
      for (const tok of prof.tokens) {
        if (cutTokens.has(tok)) score += 1
      }
      if (score > bestScore && score >= 2) {
        bestScore = score
        bestProfile = prof
      }
    }
    if (!bestProfile && blockProfiles.length > 0 && cut?.source === 'crdt_cut') {
      bestProfile = blockProfiles[blockProfiles.length - 1]
    }
    if (!bestProfile) continue
    const keyText = `${bestProfile.block.block_id}:${cutText.toLowerCase()}`
    if (seenEchoText.has(keyText)) continue
    const matchedGhostMemes = [...bestProfile.memes].filter(
      (m) => cutMemes.has(m) || cutText.toLowerCase().includes(m) || ghostMemesCount.has(m),
    )
    const locusKeys = [
      `block:${bestProfile.block.block_id}`,
      `${bestProfile.block.block_id}::ghost:${i}`,
      ...matchedGhostMemes.flatMap((m) => [`meme:${m}`, `${bestProfile.block.block_id}::${m}`]),
    ]
    if (isLocusInhibited(inhibited, locusKeys)) continue
    seenEchoText.add(keyText)

    const ghostHitTotal = matchedGhostMemes.reduce((acc, m) => acc + (ghostMemesCount.get(m) || 1), 0) || 1
    pushAttachment({
      id: `ghost:${bestProfile.block.block_id}:${i}:${cutText.slice(0, 16)}`,
      type: MARGIN_ATTACHMENT_TYPES.SELF_ECHO,
      subtype: 'ghost_cut',
      glyph: '👻',
      block_id: bestProfile.block.block_id,
      locus_key: matchedGhostMemes[0] ? `${bestProfile.block.block_id}::${matchedGhostMemes[0]}` : `${bestProfile.block.block_id}::ghost:${i}`,
      memes: matchedGhostMemes.slice(0, 4),
      provenance_badge: '[your canon]',
      echo_node_id: null,
      echo_text: extractVerbatimExcerpt(cutText, 220),
      echo_source: `Ghost cut (${cut.detail || cut.source || 'negative space'})`,
      ghost_hits: ghostHitTotal,
    })
  }

  // Build per-block gutter pill summaries
  const all = []
  const pillSummaryByBlock = new Map()
  for (const [bid, list] of byBlock.entries()) {
    let foils = 0
    let homologies = 0
    let echoes = 0
    let ai = 0
    for (const item of list) {
      all.push(item)
      if (item.type === MARGIN_ATTACHMENT_TYPES.AI) ai += 1
      else if (item.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER) {
        if (item.subtype === 'fault_line') foils += 1
        else homologies += 1
      } else if (item.type === MARGIN_ATTACHMENT_TYPES.SELF_ECHO) {
        echoes += 1
      }
    }
    const parts = []
    if (foils > 0) parts.push(`⚡ ${foils} foil${foils === 1 ? '' : 's'}`)
    if (homologies > 0) parts.push(`≈ ${homologies}`)
    if (echoes > 0) parts.push(`👻 ${echoes}`)
    pillSummaryByBlock.set(bid, {
      foils,
      homologies,
      echoes,
      ai,
      quietCount: foils + homologies + echoes,
      pillLabel: parts.join(' · '),
    })
  }

  return { byBlock, all, pillSummaryByBlock }
}
