// Pure v8 Field view model for the DSH thread head.
//
// v8 stores immutable content nodes, weighted arrows and a mutable live-projection scratchpad.
// This module turns the daemon's `field_state` payload into the Reddit-shaped tree the UI needs:
// child branches, multi-parent merge pills, pruned stubs, associative backlink flairs and Reader
// Mode eligibility. It has no DOM, network or React dependency and is covered by Vitest.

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
  if (typeof raw !== 'string' || !raw) return {}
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
  const local = parseLocalMeta(node)
  if (local.board === 'dsh') return true
  const meta = parseNodeMeta(node)
  if (meta.board === 'dsh') return true
  if (node.kind === 'turn_user' || node.kind === 'turn_assistant') {
    if (meta.dsh) return true
    if (typeof meta.source_ref === 'string' && meta.source_ref.startsWith('dsh:')) return true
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
  let dshCount = 0
  let burstCount = 0
  const keptNodes = []
  for (const node of normalized.nodes) {
    if (isDshTurnNode(node)) {
      dshCount += 1
      if (showDshTurns) keptNodes.push(node)
    } else if (isBurstSnapshotNode(node)) {
      burstCount += 1
      if (showBursts) keptNodes.push(node)
    } else {
      keptNodes.push(node)
    }
  }
  if ((showDshTurns || dshCount === 0) && (showBursts || burstCount === 0)) {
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
  return {
    author_pubkey: typeof value.author_pubkey === 'string' ? value.author_pubkey : null,
    schema_version: Number.isFinite(Number(value.schema_version)) ? Number(value.schema_version) : 8,
    active_profile: activeProfile,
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

  for (const node of normalized.nodes) {
    if (node.parent_id) addParent(node.id, node.parent_id)
    if (isPrunedNode(node, normalized.arrows)) prunedIds.add(node.id)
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
  // Nodes only reachable inside a causal cycle must remain visible rather than disappearing.
  const visited = new Set()
  const visit = (id) => {
    if (visited.has(id)) return
    visited.add(id)
    for (const child of childrenByParent.get(id) || []) visit(child)
  }
  for (const root of roots) visit(root.id)
  for (const node of all) {
    if (!visited.has(node.id) && !rootIds.has(node.id)) {
      // Break the render cycle at this node: make it a root and detach it from every parent.
      // Some causal relation is necessarily lost in a cyclic input; the UI still shows every node.
      for (const parentId of parentsByNode.get(node.id) || []) {
        const children = childrenByParent.get(parentId)
        if (children) childrenByParent.set(parentId, children.filter((child) => child !== node.id))
      }
      parentsByNode.delete(node.id)
      mergeParentsByNode.delete(node.id)
      cycleBroken.push(node.id)
      roots.push(node)
      visit(node.id)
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
