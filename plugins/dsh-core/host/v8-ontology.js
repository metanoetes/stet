// Stet v8 Ontological Graph Compiler, PPR Field Collision Loop, `stet_field` native DSH tool,
// and Stet-backed Meme Tag Bridge (`host/v8-ontology.js`).
//
// Connects DSH chat turns (`import_dsh_turn`), Composition commits (`settle_edition`), and
// high-friction writing bursts (`ingest_v8_pulse` -> `v8_bursts`) into `stet-vaultd`'s v8
// ontological graph (`meme` hubs, `trace_gloss` nodes, and `associative` arrows), and surfaces
// cross-text Personalized PageRank (`walk_arrows`) collisions back to both the agent and GUI.

import { callActiveModel, resolveRoleRoute } from './active-llm.js'

export const STET_FIELD_TOOL_NAME = 'stet_field'
export const STET_COLLISIONS_PROMPT_NAME = 'stet:collisions'
export const STET_COLLISIONS_PROMPT_ORDER = 760

const COMPILER_TIMEOUT_MS = 20_000
const COMPILER_MAX_TOKENS = 600
const MAX_MEMES_PER_ITEM = 3
const MAX_RELATIONS_PER_ITEM = 3
const MAX_COLLISIONS_IN_CONTEXT = 3

const ALLOWED_RELATION_TYPES = new Set([
  'supports',
  'contradicts',
  'synthesizes',
  'abstracts',
  'supersedes',
  'aliases',
])

const ALLOWED_GLOSS_KINDS = new Set([
  'tone_shift',
  'abandoned_branch',
  'structural_cut',
  'refinement',
])

// Meta-conversation filler labels that must never enter the Stet ontology as `meme` hubs.
const BLOCKED_META_MEMES = new Set([
  'assistant',
  'chat',
  'chat turn',
  'code',
  'composition',
  'conversation',
  'draft',
  'edit',
  'essay',
  'file',
  'help',
  'markdown',
  'message',
  'paragraph',
  'prompt',
  'question',
  'reply',
  'request',
  'response',
  'rewrite',
  'stet',
  'summary',
  'tag',
  'tags',
  'text',
  'text edit',
  'turn',
  'typo',
  'update',
  'user',
  'user prompt',
  'user request',
  'writing',
])

const TRIVIAL_PROMPT_RE = /^(ok|okay|yes|yep|no|nope|thanks|thank you|thx|proceed|continue|done|got it|cool|nice|great|sure|lgtm)[.!?\s]*$/i

function parseJsonObject(raw) {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw
  if (typeof raw !== 'string' || !raw.trim()) return {}
  try {
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {}
  } catch {
    return {}
  }
}

export function normalizeMemeLabel(raw) {
  if (typeof raw !== 'string') return ''
  let collapsed = raw
    .normalize('NFKC')
    .trim()
    .replace(/^#+\s*/, '')
    .replace(/_/g, ' ')
    .replace(/\s+/g, ' ')
    .replace(/^[,.;:!?'"`\\]+|[,.;:!?'"`\\]+$/g, '')
    .trim()
    .toLowerCase()
  while (true) {
    const wrappedParens = collapsed.startsWith('(')
      && collapsed.endsWith(')')
      && (collapsed.match(/\(/g) || []).length === 1
      && (collapsed.match(/\)/g) || []).length === 1
    const wrappedBrackets = collapsed.startsWith('[')
      && collapsed.endsWith(']')
      && (collapsed.match(/\[/g) || []).length === 1
      && (collapsed.match(/\]/g) || []).length === 1
    if (wrappedParens || wrappedBrackets) {
      collapsed = collapsed.slice(1, -1).trim()
      continue
    }
    const openP = (collapsed.match(/\(/g) || []).length
    const closeP = (collapsed.match(/\)/g) || []).length
    if (collapsed.startsWith('(') && openP > closeP) {
      collapsed = collapsed.replace(/^\(+/, '').trim()
      continue
    }
    if (collapsed.endsWith(')') && closeP > openP) {
      collapsed = collapsed.replace(/\)+$/, '').trim()
      continue
    }
    break
  }
  if (collapsed.length < 2 || collapsed.length > 56) return ''
  if (/^\d+$/.test(collapsed)) return ''
  if (BLOCKED_META_MEMES.has(collapsed)) return ''
  return collapsed
}

function extractReferencedDocIdsFromPrompt(promptText = '') {
  const ids = []
  const seen = new Set()
  const re = /\[stet_ref\s+[^\]]*?\bdoc_id=([^\s\]]+)/g
  let match
  while ((match = re.exec(String(promptText ?? ''))) !== null) {
    const raw = String(match[1] || '').replace(/^"|"$/g, '').trim()
    if (raw && !seen.has(raw)) {
      seen.add(raw)
      ids.push(raw)
    }
  }
  return ids
}

export function isTrivialMechanicalTurn(promptText = '', responseText = '', hasEssayEngagement = false) {
  const p = String(promptText ?? '').trim()
  const r = String(responseText ?? '').trim()
  if (!p && !r) return true
  if (TRIVIAL_PROMPT_RE.test(p)) return true
  if (!hasEssayEngagement && p.length < 18 && r.length < 90) return true
  if (hasEssayEngagement && p.length < 10 && r.length < 40) return true
  // Pure find-and-replace / rename commands ("change all the names Sally to Susan")
  if (
    p.length < 140
    && /\b(change|replace|rename|swap|fix typo)\b/i.test(p)
    && !/\b(why|because|argue|thesis|meaning|concept|tension|philosophy|theory)\b/i.test(p)
    && r.length < 320
  ) {
    return true
  }
  return false
}

function stripJsonFence(text) {
  const trimmed = String(text ?? '').trim()
  const fence = trimmed.match(/^```(?:json)?\s*([\s\S]*?)\s*```$/i)
  return fence ? fence[1].trim() : trimmed
}

export function sanitizeMemeFormula(raw, label = '') {
  if (typeof raw !== 'string') return ''
  const cleaned = raw
    .replace(/[\r\n\t]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (cleaned.length < 6) return ''
  if (label && cleaned.toLowerCase() === String(label).trim().toLowerCase()) return ''
  return cleaned.length <= 200 ? cleaned : cleaned.slice(0, 200).trimEnd()
}

export function parseOntologyCompileJson(rawText, allowedTargetIds = new Set()) {
  const cleaned = stripJsonFence(rawText)
  if (!cleaned) return { action: 'NO_OP' }
  let obj
  try {
    obj = JSON.parse(cleaned)
  } catch {
    const start = cleaned.indexOf('{')
    const end = cleaned.lastIndexOf('}')
    if (start === -1 || end <= start) return { action: 'NO_OP' }
    try {
      obj = JSON.parse(cleaned.slice(start, end + 1))
    } catch {
      return { action: 'NO_OP' }
    }
  }
  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return { action: 'NO_OP' }
  if (obj.action === 'NO_OP') return { action: 'NO_OP' }
  if (obj.action !== 'COMPILE') return { action: 'NO_OP' }

  const parseMemesWithFormulas = (list) => {
    if (!Array.isArray(list)) return { memes: [], formulas: null }
    const memes = []
    const formulas = {}
    let hasFormula = false
    const seen = new Set()
    for (const entry of list) {
      let rawLabel = ''
      let rawFormula = ''
      if (typeof entry === 'string') {
        rawLabel = entry
      } else if (entry && typeof entry === 'object') {
        rawLabel = typeof entry.label === 'string' ? entry.label : (typeof entry.meme === 'string' ? entry.meme : '')
        rawFormula = typeof entry.formula === 'string' ? entry.formula : ''
      }
      const norm = normalizeMemeLabel(rawLabel)
      if (!norm || seen.has(norm)) continue
      seen.add(norm)
      memes.push(norm)
      const cleanForm = sanitizeMemeFormula(rawFormula, norm)
      if (cleanForm) {
        formulas[norm] = cleanForm
        hasFormula = true
      }
      if (memes.length >= MAX_MEMES_PER_ITEM) break
    }
    return { memes, formulas: hasFormula ? formulas : null }
  }

  const sanitizeRelations = (list) => {
    if (!Array.isArray(list)) return []
    const out = []
    const seen = new Set()
    for (const item of list) {
      if (!item || typeof item !== 'object') continue
      const targetId = typeof item.target_id === 'string' ? item.target_id.trim() : ''
      const type = typeof item.type === 'string' ? item.type.trim().toLowerCase() : ''
      const rationale = typeof item.rationale === 'string' ? item.rationale.trim().slice(0, 240) : ''
      if (!targetId || !allowedTargetIds.has(targetId)) continue
      if (!ALLOWED_RELATION_TYPES.has(type)) continue
      if (!rationale) continue
      const key = `${targetId}:${type}`
      if (seen.has(key)) continue
      seen.add(key)
      out.push({ target_id: targetId, type, rationale })
      if (out.length >= MAX_RELATIONS_PER_ITEM) break
    }
    return out
  }

  const sanitizeMemeRelations = (list) => {
    if (!Array.isArray(list)) return []
    const out = []
    const seen = new Set()
    for (const item of list) {
      if (!item || typeof item !== 'object') continue
      const src = normalizeMemeLabel(item.source ?? item.source_meme ?? item.from ?? '')
      const dst = normalizeMemeLabel(item.target ?? item.target_meme ?? item.to ?? '')
      const type = typeof item.type === 'string' ? item.type.trim().toLowerCase() : ''
      const rationale = typeof item.rationale === 'string' ? item.rationale.trim().slice(0, 240) : ''
      if (!src || !dst || src === dst) continue
      if (!ALLOWED_RELATION_TYPES.has(type)) continue
      if (!rationale) continue
      const key = `${src}->${dst}:${type}`
      if (seen.has(key)) continue
      seen.add(key)
      out.push({ source: src, target: dst, type, rationale })
      if (out.length >= 4) break
    }
    return out
  }

  // Multi-block edition response shape
  if (Array.isArray(obj.blocks)) {
    const blocks = []
    for (const entry of obj.blocks) {
      if (!entry || typeof entry !== 'object') continue
      const nodeId = typeof entry.node_id === 'string' ? entry.node_id.trim() : ''
      if (!nodeId) continue
      const { memes, formulas } = parseMemesWithFormulas(entry.memes)
      const relations = sanitizeRelations(entry.relations)
      const memeRelations = sanitizeMemeRelations(entry.meme_relations)
      if (memes.length > 0 || relations.length > 0 || memeRelations.length > 0) {
        blocks.push({
          node_id: nodeId,
          memes,
          relations,
          ...(memeRelations.length > 0 ? { memeRelations } : {}),
          ...(formulas ? { memeFormulas: formulas } : {}),
        })
      }
    }
    return blocks.length > 0 ? { action: 'COMPILE', blocks } : { action: 'NO_OP' }
  }

  const { memes, formulas } = parseMemesWithFormulas(obj.memes)
  const relations = sanitizeRelations(obj.relations)
  const memeRelations = sanitizeMemeRelations(obj.meme_relations)
  if (memes.length === 0 && relations.length === 0 && memeRelations.length === 0) return { action: 'NO_OP' }
  return {
    action: 'COMPILE',
    memes,
    relations,
    ...(memeRelations.length > 0 ? { memeRelations } : {}),
    ...(formulas ? { memeFormulas: formulas } : {}),
  }
}

export function parseBurstGlossJson(rawText) {
  const cleaned = stripJsonFence(rawText)
  if (!cleaned) return { action: 'NO_OP' }
  let obj
  try {
    obj = JSON.parse(cleaned)
  } catch {
    return { action: 'NO_OP' }
  }
  if (!obj || typeof obj !== 'object' || obj.action !== 'GLOSS') return { action: 'NO_OP' }
  const kind = typeof obj.kind === 'string' ? obj.kind.trim() : ''
  const summary = typeof obj.summary === 'string' ? obj.summary.trim().slice(0, 320) : ''
  if (!ALLOWED_GLOSS_KINDS.has(kind) || !summary) return { action: 'NO_OP' }
  const memes = Array.isArray(obj.memes)
    ? [...new Set(obj.memes.map(normalizeMemeLabel).filter(Boolean))].slice(0, 2)
    : []
  return { action: 'GLOSS', kind, summary, memes }
}

function compactSnippet(text, maxChars = 220) {
  const clean = String(text ?? '').replace(/\s+/g, ' ').trim()
  if (clean.length <= maxChars) return clean
  return `${clean.slice(0, maxChars - 1).trimEnd()}…`
}

function nodeSessionId(node) {
  const meta = parseJsonObject(node?.meta_json)
  if (typeof meta?.dsh?.session_id === 'string') return meta.dsh.session_id
  return null
}

function nodeTitleOrLabel(node, nodesById) {
  if (!node) return 'Untitled'
  const meta = parseJsonObject(node.meta_json)
  const local = parseJsonObject(node.local_meta_json)
  if (node.kind === 'turn_user' || node.kind === 'turn_assistant') {
    const turnNum = meta?.dsh?.turn
    return `Chat turn${turnNum !== undefined ? ` #${turnNum}` : ''}`
  }
  if (node.kind === 'trace_gloss') {
    return `Burst gloss (${meta.gloss_kind || 'revision'})`
  }
  if (node.kind === 'block' && node.parent_id && nodesById?.has(node.parent_id)) {
    const parent = nodesById.get(node.parent_id)
    const pLocal = parseJsonObject(parent.local_meta_json)
    return pLocal.title ? `Essay "${pLocal.title}"` : 'Committed essay block'
  }
  if (local.title) return `Composition "${local.title}"`
  if (meta.census_code) return `Census ${meta.census_code}`
  return `${node.kind} node`
}

function unwrapOk(envelope) {
  return envelope && envelope.ok === true ? envelope.value : null
}

function isNodeDirectlyConfidential(node) {
  if (!node || typeof node !== 'object') return false
  if (node.visibility === 'vault_only') return true
  const local = parseJsonObject(node.local_meta_json)
  const meta = parseJsonObject(node.meta_json)
  if (local.off_the_record === true || meta.off_the_record === true) return true
  if (local.shredded === true || meta.shredded === true) return true
  return false
}

function isNodeDirectlyPruned(node) {
  if (!node || typeof node !== 'object') return false
  const local = parseJsonObject(node.local_meta_json)
  const meta = parseJsonObject(node.meta_json)
  return local.ui_state === 'pruned' || meta.ui_state === 'pruned'
}

/**
 * Determine whether `node` must be withheld from remote models & public/agent surfaces:
 * - direct `vault_only`, `off_the_record`, `shredded`, or `ui_state === 'pruned'`
 * - full multi-hop `parent_id` ancestor chain (cycle-safe)
 * - cycle-safe traversal across `causal` and `structural` arrow neighbors (and their ancestors)
 */
export function isNodeVaultOnly(node, nodesById = null, arrows = null) {
  if (!node || typeof node !== 'object') return false
  if (isNodeDirectlyConfidential(node) || isNodeDirectlyPruned(node)) return true

  // Multi-hop `parent_id` ancestor check (cycle-safe) for both confidentiality and pruned state.
  if (nodesById && typeof nodesById.get === 'function') {
    const seenParents = new Set(typeof node.id === 'string' ? [node.id] : [])
    let curParentId = node.parent_id
    while (typeof curParentId === 'string' && curParentId && !seenParents.has(curParentId)) {
      seenParents.add(curParentId)
      const parent = nodesById.get(curParentId)
      if (!parent) break
      if (isNodeDirectlyConfidential(parent) || isNodeDirectlyPruned(parent)) return true
      curParentId = parent.parent_id
    }
  }

  // Cycle-safe BFS across `causal`/`structural` arrow neighbors + upward `parent_id` edges.
  if (typeof node.id === 'string' && Array.isArray(arrows) && arrows.length > 0 && nodesById && typeof nodesById.get === 'function') {
    const adj = new Map()
    const addNeighbor = (u, v) => {
      if (!u || !v || u === v) return
      let list = adj.get(u)
      if (!list) {
        list = []
        adj.set(u, list)
      }
      list.push(v)
    }
    for (const arrow of arrows) {
      if (!arrow || (arrow.role !== 'causal' && arrow.role !== 'structural')) continue
      if (typeof arrow.source_id === 'string' && typeof arrow.target_id === 'string') {
        addNeighbor(arrow.source_id, arrow.target_id)
        addNeighbor(arrow.target_id, arrow.source_id)
      }
    }

    const visited = new Set([node.id])
    const queue = [node.id]
    let head = 0
    while (head < queue.length) {
      const curId = queue[head]
      head += 1
      const curNode = curId === node.id ? node : nodesById.get(curId)
      if (curNode) {
        if (curId !== node.id && isNodeDirectlyConfidential(curNode)) return true
        if (typeof curNode.parent_id === 'string' && curNode.parent_id && !visited.has(curNode.parent_id)) {
          visited.add(curNode.parent_id)
          queue.push(curNode.parent_id)
        }
      }
      const neighbors = adj.get(curId)
      if (neighbors) {
        for (const nextId of neighbors) {
          if (!visited.has(nextId)) {
            visited.add(nextId)
            queue.push(nextId)
          }
        }
      }
    }
  }

  return false
}

function buildOntologyVaultOnlySet(state) {
  const excludedIds = new Set()
  const nodes = Array.isArray(state?.nodes) ? state.nodes : []
  const arrows = Array.isArray(state?.arrows) ? state.arrows : []
  if (nodes.length === 0) return excludedIds

  const childAdj = new Map()
  const linkAdj = new Map()
  const pushEdge = (map, u, v) => {
    if (!u || !v || u === v) return
    let list = map.get(u)
    if (!list) {
      list = []
      map.set(u, list)
    }
    list.push(v)
  }

  const confidentialQueue = []
  const prunedQueue = []
  for (const node of nodes) {
    if (!node || typeof node.id !== 'string') continue
    if (typeof node.parent_id === 'string' && node.parent_id) {
      pushEdge(childAdj, node.parent_id, node.id)
      pushEdge(linkAdj, node.parent_id, node.id)
    }
    if (isNodeDirectlyConfidential(node)) {
      if (!excludedIds.has(node.id)) {
        excludedIds.add(node.id)
        confidentialQueue.push(node.id)
      }
    } else if (isNodeDirectlyPruned(node)) {
      prunedQueue.push(node.id)
    }
  }

  for (const arrow of arrows) {
    if (!arrow || (arrow.role !== 'causal' && arrow.role !== 'structural')) continue
    if (typeof arrow.source_id === 'string' && typeof arrow.target_id === 'string') {
      pushEdge(linkAdj, arrow.source_id, arrow.target_id)
      pushEdge(linkAdj, arrow.target_id, arrow.source_id)
    }
  }

  let head = 0
  while (head < confidentialQueue.length) {
    const cur = confidentialQueue[head]
    head += 1
    const neighbors = linkAdj.get(cur)
    if (!neighbors) continue
    for (const nextId of neighbors) {
      if (!excludedIds.has(nextId)) {
        excludedIds.add(nextId)
        confidentialQueue.push(nextId)
      }
    }
  }

  const prunedSeen = new Set()
  for (const id of prunedQueue) {
    if (!prunedSeen.has(id)) {
      prunedSeen.add(id)
      excludedIds.add(id)
    }
  }
  let pHead = 0
  while (pHead < prunedQueue.length) {
    const cur = prunedQueue[pHead]
    pHead += 1
    const children = childAdj.get(cur)
    if (!children) continue
    for (const childId of children) {
      if (!prunedSeen.has(childId)) {
        prunedSeen.add(childId)
        excludedIds.add(childId)
        prunedQueue.push(childId)
      }
    }
  }

  return excludedIds
}

function buildMemeVisibilityStats(state, vaultOnlyIds) {
  const visibleCounts = new Map()
  const visibleCanonCounts = new Map()
  const vaultOnlySourceCounts = new Map()
  for (const a of state?.arrows || []) {
    if (!a || a.status === 'pruned' || a.valid_until) continue
    if (a.role !== 'associative' || a.type !== 'tagged_with') continue
    if (vaultOnlyIds.has(a.target_id)) continue
    if (vaultOnlyIds.has(a.source_id)) {
      vaultOnlySourceCounts.set(a.target_id, (vaultOnlySourceCounts.get(a.target_id) || 0) + 1)
      continue
    }
    visibleCounts.set(a.target_id, (visibleCounts.get(a.target_id) || 0) + 1)
    if (a.status === 'canon') {
      visibleCanonCounts.set(a.target_id, (visibleCanonCounts.get(a.target_id) || 0) + 1)
    }
  }

  const excludedMemeIds = new Set()
  for (const n of state?.nodes || []) {
    if (!n || n.kind !== 'meme' || typeof n.id !== 'string') continue
    const visibleDeg = visibleCounts.get(n.id) || 0
    const secretDeg = vaultOnlySourceCounts.get(n.id) || 0
    if (vaultOnlyIds.has(n.id) || (secretDeg > 0 && visibleDeg === 0)) {
      excludedMemeIds.add(n.id)
    }
  }
  return { visibleCounts, visibleCanonCounts, excludedMemeIds }
}

/**
 * Pure local 3-way RRF (`search_field`) -> Personalized PageRank (`walk_arrows`) collision pass.
 * Costs zero LLM calls and surfaces genuinely disparate nodes across other chats, essays, & glosses.
 */
async function tryBoundedRpc(hostCall, method, params) {
  try {
    const res = await hostCall(method, params)
    if (res && res.ok === true && res.value && typeof res.value === 'object') {
      return { supported: true, ok: true, value: res.value }
    }
    if (res && res.ok === false && res.error?.code === 'unknown_method') {
      return { supported: false, ok: false, value: null }
    }
    if (!res || (res.ok === true && (res.value === null || res.value === undefined))) {
      return { supported: false, ok: false, value: null }
    }
    return { supported: true, ok: false, value: null }
  } catch {
    return { supported: false, ok: false, value: null }
  }
}

function isEffectiveVaultOnly(nodeId, node, visById, nodesById, arrows) {
  if (visById && Object.prototype.hasOwnProperty.call(visById, nodeId)) {
    if (visById[nodeId] === 'vault_only') return true
  }
  return Boolean(node && isNodeVaultOnly(node, nodesById, arrows))
}

export async function computeFieldCollisions(
  hostCall,
  {
    queryText = '',
    activeDocId = null,
    excludeSessionId = null,
    extraSeedIds = [],
    limit = MAX_COLLISIONS_IN_CONTEXT,
    semanticEmbedder = null,
  } = {},
) {
  if (typeof hostCall !== 'function') return []
  const cleanQuery = String(queryText ?? '').replace(/\s+/g, ' ').trim().slice(0, 1200)

  const initialRequestedIds = [
    ...(activeDocId ? [activeDocId] : []),
    ...(Array.isArray(extraSeedIds) ? extraSeedIds : []),
  ].filter((id) => typeof id === 'string' && id.trim())

  const boundedInit = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
    ids: initialRequestedIds,
    include_children: Boolean(activeDocId),
    include_arrows: true,
    include_live_projections: false,
  })

  if (boundedInit.supported) {
    if (!boundedInit.ok || !boundedInit.value) return []
    const initVal = boundedInit.value
    const nodesById = new Map()
    const visById = { ...(initVal.effective_visibility_by_id || {}) }
    const arrowsById = new Map()
    for (const n of initVal.nodes || []) {
      if (n && typeof n.id === 'string') nodesById.set(n.id, n)
    }
    for (const a of initVal.arrows || []) {
      if (a && typeof a.id === 'string' && a.status !== 'pruned' && !a.valid_until) {
        arrowsById.set(a.id, a)
      }
    }

    const seedSet = new Set(
      (Array.isArray(extraSeedIds) ? extraSeedIds : []).filter(
        (id) => nodesById.has(id) && !isEffectiveVaultOnly(id, nodesById.get(id), visById, nodesById, [...arrowsById.values()]),
      ),
    )
    if (
      activeDocId
      && nodesById.has(activeDocId)
      && !isEffectiveVaultOnly(activeDocId, nodesById.get(activeDocId), visById, nodesById, [...arrowsById.values()])
    ) {
      seedSet.add(activeDocId)
      for (const n of nodesById.values()) {
        if (
          n.parent_id === activeDocId
          && !isEffectiveVaultOnly(n.id, n, visById, nodesById, [...arrowsById.values()])
          && (n.kind === 'block' || (n.kind === 'snapshot' && parseJsonObject(n.meta_json).snapshot_role === 'l2_burst'))
          && seedSet.size < 10
        ) {
          seedSet.add(n.id)
        }
      }
    }

    if (cleanQuery.length >= 3) {
      const queryEmbedding = semanticEmbedder && typeof semanticEmbedder.embedQuery === 'function'
        ? await semanticEmbedder.embedQuery(cleanQuery)
        : null
      const searchRes = unwrapOk(await hostCall('search_field', {
        query: cleanQuery,
        min_score: 0.05,
        limit: 10,
        ...(Array.isArray(queryEmbedding) ? { query_embedding: queryEmbedding } : {}),
      }))
      if (searchRes && Array.isArray(searchRes.items)) {
        for (const hit of searchRes.items) {
          const hitNode = hit?.node
          if (hitNode?.id) {
            nodesById.set(hitNode.id, hitNode)
            if (
              !isEffectiveVaultOnly(hitNode.id, hitNode, visById, nodesById, [...arrowsById.values()])
              && seedSet.size < 14
            ) {
              seedSet.add(hitNode.id)
            }
          }
        }
      }
    }

    if (seedSet.size === 0) return []

    const walkRes = unwrapOk(await hostCall('walk_arrows', {
      seed_ids: [...seedSet].slice(0, 16),
      min_score: 0.008,
      limit: 28,
    }))
    if (!walkRes || !Array.isArray(walkRes.nodes) || walkRes.nodes.length === 0) return []

    // Fetch only the walk result nodes, their path nodes, and parents in ONE bounded call (`T9`).
    const neededIds = new Set()
    for (const item of walkRes.nodes) {
      const n = item?.node
      if (n?.id) {
        nodesById.set(n.id, n)
        neededIds.add(n.id)
        if (n.parent_id) neededIds.add(n.parent_id)
      }
      for (const pid of Array.isArray(item?.path?.node_ids) ? item.path.node_ids : []) {
        if (typeof pid === 'string' && pid) neededIds.add(pid)
      }
    }
    if (neededIds.size > 0) {
      const detail = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
        ids: [...neededIds].slice(0, 256),
        include_children: false,
        include_arrows: true,
        include_live_projections: false,
      })
      if (detail.supported) {
        if (!detail.ok || !detail.value) return []
        Object.assign(visById, detail.value.effective_visibility_by_id || {})
        for (const n of detail.value.nodes || []) {
          if (n && typeof n.id === 'string') nodesById.set(n.id, n)
        }
        for (const a of detail.value.arrows || []) {
          if (a && typeof a.id === 'string' && a.status !== 'pruned' && !a.valid_until) {
            arrowsById.set(a.id, a)
          }
        }
      }
    }

    const activeArrows = [...arrowsById.values()].filter(
      (a) =>
        Object.prototype.hasOwnProperty.call(visById, a.source_id)
        && Object.prototype.hasOwnProperty.call(visById, a.target_id)
        && !isEffectiveVaultOnly(a.source_id, nodesById.get(a.source_id), visById, nodesById, [])
        && !isEffectiveVaultOnly(a.target_id, nodesById.get(a.target_id), visById, nodesById, []),
    )
    const memesByNodeId = new Map()
    for (const arrow of activeArrows) {
      if (arrow.role === 'associative' && arrow.type === 'tagged_with') {
        const memeNode = nodesById.get(arrow.target_id)
        if (
          memeNode
          && memeNode.kind === 'meme'
          && !isEffectiveVaultOnly(memeNode.id, memeNode, visById, nodesById, activeArrows)
        ) {
          const list = memesByNodeId.get(arrow.source_id) || []
          if (!list.includes(memeNode.content)) list.push(memeNode.content)
          memesByNodeId.set(arrow.source_id, list)
        }
      }
    }

    const collisions = []
    for (const item of walkRes.nodes) {
      const node = item?.node
      if (!node || typeof node.id !== 'string') continue
      if (node.kind === 'meme' || node.kind === 'snapshot' || node.kind === 'tool_run') continue
      if (isEffectiveVaultOnly(node.id, node, visById, nodesById, activeArrows)) continue
      if (activeDocId && (node.id === activeDocId || node.parent_id === activeDocId)) continue
      const sessId = nodeSessionId(node)
      if (excludeSessionId && sessId === excludeSessionId) continue
      if (excludeSessionId && node.parent_id && nodeSessionId(nodesById.get(node.parent_id)) === excludeSessionId) {
        continue
      }
      const content = compactSnippet(node.content, 280)
      if (!content) continue

      const pathNodes = Array.isArray(item.path?.node_ids) ? item.path.node_ids : []
      const pathArrows = Array.isArray(item.path?.arrow_ids) ? item.path.arrow_ids : []
      const bridgeMemes = new Set(memesByNodeId.get(node.id) || [])
      for (const pid of pathNodes) {
        const pn = nodesById.get(pid)
        if (
          pn
          && pn.kind === 'meme'
          && !isEffectiveVaultOnly(pn.id, pn, visById, nodesById, activeArrows)
        ) {
          bridgeMemes.add(pn.content)
        }
      }
      const relationLabels = []
      for (const aid of pathArrows) {
        const pa = arrowsById.get(aid)
        if (pa && pa.role === 'associative' && pa.type !== 'tagged_with') {
          relationLabels.push(pa.type)
        }
      }
      let resolvedStance = typeof item.stance === 'string' && item.stance ? item.stance : 'endorsed'
      if (resolvedStance === 'endorsed') {
        if (relationLabels.includes('contradicts') || relationLabels.includes('rejects')) {
          resolvedStance = 'contested'
        } else if (relationLabels.includes('supersedes')) {
          resolvedStance = 'superseded'
        }
      }
      collisions.push({
        node_id: node.id,
        kind: node.kind,
        author_role: node.author_role || 'human',
        provenance_badge: node.author_role === 'bot' || node.author_role === 'proxy_sim'
          ? `[bot: ${parseJsonObject(node.meta_json)?.dsh?.model || 'model'}]`
          : '[your canon]',
        label: nodeTitleOrLabel(node, nodesById),
        score: Math.round((Number(item.score) || 0) * 10000) / 10000,
        stance: resolvedStance,
        memes: [...bridgeMemes].slice(0, 4),
        relations: [...new Set(relationLabels)].slice(0, 3),
        excerpt: content,
      })
      if (collisions.length >= limit) break
    }
    return collisions
  }

  // Legacy fallback ONLY for mock/older daemons without `get_nodes_by_ids`.
  const state = unwrapOk(await hostCall('field_state', {}))
  if (!state || !Array.isArray(state.nodes) || state.nodes.length === 0) return []

  const nodesById = new Map()
  for (const n of state.nodes) {
    if (n && typeof n.id === 'string') nodesById.set(n.id, n)
  }
  const vaultOnlyIds = buildOntologyVaultOnlySet(state)
  const { excludedMemeIds } = buildMemeVisibilityStats(state, vaultOnlyIds)

  const seedSet = new Set(
    (Array.isArray(extraSeedIds) ? extraSeedIds : []).filter(
      (id) => nodesById.has(id) && !vaultOnlyIds.has(id) && !excludedMemeIds.has(id),
    ),
  )
  if (activeDocId && nodesById.has(activeDocId) && !vaultOnlyIds.has(activeDocId)) {
    seedSet.add(activeDocId)
    // Include latest settled blocks AND sealed L2 bursts of activeDocId as PPR seeds so mass flows
    // out from the open essay's memes even before an edition is formally committed!
    for (const n of state.nodes) {
      if (
        n.parent_id === activeDocId
        && !vaultOnlyIds.has(n.id)
        && (n.kind === 'block' || (n.kind === 'snapshot' && parseJsonObject(n.meta_json).snapshot_role === 'l2_burst'))
        && seedSet.size < 10
      ) {
        seedSet.add(n.id)
      }
    }
  }

  if (cleanQuery.length >= 3) {
    const queryEmbedding = semanticEmbedder && typeof semanticEmbedder.embedQuery === 'function'
      ? await semanticEmbedder.embedQuery(cleanQuery)
      : null
    const searchRes = unwrapOk(await hostCall('search_field', {
      query: cleanQuery,
      min_score: 0.05,
      limit: 10,
      ...(Array.isArray(queryEmbedding) ? { query_embedding: queryEmbedding } : {}),
    }))
    if (searchRes && Array.isArray(searchRes.items)) {
      for (const hit of searchRes.items) {
        const hitNode = hit?.node
        if (
          hitNode?.id
          && !vaultOnlyIds.has(hitNode.id)
          && !excludedMemeIds.has(hitNode.id)
          && !isNodeVaultOnly(hitNode, nodesById, state.arrows)
          && seedSet.size < 14
        ) {
          seedSet.add(hitNode.id)
        }
      }
    }
  }

  if (seedSet.size === 0) return []

  const walkRes = unwrapOk(await hostCall('walk_arrows', {
    seed_ids: [...seedSet].slice(0, 16),
    min_score: 0.008,
    limit: 28,
  }))
  if (!walkRes || !Array.isArray(walkRes.nodes)) return []

  const activeArrows = Array.isArray(state.arrows)
    ? state.arrows.filter(
      (a) =>
        a
        && a.status !== 'pruned'
        && !a.valid_until
        && !vaultOnlyIds.has(a.source_id)
        && !vaultOnlyIds.has(a.target_id),
    )
    : []

  // Map each node -> its attached meme labels so collisions can cite the exact shared `#meme` bridge!
  const memesByNodeId = new Map()
  for (const arrow of activeArrows) {
    if (arrow.role === 'associative' && arrow.type === 'tagged_with') {
      const memeNode = nodesById.get(arrow.target_id)
      if (memeNode && memeNode.kind === 'meme' && !excludedMemeIds.has(memeNode.id)) {
        const list = memesByNodeId.get(arrow.source_id) || []
        if (!list.includes(memeNode.content)) list.push(memeNode.content)
        memesByNodeId.set(arrow.source_id, list)
      }
    }
  }

  const arrowsById = new Map()
  for (const a of activeArrows) arrowsById.set(a.id, a)

  const collisions = []
  for (const item of walkRes.nodes) {
    const node = item?.node
    if (!node || typeof node.id !== 'string') continue
    if (node.kind === 'meme' || node.kind === 'snapshot' || node.kind === 'tool_run') continue
    if (vaultOnlyIds.has(node.id) || isNodeVaultOnly(node, nodesById, state.arrows)) continue
    // Exclude active composition and its own child blocks (already in <stet_composition>)
    if (activeDocId && (node.id === activeDocId || node.parent_id === activeDocId)) continue
    // Exclude turns from the current DSH session (already in the chat transcript)
    const sessId = nodeSessionId(node)
    if (excludeSessionId && sessId === excludeSessionId) continue
    // For turn_assistant whose parent turn_user is in excludeSessionId:
    if (excludeSessionId && node.parent_id && nodeSessionId(nodesById.get(node.parent_id)) === excludeSessionId) {
      continue
    }
    const content = compactSnippet(node.content, 280)
    if (!content) continue

    // Describe the ontological bridge (memes on the node or intermediate meme/arrow along WalkPath)
    const pathNodes = Array.isArray(item.path?.node_ids) ? item.path.node_ids : []
    const pathArrows = Array.isArray(item.path?.arrow_ids) ? item.path.arrow_ids : []
    const bridgeMemes = new Set(memesByNodeId.get(node.id) || [])
    for (const pid of pathNodes) {
      const pn = nodesById.get(pid)
      if (pn && pn.kind === 'meme' && !excludedMemeIds.has(pn.id)) bridgeMemes.add(pn.content)
    }
    const relationLabels = []
    for (const aid of pathArrows) {
      const pa = arrowsById.get(aid)
      if (pa && pa.role === 'associative' && pa.type !== 'tagged_with') {
        relationLabels.push(pa.type)
      }
    }

    let resolvedStance = typeof item.stance === 'string' && item.stance
      ? item.stance
      : 'endorsed'
    if (resolvedStance === 'endorsed') {
      if (relationLabels.includes('contradicts') || relationLabels.includes('rejects')) {
        resolvedStance = 'contested'
      } else if (relationLabels.includes('supersedes')) {
        resolvedStance = 'superseded'
      }
    }

    collisions.push({
      node_id: node.id,
      kind: node.kind,
      author_role: node.author_role || 'human',
      provenance_badge: node.author_role === 'bot' || node.author_role === 'proxy_sim'
        ? `[bot: ${parseJsonObject(node.meta_json)?.dsh?.model || 'model'}]`
        : '[your canon]',
      label: nodeTitleOrLabel(node, nodesById),
      score: Math.round((Number(item.score) || 0) * 10000) / 10000,
      stance: resolvedStance,
      memes: [...bridgeMemes].slice(0, 4),
      relations: [...new Set(relationLabels)].slice(0, 3),
      excerpt: content,
    })
    if (collisions.length >= limit) break
  }

  return collisions
}

export function formatCollisionsPromptContext(collisions = []) {
  if (!Array.isArray(collisions) || collisions.length === 0) {
    return '<stet_collisions count="0" />'
  }
  const lines = [
    `<stet_collisions count="${collisions.length}" note="Disparate prior texts from the user's Stet ontological graph colliding via shared meme hubs and stance-aware Personalized PageRank (endorsed=active commitment, contested=counterargument/refutation, superseded=retired draft)">`,
  ]
  for (const hit of collisions) {
    const stanceAttr = ` stance=${JSON.stringify(hit.stance || 'endorsed')}`
    const provAttr = ` provenance=${JSON.stringify(hit.provenance_badge || (hit.author_role === 'bot' ? '[bot: model]' : '[your canon]'))}`
    const memeStr = hit.memes.length > 0 ? ` memes=${JSON.stringify(hit.memes.map((m) => `#${m}`).join(', '))}` : ''
    const relStr = hit.relations.length > 0 ? ` relations=${JSON.stringify(hit.relations.join(', '))}` : ''
    lines.push(
      `  <collision node_id=${JSON.stringify(hit.node_id)} source=${JSON.stringify(hit.label)} ppr=${JSON.stringify(String(hit.score))}${stanceAttr}${provAttr}${memeStr}${relStr}>`,
      `    ${hit.excerpt}`,
      '  </collision>',
    )
  }
  lines.push('</stet_collisions>')
  return lines.join('\n')
}

/**
 * Background v8 Ontological Graph Compiler.
 */
export function createV8OntologyCompiler({
  getHostCall,
  getLlm,
  getAgentDefaultModel,
  getModelRouting = null,
  config = {},
  logger = console,
  callModel = callActiveModel,
  timeoutMs = COMPILER_TIMEOUT_MS,
  semanticEmbedder = null,
  onGraphChanged,
} = {}) {
  let queueTail = Promise.resolve()
  let disposed = false
  const glossedBursts = new Set()
  let latestCollisionsText = '<stet_collisions count="0" />'
  let lastPreStepCacheKey = null
  let lastPreStepCollisions = []

  function invalidatePreStepCache() {
    lastPreStepCacheKey = null
  }

  const resolveHostCall = () => (typeof getHostCall === 'function' ? getHostCall() : null)

  function rememberWorkingRoute() {
    // Retained as a harmless no-op for caller compatibility; background ontology & gloss tasks
    // never hijack the user's foreground chat model (`resolveRoleRoute` enforces explicit slots).
  }

  function resolveRoute(role = 'compile') {
    const llm = typeof getLlm === 'function' ? getLlm() : null
    const agentDefaultModel = typeof getAgentDefaultModel === 'function' ? getAgentDefaultModel() : null
    const modelRouting = typeof getModelRouting === 'function' ? getModelRouting() : null
    return resolveRoleRoute({
      llm,
      agentDefaultModel,
      config,
      modelRouting,
      role: role === 'gate' ? 'gate' : 'compile',
    })
  }

  async function gatherExistingOntology(hostCall, queryText, excludeNodeIds = new Set(), excludeSessionId = null) {
    const existingMemes = []
    const candidatePrior = []

    const boundedMemes = await tryBoundedRpc(hostCall, 'list_top_memes', { limit: 40 })
    if (boundedMemes.supported) {
      if (!boundedMemes.ok || !boundedMemes.value) return { existingMemes, candidatePrior }
      const rows = Array.isArray(boundedMemes.value?.memes) ? boundedMemes.value.memes : []
      for (const m of rows) {
        const lbl = typeof m?.label === 'string' ? m.label.trim() : ''
        if (lbl) existingMemes.push(lbl)
      }
      if (queryText.trim().length >= 6) {
        const slicedQuery = queryText.slice(0, 700)
        const queryEmbedding = semanticEmbedder && typeof semanticEmbedder.embedQuery === 'function'
          ? await semanticEmbedder.embedQuery(slicedQuery)
          : null
        const searchRes = unwrapOk(await hostCall('search_field', {
          query: slicedQuery,
          min_score: 0.06,
          limit: 10,
          ...(Array.isArray(queryEmbedding) ? { query_embedding: queryEmbedding } : {}),
        }))
        if (searchRes && Array.isArray(searchRes.items)) {
          for (const hit of searchRes.items) {
            const n = hit?.node
            if (!n || n.kind === 'meme' || n.kind === 'snapshot' || excludeNodeIds.has(n.id)) continue
            if (isNodeVaultOnly(n)) continue
            if (excludeSessionId && nodeSessionId(n) === excludeSessionId) continue
            candidatePrior.push({
              id: n.id,
              kind: n.kind,
              snippet: compactSnippet(n.content, 180),
            })
            if (candidatePrior.length >= 6) break
          }
        }
      }
      return { existingMemes, candidatePrior }
    }

    const state = unwrapOk(await hostCall('field_state', {}))
    if (!state || !Array.isArray(state.nodes)) return { existingMemes, candidatePrior }

    const nodesById = new Map(state.nodes.map((n) => [n.id, n]))
    const vaultOnlyIds = buildOntologyVaultOnlySet(state)
    const { visibleCounts: degreeByMemeId, excludedMemeIds } = buildMemeVisibilityStats(state, vaultOnlyIds)
    const memeNodes = state.nodes
      .filter((n) => n && n.kind === 'meme' && !excludedMemeIds.has(n.id))
      .sort((a, b) => (degreeByMemeId.get(b.id) || 0) - (degreeByMemeId.get(a.id) || 0))
      .slice(0, 40)

    for (const m of memeNodes) {
      if (typeof m.content === 'string' && m.content.trim()) existingMemes.push(m.content.trim())
    }

    if (queryText.trim().length >= 6) {
      const slicedQuery = queryText.slice(0, 700)
      const queryEmbedding = semanticEmbedder && typeof semanticEmbedder.embedQuery === 'function'
        ? await semanticEmbedder.embedQuery(slicedQuery)
        : null
      const searchRes = unwrapOk(await hostCall('search_field', {
        query: slicedQuery,
        min_score: 0.06,
        limit: 10,
        ...(Array.isArray(queryEmbedding) ? { query_embedding: queryEmbedding } : {}),
      }))
      if (searchRes && Array.isArray(searchRes.items)) {
        for (const hit of searchRes.items) {
          const n = hit?.node
          if (!n || n.kind === 'meme' || n.kind === 'snapshot' || excludeNodeIds.has(n.id)) continue
          if (vaultOnlyIds.has(n.id) || isNodeVaultOnly(n, nodesById, state.arrows)) continue
          if (excludeSessionId && nodeSessionId(n) === excludeSessionId) continue
          candidatePrior.push({
            id: n.id,
            kind: n.kind,
            snippet: compactSnippet(n.content, 180),
          })
          if (candidatePrior.length >= 6) break
        }
      }
    }

    return { existingMemes, candidatePrior }
  }

  async function applyCompiledAssertions(
    hostCall,
    sourceTagNodeId,
    sourceRelationNodeId,
    memes,
    relations,
    rationalePrefix,
    model = null,
    memeFormulas = null,
    memeRelations = null,
  ) {
    let wrote = 0
    const cleanModel = typeof model === 'string' && model.trim() ? model.trim() : null
    const memeIdByLabel = new Map()
    for (const label of memes) {
      const formula = memeFormulas && typeof memeFormulas[label] === 'string' ? memeFormulas[label] : undefined
      const ensured = unwrapOk(await hostCall('ensure_meme', {
        label,
        by_human: false,
        ...(formula ? { formula } : {}),
      }))
      if (!ensured?.node?.id) continue
      memeIdByLabel.set(label, ensured.node.id)
      const arrow = unwrapOk(await hostCall('propose_arrow', {
        source_id: sourceTagNodeId,
        target_id: ensured.node.id,
        role: 'associative',
        type: 'tagged_with',
        rationale: `${rationalePrefix}: #${ensured.node.content}`,
        ...(cleanModel ? { model: cleanModel } : {}),
      }))
      if (arrow) wrote += 1
    }
    if (Array.isArray(memeRelations)) {
      for (const mr of memeRelations) {
        let srcId = memeIdByLabel.get(mr.source)
        if (!srcId) {
          const ens = unwrapOk(await hostCall('ensure_meme', { label: mr.source, by_human: false }))
          if (ens?.node?.id) {
            srcId = ens.node.id
            memeIdByLabel.set(mr.source, srcId)
          }
        }
        let dstId = memeIdByLabel.get(mr.target)
        if (!dstId) {
          const ens = unwrapOk(await hostCall('ensure_meme', { label: mr.target, by_human: false }))
          if (ens?.node?.id) {
            dstId = ens.node.id
            memeIdByLabel.set(mr.target, dstId)
          }
        }
        if (!srcId || !dstId || srcId === dstId) continue
        const mArrow = unwrapOk(await hostCall('propose_arrow', {
          source_id: srcId,
          target_id: dstId,
          role: 'associative',
          type: mr.type,
          rationale: mr.rationale,
          ...(cleanModel ? { model: cleanModel } : {}),
        }))
        if (mArrow) wrote += 1
      }
    }
    for (const rel of relations) {
      if (rel.target_id === sourceRelationNodeId || rel.target_id === sourceTagNodeId) continue
      const arrow = unwrapOk(await hostCall('propose_arrow', {
        source_id: sourceRelationNodeId,
        target_id: rel.target_id,
        role: 'associative',
        type: rel.type,
        rationale: rel.rationale,
        ...(cleanModel ? { model: cleanModel } : {}),
      }))
      if (arrow) wrote += 1
    }
    if (wrote > 0 && typeof onGraphChanged === 'function') {
      try { onGraphChanged() } catch { /* ignore */ }
    }
    return wrote
  }

  function enqueueTask(fn) {
    if (disposed) return Promise.resolve(null)
    const next = queueTail.catch(() => {}).then(async () => {
      if (disposed) return null
      try {
        return await fn()
      } catch (err) {
        logger?.warn?.('[stet-ontology] background compile task failed:', err?.message || err)
        return null
      }
    })
    queueTail = next
    return next
  }

  async function compileTurnNow({
    promptNodeId,
    responseNodeId,
    sessionId,
    turn,
    promptText,
    responseText,
    provider,
    model,
    engagedDocIds = [],
  }) {
    rememberWorkingRoute(provider, model)
    const refDocs = [
      ...new Set([
        ...(Array.isArray(engagedDocIds) ? engagedDocIds : []),
        ...extractReferencedDocIdsFromPrompt(promptText),
      ].filter(Boolean)),
    ]
    if (isTrivialMechanicalTurn(promptText, responseText, refDocs.length > 0)) {
      return { skipped: 'trivial_turn' }
    }
    const hostCall = resolveHostCall()
    const llm = typeof getLlm === 'function' ? getLlm() : null
    const route = resolveRoute('compile')
    if (typeof hostCall !== 'function' || !llm || !route) {
      return { skipped: !route ? 'no_compile_model_configured' : 'no_llm_or_vault' }
    }
    const routeModelTag = `${route.provider}/${route.model}`

    const checkIds = [promptNodeId, responseNodeId].filter(Boolean)
    const boundedPre = checkIds.length > 0
      ? await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
          ids: checkIds,
          include_children: false,
          include_arrows: false,
          include_live_projections: false,
        })
      : { supported: true, ok: true, value: { nodes: [], arrows: [], effective_visibility_by_id: {} } }
    if (boundedPre.supported) {
      if (!boundedPre.ok || !boundedPre.value) {
        return { skipped: 'vault_unavailable' }
      }
      const visById = boundedPre.value.effective_visibility_by_id || {}
      const byId = new Map((boundedPre.value.nodes || []).map((n) => [n.id, n]))
      for (const cid of checkIds) {
        if (
          !byId.has(cid)
          || !Object.prototype.hasOwnProperty.call(visById, cid)
          || isEffectiveVaultOnly(cid, byId.get(cid), visById, byId, [])
        ) {
          return { skipped: 'vault_only' }
        }
      }
    } else {
      const preState = unwrapOk(await hostCall('field_state', {}))
      if (!preState || !Array.isArray(preState.nodes)) {
        return { skipped: 'vault_unavailable' }
      }
      const byId = new Map(preState.nodes.map((n) => [n.id, n]))
      if (
        (promptNodeId && (!byId.has(promptNodeId) || isNodeVaultOnly(byId.get(promptNodeId), byId, preState.arrows)))
        || (responseNodeId && (!byId.has(responseNodeId) || isNodeVaultOnly(byId.get(responseNodeId), byId, preState.arrows)))
      ) {
        return { skipped: 'vault_only' }
      }
    }

    const excludeIds = new Set([promptNodeId, responseNodeId].filter(Boolean))
    const combinedQuery = `${promptText}\n${responseText}`
    const { existingMemes, candidatePrior } = await gatherExistingOntology(
      hostCall,
      combinedQuery,
      excludeIds,
      sessionId,
    )
    // Seed any engaged Essay documents and their settled blocks into `candidatePrior` (`WP-C`)
    // so Socratic / Devil's-Advocate chat turns wire `supports` / `contradicts` / `abstracts`
    // directly to the essay blocks they sparred with.
    if (refDocs.length > 0) {
      const boundedRefs = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
        ids: refDocs,
        include_children: true,
        include_arrows: false,
        include_live_projections: false,
      })
      const refState = boundedRefs.supported
        ? boundedRefs.value
        : unwrapOk(await hostCall('field_state', {}))
      const visById = refState?.effective_visibility_by_id || {}
      const allNodes = Array.isArray(refState?.nodes) ? refState.nodes : []
      const byId = new Map(allNodes.map((n) => [n.id, n]))
      const seenPrior = new Set(candidatePrior.map((c) => c.id))
      for (const docId of refDocs) {
        const essayNodes = allNodes.filter(
          (n) =>
            n
            && (n.id === docId || (n.parent_id === docId && n.kind === 'block'))
            && !isEffectiveVaultOnly(n.id, n, visById, byId, refState?.arrows),
        )
        for (const en of essayNodes.slice(-4)) {
          if (!excludeIds.has(en.id) && !seenPrior.has(en.id) && String(en.content || '').trim()) {
            seenPrior.add(en.id)
            candidatePrior.unshift({
              id: en.id,
              kind: en.kind,
              snippet: compactSnippet(en.content, 180),
            })
          }
        }
      }
    }
    const allowedTargets = new Set(candidatePrior.map((c) => c.id))

    const system = [
      'You are the Stet v8 Ontological Graph Compiler. Your job is to connect substantive ideas across disparate chats and essays so they collide in Personalized PageRank.',
      'STRICT ANTI-NOISE RULE: If this turn is purely operational, mechanical, conversational filler, or a routine edit/command (e.g. renaming words, UI tweaks, greetings, status checks) with no substantive domain concept or thesis, you MUST return {"action":"NO_OP","reason":"operational turn"}.',
      'Otherwise return raw JSON (no markdown fences) matching:',
      '{"action":"COMPILE","memes":[{"label":"<1 to 3 concise lowercase domain concepts>","formula":"<optional 1-line structural pattern invariant across domains>"}],"relations":[{"target_id":"<exact prior node id>","type":"supports"|"contradicts"|"synthesizes"|"abstracts"|"supersedes"|"aliases","rationale":"<one concise sentence>"}]}',
      'Rules:',
      '- REUSE an existing meme label verbatim whenever one fits instead of inventing a near-synonym.',
      '- Never emit meta-words like "essay", "composition", "chat", "rewrite", "user request", or "markdown".',
      '- Only emit a relation when the turn genuinely supports, contradicts, synthesizes, abstracts, or aliases one of the listed candidate prior nodes; use [] when none apply.',
    ].join('\n')

    const user = [
      `Existing meme hubs (${existingMemes.length}): ${existingMemes.length > 0 ? existingMemes.join(', ') : '(none yet)'}`,
      candidatePrior.length > 0
        ? `Candidate prior nodes:\n${candidatePrior.map((c) => `- ${c.id} (${c.kind}): ${c.snippet}`).join('\n')}`
        : 'Candidate prior nodes: (none)',
      `Turn #${turn} user prompt:\n${compactSnippet(promptText, 1200)}`,
      `Turn #${turn} assistant reply:\n${compactSnippet(responseText, 1400)}`,
      'Return raw JSON only.',
    ].join('\n\n')

    const res = await callModel({
      llm,
      route,
      prompt: { system, user },
      maxTokens: COMPILER_MAX_TOKENS,
      timeoutMs,
    })
    if (!res.ok) return { skipped: 'llm_failed', error: res.error }

    const parsed = parseOntologyCompileJson(res.text, allowedTargets)
    if (parsed.action !== 'COMPILE') return { action: 'NO_OP' }

    const wrote = await applyCompiledAssertions(
      hostCall,
      promptNodeId,
      responseNodeId || promptNodeId,
      parsed.memes,
      parsed.relations,
      `Ontological concept in chat turn #${turn}`,
      routeModelTag,
      parsed.memeFormulas || null,
      parsed.memeRelations || null,
    )
    return { action: 'COMPILE', memes: parsed.memes, relations: parsed.relations, wrote, model: routeModelTag }
  }

  async function compileCommittedEditionNow({ docId, edition, mintedBlocks = [] }) {
    const hostCall = resolveHostCall()
    const llm = typeof getLlm === 'function' ? getLlm() : null
    const route = resolveRoute('compile')
    if (typeof hostCall !== 'function' || !llm || !route) {
      return { skipped: !route ? 'no_compile_model_configured' : 'no_llm_or_vault' }
    }
    const routeModelTag = `${route.provider}/${route.model}`
    if (!Array.isArray(mintedBlocks) || mintedBlocks.length === 0) return { skipped: 'no_minted_blocks' }

    const boundedEd = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
      ids: [docId, ...mintedBlocks.map((mb) => mb.node_id)].filter(Boolean),
      include_children: true,
      include_arrows: false,
      include_live_projections: false,
    })
    if (boundedEd.supported && (!boundedEd.ok || !boundedEd.value)) {
      return { skipped: 'vault_unavailable' }
    }
    const state = boundedEd.supported ? boundedEd.value : unwrapOk(await hostCall('field_state', {}))
    if (!state || !Array.isArray(state.nodes)) return { skipped: 'no_state' }
    const visById = state.effective_visibility_by_id || {}
    const nodesById = new Map(state.nodes.map((n) => [n.id, n]))
    if (!nodesById.has(docId) || isEffectiveVaultOnly(docId, nodesById.get(docId), visById, nodesById, state.arrows)) {
      return { skipped: 'vault_only' }
    }

    const substantiveBlocks = mintedBlocks
      .map((mb) => {
        const node = nodesById.get(mb.node_id)
        if (!node || isEffectiveVaultOnly(node.id, node, visById, nodesById, state.arrows)) return null
        return { node_id: node.id, block_id: mb.block_id, content: String(node.content ?? '').trim() }
      })
      .filter((b) => b && b.content.length >= 24)
      .slice(0, 8)

    if (substantiveBlocks.length === 0) return { skipped: 'blocks_too_short' }

    const excludeIds = new Set([docId, ...substantiveBlocks.map((b) => b.node_id)])
    for (const n of state.nodes) {
      if (n.parent_id === docId) excludeIds.add(n.id)
    }
    const queryText = substantiveBlocks.map((b) => b.content).join('\n')
    const { existingMemes, candidatePrior } = await gatherExistingOntology(hostCall, queryText, excludeIds, null)
    const allowedTargets = new Set(candidatePrior.map((c) => c.id))
    const validBlockIds = new Set(substantiveBlocks.map((b) => b.node_id))

    const system = [
      'You are the Stet v8 Ontological Graph Compiler for committed essay blocks.',
      'For each committed paragraph block with a substantive idea/claim, attach 1 to 3 concise lowercase meme concepts (reusing existing meme hubs whenever applicable) and optional cross-text relations to candidate prior nodes.',
      'Return raw JSON only (no markdown fences) in one of these shapes:',
      '{"action":"NO_OP","reason":"..."}',
      '{"action":"COMPILE","blocks":[{"node_id":"<exact block node_id>","memes":[{"label":"concept","formula":"<optional 1-line structural invariant>"}],"relations":[{"target_id":"<prior node id>","type":"supports"|"contradicts"|"synthesizes"|"abstracts"|"supersedes"|"aliases","rationale":"<one sentence>"}]}]}',
    ].join('\n')

    const user = [
      `Existing meme hubs: ${existingMemes.length > 0 ? existingMemes.join(', ') : '(none yet)'}`,
      candidatePrior.length > 0
        ? `Candidate prior nodes:\n${candidatePrior.map((c) => `- ${c.id} (${c.kind}): ${c.snippet}`).join('\n')}`
        : 'Candidate prior nodes: (none)',
      `Committed Edition ${edition} blocks:\n${substantiveBlocks.map((b) => `[node_id=${b.node_id}]\n${compactSnippet(b.content, 600)}`).join('\n\n')}`,
      'Return raw JSON only.',
    ].join('\n\n')

    const res = await callModel({
      llm,
      route,
      prompt: { system, user },
      maxTokens: COMPILER_MAX_TOKENS,
      timeoutMs,
    })
    if (!res.ok) return { skipped: 'llm_failed', error: res.error }

    const parsed = parseOntologyCompileJson(res.text, allowedTargets)
    if (parsed.action !== 'COMPILE' || !Array.isArray(parsed.blocks)) return { action: 'NO_OP' }

    let totalWrote = 0
    const docMemes = new Set()
    const docFormulas = {}
    for (const entry of parsed.blocks) {
      if (!validBlockIds.has(entry.node_id)) continue
      for (const m of entry.memes) {
        docMemes.add(m)
        if (entry.memeFormulas?.[m] && !docFormulas[m]) docFormulas[m] = entry.memeFormulas[m]
      }
      totalWrote += await applyCompiledAssertions(
        hostCall,
        entry.node_id,
        entry.node_id,
        entry.memes,
        entry.relations,
        `Committed Edition ${edition} block concept`,
        routeModelTag,
        entry.memeFormulas || null,
        entry.memeRelations || null,
      )
    }
    // Also mirror the top 3 edition memes onto the parent composition motif (`docId`) so the
    // composition itself participates directly as a hub neighbor in the UI and PPR walks!
    if (docId && docMemes.size > 0) {
      totalWrote += await applyCompiledAssertions(
        hostCall,
        docId,
        docId,
        [...docMemes].slice(0, 3),
        [],
        `Committed Edition ${edition} motif concept`,
        routeModelTag,
        docFormulas,
      )
    }
    return { action: 'COMPILE', wrote: totalWrote, model: routeModelTag }
  }

  async function compileFrictionBurstsNow({ docId }) {
    const hostCall = resolveHostCall()
    const llm = typeof getLlm === 'function' ? getLlm() : null
    const route = resolveRoute('gate')
    if (typeof hostCall !== 'function' || !llm || !route || !docId) {
      return { skipped: !route ? 'no_gate_model_configured' : 'not_ready' }
    }
    const routeModelTag = `${route.provider}/${route.model}`

    const friction = unwrapOk(await hostCall('get_recent_friction_events', { doc_id: docId, limit: 6 }))
    const items = Array.isArray(friction?.events)
      ? friction.events
      : Array.isArray(friction?.items)
        ? friction.items
        : []
    const candidate = items.find((ev) => {
      const bid = ev?.burst_id ?? ev?.id
      if (bid === undefined || bid === null) return false
      const key = `${docId}:${bid}`
      if (glossedBursts.has(key)) return false
      return ev.high_friction === true || ev.is_revision === true
    })
    if (!candidate) return { skipped: 'no_high_friction_burst' }

    const burstId = candidate.burst_id ?? candidate.id
    glossedBursts.add(`${docId}:${burstId}`)

    const boundedFr = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
      ids: [docId],
      include_children: false,
      include_arrows: true,
      include_live_projections: true,
    })
    if (boundedFr.supported && (!boundedFr.ok || !boundedFr.value)) {
      return { skipped: 'vault_unavailable' }
    }
    const state = boundedFr.supported ? boundedFr.value : unwrapOk(await hostCall('field_state', {}))
    const visById = state?.effective_visibility_by_id || {}
    const nodesById = new Map((state?.nodes || []).map((n) => [n.id, n]))
    const docNode = nodesById.get(docId)
    if (!docNode || isEffectiveVaultOnly(docId, docNode, visById, nodesById, state?.arrows)) {
      return { skipped: 'vault_only' }
    }
    const blockProj = (state?.live_projections || []).find(
      (p) => p.doc_id === docId && (!candidate.block_id || p.block_id === candidate.block_id),
    )
    const blockText = blockProj?.content || ''
    if (blockText.trim().length < 20) return { skipped: 'block_too_short' }

    const { existingMemes } = await gatherExistingOntology(hostCall, '', new Set([docId]), null)

    // Detect if a recent engaged chat turn (`<= 120s` old) catalyzed this high-friction burst (`WP-C`).
    const nowWall = Date.now()
    const engagedTurnIds = new Set()
    for (const a of state?.arrows || []) {
      if (
        a &&
        a.status !== 'pruned' &&
        (a.target_id === docId || a.source_id === docId) &&
        (a.type === 'stet:prompts_on' || a.type === 'stet:edits_draft' || a.type === 'stet:quotes')
      ) {
        engagedTurnIds.add(a.source_id === docId ? a.target_id : a.source_id)
      }
    }
    const recentCatalystTurn = (state?.nodes || [])
      .filter((n) => n && (n.kind === 'turn_assistant' || n.kind === 'turn_user') &&
        !isEffectiveVaultOnly(n.id, n, visById, nodesById, state?.arrows) &&
        (engagedTurnIds.has(n.id) || (n.parent_id && engagedTurnIds.has(n.parent_id))) &&
        Math.abs(nowWall - (Number(n.created_at) || 0)) <= 120_000)
      .sort((a, b) => (Number(b.created_at) || 0) - (Number(a.created_at) || 0))[0] || null

    const system = [
      'You are Stet Burst Lineage Classifier. Given one high-friction or revision writing burst and the current paragraph text, summarize the editorial shift only if meaningful.',
      'Return raw JSON only:',
      '{"action":"NO_OP","reason":"routine edit"}',
      'or {"action":"GLOSS","kind":"tone_shift"|"abandoned_branch"|"structural_cut"|"refinement","summary":"<one concise sentence>","memes":["<0 to 2 lowercase domain concepts>"]}',
    ].join('\n')

    const user = [
      `Existing meme hubs: ${existingMemes.length > 0 ? existingMemes.join(', ') : '(none)'}`,
      `Current paragraph (${candidate.block_id || 'b_0'}):\n${compactSnippet(blockText, 600)}`,
      `Burst telemetry:\n${compactSnippet(JSON.stringify(candidate), 900)}`,
      'Return raw JSON only.',
    ].join('\n\n')

    const res = await callModel({
      llm,
      route,
      prompt: { system, user },
      maxTokens: 320,
      timeoutMs,
    })
    if (!res.ok) return { skipped: 'llm_failed' }

    const parsed = parseBurstGlossJson(res.text)
    if (parsed.action !== 'GLOSS') return { action: 'NO_OP' }

    const created = unwrapOk(await hostCall('create_trace_gloss', {
      doc_id: docId,
      block_id: candidate.block_id || null,
      burst_id: Number.isInteger(burstId) ? burstId : null,
      gloss_kind: parsed.kind,
      summary: parsed.summary,
      ...(recentCatalystTurn?.id ? { catalyzed_by_turn_id: recentCatalystTurn.id } : {}),
    }))
    if (created?.node?.id && parsed.memes.length > 0) {
      await applyCompiledAssertions(
        hostCall,
        created.node.id,
        created.node.id,
        parsed.memes,
        [],
        `Burst gloss (${parsed.kind})`,
        routeModelTag,
      )
    }
    return { action: 'GLOSS', kind: parsed.kind, node_id: created?.node?.id ?? null, model: routeModelTag }
  }

  const compiledBurstNodeIds = new Set()

  async function compileMintedBurstsNow({ docId, burstNodeIds = [] }) {
    const hostCall = resolveHostCall()
    const llm = typeof getLlm === 'function' ? getLlm() : null
    const route = resolveRoute('compile')
    if (typeof hostCall !== 'function' || !llm || !route || !docId) {
      return { skipped: !route ? 'no_compile_model_configured' : 'no_llm_or_vault' }
    }
    const routeModelTag = `${route.provider}/${route.model}`

    const hasExplicitBursts = Array.isArray(burstNodeIds) && burstNodeIds.length > 0
    const boundedBursts = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
      ids: [docId, ...(hasExplicitBursts ? burstNodeIds : [])].filter(Boolean),
      include_children: !hasExplicitBursts,
      include_arrows: false,
      include_live_projections: false,
    })
    if (boundedBursts.supported && (!boundedBursts.ok || !boundedBursts.value)) {
      return { skipped: 'vault_unavailable' }
    }
    const state = boundedBursts.supported ? boundedBursts.value : unwrapOk(await hostCall('field_state', {}))
    if (!state || !Array.isArray(state.nodes)) return { skipped: 'no_state' }
    const visById = state.effective_visibility_by_id || {}
    const nodesById = new Map(state.nodes.map((n) => [n.id, n]))
    if (!nodesById.has(docId) || isEffectiveVaultOnly(docId, nodesById.get(docId), visById, nodesById, state.arrows)) {
      return { skipped: 'vault_only' }
    }

    const targetIds = (hasExplicitBursts
      ? burstNodeIds
      : state.nodes
        .filter((n) => n.parent_id === docId && n.kind === 'snapshot' && parseJsonObject(n.meta_json).snapshot_role === 'l2_burst')
        .map((n) => n.id)
    ).filter((id) => !compiledBurstNodeIds.has(id))

    const candidates = []
    for (const id of targetIds) {
      const node = nodesById.get(id)
      if (!node || isEffectiveVaultOnly(node.id, node, visById, nodesById, state.arrows)) continue
      compiledBurstNodeIds.add(id)
      const meta = parseJsonObject(node.meta_json)
      const burst = meta.burst || {}
      const text = String(burst.inserted_text || burst.deleted_text || node.content || '').trim()
      if (text.length >= 16 && !text.startsWith('[burst #')) {
        candidates.push({ node, burst, text })
      }
    }
    if (candidates.length === 0) return { skipped: 'bursts_too_short' }

    const slice = candidates.slice(-4)
    const excludeIds = new Set([docId, ...slice.map((c) => c.node.id)])
    for (const n of state.nodes) {
      if (n.parent_id === docId) excludeIds.add(n.id)
    }
    const queryText = slice.map((c) => c.text).join('\n')
    const { existingMemes, candidatePrior } = await gatherExistingOntology(hostCall, queryText, excludeIds, null)
    const allowedTargets = new Set(candidatePrior.map((c) => c.id))
    const validBurstIds = new Set(slice.map((c) => c.node.id))

    const system = [
      'You are the Stet v8 Per-Burst Semantic Graph Compiler.',
      'Every substantive typing burst (fluent, revision, or cut) forms a node in the writer\'s live thought-field graph.',
      'For each burst with a meaningful domain concept or claim, attach 1 to 3 concise lowercase meme hubs (reusing existing meme hubs whenever applicable) and optional associative relations to candidate prior nodes.',
      'Return raw JSON only (no markdown fences) in one of these shapes:',
      '{"action":"NO_OP","reason":"..."}',
      '{"action":"COMPILE","blocks":[{"node_id":"<exact burst node_id>","memes":["concept"],"relations":[{"target_id":"<prior node id>","type":"supports"|"contradicts"|"synthesizes"|"abstracts"|"aliases","rationale":"<one sentence>"}]}]}',
    ].join('\n')

    const user = [
      `Existing meme hubs: ${existingMemes.length > 0 ? existingMemes.join(', ') : '(none yet)'}`,
      candidatePrior.length > 0
        ? `Candidate prior nodes:\n${candidatePrior.map((c) => `- ${c.id} (${c.kind}): ${c.snippet}`).join('\n')}`
        : 'Candidate prior nodes: (none)',
      `Closed writing bursts:\n${slice.map((c) => `[node_id=${c.node.id} posture=${c.burst.posture || 'fluent'}]\n${compactSnippet(c.node.content, 420)}`).join('\n\n')}`,
      'Return raw JSON only.',
    ].join('\n\n')

    const res = await callModel({
      llm,
      route,
      prompt: { system, user },
      maxTokens: COMPILER_MAX_TOKENS,
      timeoutMs,
    })
    if (!res.ok) return { skipped: 'llm_failed', error: res.error }

    const parsed = parseOntologyCompileJson(res.text, allowedTargets)
    let totalWrote = 0
    if (parsed.action === 'COMPILE' && Array.isArray(parsed.blocks)) {
      for (const entry of parsed.blocks) {
        if (!validBurstIds.has(entry.node_id)) continue
        totalWrote += await applyCompiledAssertions(
          hostCall,
          entry.node_id,
          entry.node_id,
          entry.memes,
          entry.relations,
          'Writing burst concept',
          routeModelTag,
          entry.memeFormulas || null,
        )
      }
    }

    // If any burst in this slice was high-friction or a revision, also run the lineage gloss pass.
    if (slice.some((c) => c.burst.high_friction === true || c.burst.is_revision === true)) {
      await compileFrictionBurstsNow({ docId }).catch(() => {})
    }
    return { action: totalWrote > 0 ? 'COMPILE' : 'NO_OP', wrote: totalWrote }
  }

  async function refreshPreStepCollisions({
    promptText = '',
    activeDocId = null,
    sessionId = null,
    cacheKey = null,
    force = false,
  } = {}) {
    const normalizedKey = typeof cacheKey === 'string' && cacheKey.length > 0 ? cacheKey : null
    if (!force && normalizedKey !== null && normalizedKey === lastPreStepCacheKey) {
      return lastPreStepCollisions
    }
    const hostCall = resolveHostCall()
    if (typeof hostCall !== 'function') {
      latestCollisionsText = '<stet_collisions count="0" />'
      lastPreStepCollisions = []
      lastPreStepCacheKey = normalizedKey
      return []
    }
    try {
      const collisions = await computeFieldCollisions(hostCall, {
        queryText: promptText,
        activeDocId,
        excludeSessionId: sessionId,
        limit: MAX_COLLISIONS_IN_CONTEXT,
        semanticEmbedder,
      })
      latestCollisionsText = formatCollisionsPromptContext(collisions)
      lastPreStepCollisions = collisions
      lastPreStepCacheKey = normalizedKey
      return collisions
    } catch {
      latestCollisionsText = '<stet_collisions count="0" />'
      lastPreStepCollisions = []
      lastPreStepCacheKey = null
      return []
    }
  }

  return {
    rememberWorkingRoute,
    resolveRoute,
    getCollisionsPromptText() {
      return latestCollisionsText
    },
    invalidatePreStepCache,
    refreshPreStepCollisions,
    enqueueTurn(payload) {
      invalidatePreStepCache()
      semanticEmbedder?.scheduleBackfill?.()
      return enqueueTask(async () => {
        const out = await compileTurnNow(payload)
        invalidatePreStepCache()
        semanticEmbedder?.scheduleBackfill?.()
        return out
      })
    },
    enqueueCommittedEdition(payload) {
      invalidatePreStepCache()
      semanticEmbedder?.scheduleBackfill?.()
      return enqueueTask(async () => {
        const out = await compileCommittedEditionNow(payload)
        invalidatePreStepCache()
        semanticEmbedder?.scheduleBackfill?.()
        return out
      })
    },
    enqueueMintedBursts(payload) {
      invalidatePreStepCache()
      return enqueueTask(async () => {
        const out = await compileMintedBurstsNow(payload)
        invalidatePreStepCache()
        semanticEmbedder?.scheduleBackfill?.()
        return out
      })
    },
    enqueuePulseFriction(payload) {
      invalidatePreStepCache()
      return enqueueTask(async () => {
        const out = await compileFrictionBurstsNow(payload)
        invalidatePreStepCache()
        return out
      })
    },
    async dispose() {
      disposed = true
      await queueTail.catch(() => {})
    },
  }
}

/* ------------------------------------------- Native `stet_field` Agent Tool */

const COLLISION_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['node_id', 'kind', 'label', 'score', 'memes', 'relations', 'excerpt'],
  properties: {
    node_id: { type: 'string' },
    kind: { type: 'string' },
    author_role: { type: 'string' },
    provenance_badge: { type: 'string' },
    label: { type: 'string' },
    score: { type: 'number' },
    stance: { type: 'string' },
    memes: { type: 'array', items: { type: 'string' } },
    relations: { type: 'array', items: { type: 'string' } },
    excerpt: { type: 'string' },
  },
}

const MEME_HUB_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['meme_id', 'label', 'count', 'canon_count'],
  properties: {
    meme_id: { type: 'string' },
    label: { type: 'string' },
    count: { type: 'integer' },
    canon_count: { type: 'integer' },
  },
}

const PEER_SLICE_SUMMARY_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['slice_id', 'label', 'trust', 'provenance_badge', 'node_count', 'memes'],
  properties: {
    slice_id: { type: 'string' },
    label: { type: 'string' },
    peer_pubkey: { type: 'string' },
    trust: { type: 'string' },
    provenance_badge: { type: 'string' },
    node_count: { type: 'integer' },
    memes: { type: 'array', items: { type: 'string' } },
  },
}

const PEER_QUOTE_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['slice_id', 'node_id', 'trust', 'provenance_badge', 'quote', 'verified_substring'],
  properties: {
    slice_id: { type: 'string' },
    node_id: { type: 'string' },
    author_pubkey: { type: 'string' },
    kind: { type: 'string' },
    stance: { type: 'string' },
    trust: { type: 'string' },
    provenance_badge: { type: 'string' },
    memes: { type: 'array', items: { type: 'string' } },
    quote: { type: 'string' },
    verified_substring: { type: 'boolean' },
  },
}

const CANON_BRIEF_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['node_id', 'provenance_badge', 'content'],
  properties: {
    node_id: { type: 'string' },
    kind: { type: 'string' },
    provenance_badge: { type: 'string' },
    content: { type: 'string' },
  },
}

const STET_FIELD_OUTPUT_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['ok', 'action', 'message'],
  properties: {
    ok: { type: 'boolean' },
    action: { type: 'string' },
    message: { type: 'string' },
    collisions: { type: 'array', items: COLLISION_ITEM_SCHEMA },
    memes: { type: 'array', items: MEME_HUB_ITEM_SCHEMA },
    peer_slices: { type: 'array', items: PEER_SLICE_SUMMARY_SCHEMA },
    peer_quotes: { type: 'array', items: PEER_QUOTE_ITEM_SCHEMA },
    peer_fault_lines: { type: 'array', items: { type: 'string' } },
    live_canon: { type: 'array', items: CANON_BRIEF_ITEM_SCHEMA },
    fenced_slice_context: { type: 'string' },
    arrow_id: { type: 'string' },
    meme_id: { type: 'string' },
  },
}

function escapePeerXmlForTool(text) {
  return String(text ?? '')
    .replace(/<\/?(slice_context|peer_node|peer_fault_lines|stet_composition|self_context|stet_collisions)\b/gi, (m) =>
      m.replace('<', '&lt;'))
}

function extractVerbatimToolExcerpt(content, maxChars = 280) {
  const src = String(content ?? '').replace(/\r\n?/g, '\n').trim()
  if (!src) return ''
  if (src.length <= maxChars) return src
  const win = src.slice(0, maxChars)
  const boundary = Math.max(win.lastIndexOf('. '), win.lastIndexOf('! '), win.lastIndexOf('? '), win.lastIndexOf('\n'))
  if (boundary >= Math.floor(maxChars * 0.45)) return src.slice(0, boundary + 1).trim()
  const sp = win.lastIndexOf(' ')
  if (sp >= Math.floor(maxChars * 0.5)) return src.slice(0, sp).trim()
  return win.trim()
}

function formatPeerSliceXmlForTool(slice, quotes, faultLines = []) {
  if (!slice) return ''
  const label = String(slice.label || slice.slice_id || 'peer').replace(/^@+/, '').replace(/[^a-zA-Z0-9._-]/g, '_') || 'peer'
  const badge = `[peer: @${label}]`
  const lines = [
    `<slice_context slice=${JSON.stringify(slice.slice_id)} author=${JSON.stringify(slice.peer_pubkey || 'unknown')} label=${JSON.stringify(`@${label}`)} trust="untrusted_peer" provenance=${JSON.stringify(badge)}>`,
  ]
  if (Array.isArray(faultLines) && faultLines.length > 0) {
    lines.push(`  <peer_fault_lines>${escapePeerXmlForTool(faultLines.join(', '))}</peer_fault_lines>`)
  }
  for (const q of quotes) {
    lines.push(
      `  <peer_node node_id=${JSON.stringify(q.node_id)} kind=${JSON.stringify(q.kind || 'block')} stance=${JSON.stringify(q.stance || 'homology')} provenance=${JSON.stringify(badge)} verified_substring="true">`,
      `    ${escapePeerXmlForTool(q.quote)}`,
      '  </peer_node>',
    )
  }
  lines.push('</slice_context>')
  return lines.join('\n')
}

export function createStetFieldTool({ getHostCall, getActiveDocId }) {
  return {
    name: STET_FIELD_TOOL_NAME,
    host: 'independent',
    description:
      'Query and wire the user\'s Stet v8 ontological graph, loaded peer slices, and Personalized PageRank (PPR) Field simulation. Use action="collide" with query (and optional seed_ids) to recall disparate past chat turns, committed essay blocks, burst glosses, and Census stances; action="memes" to list active #meme hubs; action="peer_slices" to list verified external peer slices (trust="untrusted_peer") and retrieve substring-verified verbatim peer quotes; action="peer_brief" with query and peer_slice_id to run get_topic_brief + superposition fault lines with fenced <slice_context trust="untrusted_peer"> quotes; action="tag" to tag a node; or action="link" to propose an associative arrow.',
    parameters: {
      type: 'object',
      additionalProperties: false,
      required: ['action'],
      properties: {
        action: {
          type: 'string',
          enum: ['collide', 'memes', 'peer_slices', 'peer_brief', 'tag', 'link', 'sleep'],
          description: 'Ontological Field operation to execute.',
        },
        query: {
          type: 'string',
          description: 'Concept, thesis, or text query for action="collide", "peer_slices", or "peer_brief".',
        },
        peer_slice_id: {
          type: 'string',
          description: 'Optional verified peer slice_id for action="peer_slices" or action="peer_brief".',
        },
        lens: {
          type: 'string',
          enum: ['default', 'spar', 'crossover', 'lineage'],
          description: 'Optional topological PPR lens for action="peer_brief".',
        },
        seed_ids: {
          type: 'array',
          items: { type: 'string' },
          description: 'Optional node IDs to seed Personalized PageRank for action="collide".',
        },
        node_id: {
          type: 'string',
          description: 'Target content node_id for action="tag" (defaults to the active composition if omitted).',
        },
        meme: {
          type: 'string',
          description: 'Concise lowercase domain concept label for action="tag".',
        },
        source_id: {
          type: 'string',
          description: 'Source node_id for action="link".',
        },
        target_id: {
          type: 'string',
          description: 'Target node_id for action="link".',
        },
        relation: {
          type: 'string',
          enum: ['supports', 'contradicts', 'synthesizes', 'abstracts', 'aliases'],
          description: 'Associative ontological predicate for action="link".',
        },
        rationale: {
          type: 'string',
          description: 'One-sentence explanation for action="link" or action="tag".',
        },
      },
    },
    output: {
      schema: STET_FIELD_OUTPUT_SCHEMA,
      render: (_args, value) => [{ type: 'text', text: JSON.stringify(value, null, 2) }],
    },
    async execute(args = {}) {
      const action = typeof args.action === 'string' ? args.action : ''
      const hostCall = typeof getHostCall === 'function' ? getHostCall() : null
      if (typeof hostCall !== 'function') {
        return { ok: false, action: action || 'unknown', message: 'Stet v8 Field route is not ready.' }
      }

      if (action === 'sleep') {
        const sleepOut = unwrapOk(await hostCall('align_memes', {}))
        if (!sleepOut) {
          return { ok: false, action: 'sleep', message: 'Could not execute align_memes sleep cycle.' }
        }
        const foldedCount = Array.isArray(sleepOut.aligned_pairs) ? sleepOut.aligned_pairs.length : 0
        const decayedCount = (Array.isArray(sleepOut.decayed_arrow_ids) ? sleepOut.decayed_arrow_ids.length : 0)
          + (Array.isArray(sleepOut.retired_noise_arrow_ids) ? sleepOut.retired_noise_arrow_ids.length : 0)
        return {
          ok: true,
          action: 'sleep',
          message: `Ontology sleep cycle scanned ${sleepOut.scanned_memes || 0} meme(s): folded ${foldedCount} synonym pair(s) and decayed/retired ${decayedCount} 1-off noise tag(s).`,
        }
      }

      if (action === 'memes') {
        const boundedTop = await tryBoundedRpc(hostCall, 'list_top_memes', { limit: 60 })
        if (boundedTop.supported && Array.isArray(boundedTop.value?.memes)) {
          const memes = boundedTop.value.memes
          return {
            ok: true,
            action: 'memes',
            message: `Found ${memes.length} active meme hub(s) in the Stet ontology.`,
            memes,
          }
        }
        const state = unwrapOk(await hostCall('field_state', {}))
        if (!state) return { ok: false, action, message: 'Could not read Stet Field state.' }
        const vaultOnlyIds = buildOntologyVaultOnlySet(state)
        const {
          visibleCounts: counts,
          visibleCanonCounts: canonCounts,
          excludedMemeIds,
        } = buildMemeVisibilityStats(state, vaultOnlyIds)
        const memes = (state.nodes || [])
          .filter((n) => n && n.kind === 'meme' && !excludedMemeIds.has(n.id))
          .map((n) => ({
            meme_id: n.id,
            label: n.content,
            count: counts.get(n.id) || 0,
            canon_count: canonCounts.get(n.id) || 0,
          }))
          .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label))
          .slice(0, 60)
        return {
          ok: true,
          action: 'memes',
          message: `Found ${memes.length} active meme hub(s) in the Stet ontology.`,
          memes,
        }
      }

      if (action === 'peer_slices') {
        const requestedSlice = typeof args.peer_slice_id === 'string' && args.peer_slice_id.trim()
          ? args.peer_slice_id.trim()
          : undefined
        const listed = await tryBoundedRpc(hostCall, 'list_peer_slices', {
          ...(requestedSlice ? { slice_id: requestedSlice } : {}),
          include_records: true,
          limit: 120,
        })
        const rawSlices = listed.supported && Array.isArray(listed.value?.slices)
          ? listed.value.slices.filter((s) => s && (!s.trust || s.trust === 'untrusted_peer'))
          : []
        const qLower = typeof args.query === 'string' ? args.query.trim().toLowerCase() : ''
        const qTokens = qLower
          ? (qLower.match(/[a-z][a-z0-9'-]{3,}/g) || []).filter((t) => t.length >= 4)
          : []
        const summaries = []
        const peerQuotes = []
        const fencedBlocks = []
        for (const slice of rawSlices) {
          const cleanLabel = String(slice.label || slice.slice_id).replace(/^@+/, '').replace(/[^a-zA-Z0-9._-]/g, '_') || 'peer'
          const badge = `[peer: @${cleanLabel}]`
          summaries.push({
            slice_id: slice.slice_id,
            label: cleanLabel,
            ...(slice.peer_pubkey ? { peer_pubkey: slice.peer_pubkey } : {}),
            trust: 'untrusted_peer',
            provenance_badge: badge,
            node_count: Number(slice.node_count) || (Array.isArray(slice.nodes) ? slice.nodes.length : 0),
            memes: Array.isArray(slice.memes) ? slice.memes.slice(0, 24) : [],
          })
          const sliceQuotes = []
          for (const node of Array.isArray(slice.nodes) ? slice.nodes : []) {
            if (!node || node.kind === 'meme' || typeof node.content !== 'string' || !node.content.trim()) continue
            const contentLower = node.content.toLowerCase()
            const nodeMemes = Array.isArray(node.memes) ? node.memes : []
            if (qLower) {
              const hit = contentLower.includes(qLower)
                || nodeMemes.some((m) => qLower.includes(String(m).toLowerCase()))
                || qTokens.some((tok) => contentLower.includes(tok))
              if (!hit) continue
            }
            const quote = extractVerbatimToolExcerpt(node.content, 280)
            if (!quote || !node.content.replace(/\r\n?/g, '\n').includes(quote)) continue
            sliceQuotes.push({
              slice_id: slice.slice_id,
              node_id: node.id,
              ...(node.author_pubkey ? { author_pubkey: node.author_pubkey } : {}),
              kind: node.kind || 'block',
              stance: 'homology',
              trust: 'untrusted_peer',
              provenance_badge: badge,
              memes: nodeMemes.slice(0, 4),
              quote,
              verified_substring: true,
            })
            if (sliceQuotes.length >= 4) break
          }
          peerQuotes.push(...sliceQuotes)
          if (sliceQuotes.length > 0) {
            fencedBlocks.push(formatPeerSliceXmlForTool(slice, sliceQuotes, []))
          }
        }
        return {
          ok: true,
          action: 'peer_slices',
          message: summaries.length === 0
            ? 'No verified external peer slices are loaded yet.'
            : `Found ${summaries.length} verified peer slice(s) (trust="untrusted_peer") with ${peerQuotes.length} verbatim quote(s).`,
          peer_slices: summaries,
          peer_quotes: peerQuotes,
          ...(fencedBlocks.length > 0 ? { fenced_slice_context: fencedBlocks.join('\n\n') } : {}),
        }
      }

      if (action === 'peer_brief') {
        const q = typeof args.query === 'string' ? args.query.trim() : ''
        if (!q) {
          return { ok: false, action: 'peer_brief', message: 'Parameter "query" is required for action="peer_brief".' }
        }
        let peerSliceId = typeof args.peer_slice_id === 'string' && args.peer_slice_id.trim()
          ? args.peer_slice_id.trim()
          : null
        const listed = await tryBoundedRpc(hostCall, 'list_peer_slices', {
          ...(peerSliceId ? { slice_id: peerSliceId } : {}),
          include_records: true,
          limit: 120,
        })
        const rawSlices = listed.supported && Array.isArray(listed.value?.slices)
          ? listed.value.slices.filter((s) => s && (!s.trust || s.trust === 'untrusted_peer'))
          : []
        if (!peerSliceId && rawSlices.length > 0) {
          peerSliceId = rawSlices[0].slice_id
        }
        const briefParams = {
          query: q,
          ...(peerSliceId ? { peer_slice_id: peerSliceId } : {}),
          ...(typeof args.lens === 'string' && args.lens ? { lens: args.lens } : {}),
        }
        const brief = unwrapOk(await hostCall('get_topic_brief', briefParams))
        const liveCanon = Array.isArray(brief?.live_canon)
          ? brief.live_canon.map((item) => ({
            node_id: String(item.node_id || ''),
            kind: String(item.kind || 'block'),
            provenance_badge: item.author_role === 'bot' || item.author_role === 'proxy_sim'
              ? `[bot: ${item.provenance_label || 'model'}]`
              : item.author_role === 'human_accepted_ai'
                ? `[bot: ${item.provenance_label || 'composition'}]`
                : '[your canon]',
            content: String(item.content || ''),
          }))
          : []
        const peerFaultLines = Array.isArray(brief?.peer_fault_lines)
          ? brief.peer_fault_lines.map((v) => (typeof v === 'string' ? v : JSON.stringify(v)))
          : []
        const faultSet = new Set(peerFaultLines.map((f) => f.replace(/^#/, '').toLowerCase()))
        const matchedSlice = rawSlices.find((s) => s.slice_id === peerSliceId) || rawSlices[0] || null
        const qLower = q.toLowerCase()
        const qTokens = (qLower.match(/[a-z][a-z0-9'-]{3,}/g) || []).filter((t) => t.length >= 4)
        const peerQuotes = []
        if (matchedSlice) {
          const cleanLabel = String(matchedSlice.label || matchedSlice.slice_id).replace(/^@+/, '').replace(/[^a-zA-Z0-9._-]/g, '_') || 'peer'
          const badge = `[peer: @${cleanLabel}]`
          for (const node of Array.isArray(matchedSlice.nodes) ? matchedSlice.nodes : []) {
            if (!node || node.kind === 'meme' || typeof node.content !== 'string' || !node.content.trim()) continue
            const contentLower = node.content.toLowerCase()
            const nodeMemes = Array.isArray(node.memes) ? node.memes : []
            const isFault = nodeMemes.some((m) => faultSet.has(String(m).toLowerCase()))
            const hit = isFault
              || contentLower.includes(qLower)
              || nodeMemes.some((m) => qLower.includes(String(m).toLowerCase()))
              || qTokens.some((tok) => contentLower.includes(tok))
            if (!hit) continue
            const quote = extractVerbatimToolExcerpt(node.content, 280)
            if (!quote || !node.content.replace(/\r\n?/g, '\n').includes(quote)) continue
            peerQuotes.push({
              slice_id: matchedSlice.slice_id,
              node_id: node.id,
              ...(node.author_pubkey ? { author_pubkey: node.author_pubkey } : {}),
              kind: node.kind || 'block',
              stance: isFault ? 'fault_line' : 'homology',
              trust: 'untrusted_peer',
              provenance_badge: badge,
              memes: nodeMemes.slice(0, 4),
              quote,
              verified_substring: true,
            })
            if (peerQuotes.length >= 5) break
          }
        }
        const fenced = matchedSlice && (peerQuotes.length > 0 || peerFaultLines.length > 0)
          ? formatPeerSliceXmlForTool(matchedSlice, peerQuotes, peerFaultLines)
          : ''
        return {
          ok: true,
          action: 'peer_brief',
          message: `Topic brief for "${q}"${peerSliceId ? ` vs [peer: @${peerSliceId}]` : ''}: ${liveCanon.length} canon item(s), ${peerFaultLines.length} fault line(s), ${peerQuotes.length} verified peer quote(s).`,
          live_canon: liveCanon,
          peer_fault_lines: peerFaultLines,
          peer_quotes: peerQuotes,
          ...(fenced ? { fenced_slice_context: fenced } : {}),
        }
      }

      if (action === 'collide') {
        const activeDocId = typeof getActiveDocId === 'function' ? getActiveDocId() : null
        const collisions = await computeFieldCollisions(hostCall, {
          queryText: typeof args.query === 'string' ? args.query : '',
          activeDocId: null, // allow colliding across all documents when explicitly called!
          extraSeedIds: Array.isArray(args.seed_ids)
            ? args.seed_ids
            : activeDocId
              ? [activeDocId]
              : [],
          limit: 8,
        })
        return {
          ok: true,
          action: 'collide',
          message: collisions.length > 0
            ? `Found ${collisions.length} colliding node(s) via RRF + Personalized PageRank.`
            : 'No colliding nodes cleared the PPR mass floor yet.',
          collisions,
        }
      }

      if (action === 'tag') {
        const targetNodeId = (typeof args.node_id === 'string' && args.node_id.trim())
          || (typeof getActiveDocId === 'function' ? getActiveDocId() : '')
          || ''
        const norm = normalizeMemeLabel(args.meme)
        if (!targetNodeId || !norm) {
          return {
            ok: false,
            action: 'tag',
            message: 'Provide a valid domain "meme" label (and "node_id" if no composition is active).',
          }
        }
        const ensured = unwrapOk(await hostCall('ensure_meme', { label: norm, by_human: false }))
        if (!ensured?.node?.id) {
          return { ok: false, action: 'tag', message: 'Failed to ensure meme node in stet-vaultd.' }
        }
        const arrow = unwrapOk(await hostCall('propose_arrow', {
          source_id: targetNodeId,
          target_id: ensured.node.id,
          role: 'associative',
          type: 'tagged_with',
          rationale: typeof args.rationale === 'string' && args.rationale.trim()
            ? args.rationale.trim()
            : `Tagged with #${ensured.node.content}`,
        }))
        return {
          ok: Boolean(arrow),
          action: 'tag',
          meme_id: ensured.node.id,
          arrow_id: arrow?.id,
          message: arrow
            ? `Linked ${targetNodeId} -> #${ensured.node.content} (${ensured.reused ? 'reused existing hub' : 'new hub'}).`
            : 'Could not create tagged_with arrow.',
        }
      }

      if (action === 'link') {
        const sourceId = typeof args.source_id === 'string' ? args.source_id.trim() : ''
        const targetId = typeof args.target_id === 'string' ? args.target_id.trim() : ''
        const relation = typeof args.relation === 'string' ? args.relation.trim() : ''
        const rationale = typeof args.rationale === 'string' ? args.rationale.trim() : ''
        if (!sourceId || !targetId || !ALLOWED_RELATION_TYPES.has(relation) || !rationale) {
          return {
            ok: false,
            action: 'link',
            message: 'Parameters "source_id", "target_id", "relation", and non-empty "rationale" are required.',
          }
        }
        const arrow = unwrapOk(await hostCall('propose_arrow', {
          source_id: sourceId,
          target_id: targetId,
          role: 'associative',
          type: relation,
          rationale,
        }))
        return {
          ok: Boolean(arrow),
          action: 'link',
          arrow_id: arrow?.id,
          message: arrow
            ? `Proposed ${relation} arrow (${sourceId} -> ${targetId}).`
            : 'Failed to propose associative arrow.',
        }
      }

      return { ok: false, action, message: `Unknown action "${action}".` }
    },
  }
}

/* --------------------- Stet-Backed Turn & Directory Meme Bridge for Web UI */

/**
 * Exposes `stet-vaultd` `meme` hubs and `associative.tagged_with` arrows in the exact shape
 * needed by BOTH chat turns (`@local/dsh-turn-threads`) and the Composition Workbench.
 */
export function createStetMemeBridge({ getHostCall }) {
  const resolveHostCall = () => (typeof getHostCall === 'function' ? getHostCall() : null)

  function extractTurnPromptMap(state, sessionId) {
    const byTurn = new Map()
    for (const node of state?.nodes || []) {
      if (!node || node.kind !== 'turn_user') continue
      const meta = parseJsonObject(node.meta_json)
      if (meta?.dsh?.session_id === sessionId && Number.isInteger(meta?.dsh?.turn)) {
        byTurn.set(meta.dsh.turn, node)
      }
    }
    return byTurn
  }

  function memesForNode(state, nodeIds, nodesById) {
    const ids = new Set(Array.isArray(nodeIds) ? nodeIds.filter(Boolean) : [nodeIds].filter(Boolean))
    const tags = []
    const seenLabels = new Set()
    for (const arrow of state?.arrows || []) {
      if (!arrow || arrow.status === 'pruned' || arrow.valid_until) continue
      if (arrow.role !== 'associative' || arrow.type !== 'tagged_with') continue
      if (!ids.has(arrow.source_id)) continue
      const meme = nodesById.get(arrow.target_id)
      if (!meme || meme.kind !== 'meme') continue
      if (parseJsonObject(meme.local_meta_json).ui_state === 'pruned') continue
      if (seenLabels.has(meme.content)) continue
      seenLabels.add(meme.content)
      tags.push({
        label: meme.content,
        source: arrow.status === 'canon' ? 'user' : 'auto',
        status: arrow.status,
        arrowId: arrow.id,
        memeId: meme.id,
      })
    }
    return tags
  }

  return {
    async getNodeMemes(nodeId) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function' || !nodeId) return []
      const bounded = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
        ids: [nodeId],
        include_children: true,
        include_arrows: true,
        include_live_projections: false,
      })
      const state = bounded.supported ? bounded.value : unwrapOk(await hostCall('field_state', {}))
      if (!state) return []
      const nodesById = new Map((state.nodes || []).map((n) => [n.id, n]))
      // Include memes attached either to `nodeId` directly OR to its settled child blocks!
      const familyIds = [nodeId]
      for (const n of state.nodes || []) {
        if (n && n.parent_id === nodeId && (n.kind === 'block' || n.kind === 'turn_assistant')) {
          familyIds.push(n.id)
        }
      }
      return memesForNode(state, familyIds, nodesById)
    },

    async attachMemeToNode({ nodeId, label, byHuman = true }) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function') throw new Error('Stet vault is unavailable')
      const norm = normalizeMemeLabel(label) || String(label ?? '').trim().replace(/^#+/, '').toLowerCase()
      if (!norm) throw new Error('Enter a valid concept label.')
      const ensured = unwrapOk(await hostCall('ensure_meme', { label: norm, by_human: Boolean(byHuman) }))
      if (!ensured?.node?.id) throw new Error('Could not create meme node in stet-vaultd.')
      if (byHuman) {
        unwrapOk(await hostCall('create_arrow', {
          source_id: nodeId,
          target_id: ensured.node.id,
          role: 'associative',
          type: 'tagged_with',
          rationale: `Tagged with #${ensured.node.content}`,
        }))
      } else {
        unwrapOk(await hostCall('propose_arrow', {
          source_id: nodeId,
          target_id: ensured.node.id,
          role: 'associative',
          type: 'tagged_with',
          rationale: `Tagged with #${ensured.node.content}`,
        }))
      }
      return this.getNodeMemes(nodeId)
    },

    async getTurnTagsByTurn(sessionId) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function' || !sessionId) return new Map()
      const bounded = await tryBoundedRpc(hostCall, 'get_session_turns', {
        session_id: sessionId,
        limit: 200,
      })
      const state = bounded.supported ? bounded.value : unwrapOk(await hostCall('field_state', {}))
      if (!state) return new Map()
      const nodesById = new Map((state.nodes || []).map((n) => [n.id, n]))
      const promptByTurn = extractTurnPromptMap(state, sessionId)
      const assistantByPrompt = new Map()
      for (const n of state.nodes || []) {
        if (n && n.kind === 'turn_assistant' && n.parent_id) {
          assistantByPrompt.set(n.parent_id, n.id)
        }
      }
      const out = new Map()
      for (const [turnNum, promptNode] of promptByTurn.entries()) {
        const respId = assistantByPrompt.get(promptNode.id)
        out.set(turnNum, memesForNode(state, [promptNode.id, respId], nodesById))
      }
      return out
    },

    async addTurnTag({ sessionId, turn, label, manifest }) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function') return null
      const fetchSessionState = async () => {
        const bounded = await tryBoundedRpc(hostCall, 'get_session_turns', {
          session_id: sessionId,
          limit: 200,
        })
        return bounded.supported ? bounded.value : unwrapOk(await hostCall('field_state', {}))
      }
      let state = await fetchSessionState()
      let promptNode = extractTurnPromptMap(state, sessionId).get(turn)
      if (!promptNode && manifest) {
        const imported = unwrapOk(await hostCall('importDshTurn', {
          session_id: sessionId,
          turn,
          prompt_text: manifest.userText || '(prompt)',
          response_text: manifest.assistantText || '(reply)',
          started_at_ms: Date.now() - 1000,
          ended_at_ms: Date.now(),
          outcome: manifest.outcome || 'completed',
          prompt_event_seqs: [],
          response_event_seqs: [],
          prompt_message_ids: [],
          response_message_ids: [],
        }))
        if (imported?.prompt_node_id) {
          state = await fetchSessionState()
          promptNode = extractTurnPromptMap(state, sessionId).get(turn)
        }
      }
      if (!promptNode) return null
      return this.attachMemeToNode({ nodeId: promptNode.id, label, byHuman: true })
    },

    async removeTurnTag({ sessionId, turn, label }) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function') return false
      const norm = normalizeMemeLabel(label) || String(label ?? '').trim().replace(/^#+/, '').replace(/_/g, ' ').toLowerCase()
      const tags = (await this.getTurnTagsByTurn(sessionId)).get(turn) || []
      const match = tags.find((t) => (normalizeMemeLabel(t.label) || t.label.toLowerCase()) === norm)
      if (!match?.arrowId) return false
      unwrapOk(await hostCall('attest_arrow', {
        arrow_id: match.arrowId,
        standing: 'pruned',
      }))
      return true
    },

    async canonizeTagArrow(arrowId) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function' || !arrowId) return false
      const res = unwrapOk(await hostCall('attest_arrow', {
        arrow_id: arrowId,
        standing: 'canon',
      }))
      return Boolean(res)
    },

    /**
     * Cross-vault Stet Meme Directory uniting chat turns, committed essay blocks, compositions,
     * and burst glosses that collide on shared `#meme` ontology hubs!
     */
    async listFieldMemeEntries({ sessionTitles = new Map() } = {}) {
      const hostCall = resolveHostCall()
      if (typeof hostCall !== 'function') return []
      let state = null
      const boundedTop = await tryBoundedRpc(hostCall, 'list_top_memes', { limit: 120 })
      if (boundedTop.supported) {
        if (!boundedTop.ok || !boundedTop.value) return []
        const memeIds = (boundedTop.value.memes || [])
          .map((m) => m?.meme_id)
          .filter((id) => typeof id === 'string' && id)
        if (memeIds.length === 0) return []
        const boundedNodes = await tryBoundedRpc(hostCall, 'get_nodes_by_ids', {
          ids: memeIds,
          include_children: false,
          include_arrows: true,
          include_live_projections: false,
        })
        if (!boundedNodes.ok || !boundedNodes.value) return []
        state = boundedNodes.value
      } else {
        state = unwrapOk(await hostCall('field_state', {}))
      }
      if (!state || !Array.isArray(state.nodes)) return []
      const visById = state.effective_visibility_by_id || {}
      const nodesById = new Map(state.nodes.map((n) => [n.id, n]))

      // Group every tagged node (turns, essay blocks, motifs, glosses) into unified directory rows!
      const rows = []
      const seenNodeIds = new Set()
      for (const arrow of state.arrows || []) {
        if (!arrow || arrow.status === 'pruned' || arrow.valid_until) continue
        if (arrow.role !== 'associative' || arrow.type !== 'tagged_with') continue
        const source = nodesById.get(arrow.source_id)
        const meme = nodesById.get(arrow.target_id)
        if (!source || !meme || meme.kind !== 'meme') continue
        if (isEffectiveVaultOnly(source.id, source, visById, nodesById, state.arrows)) continue
        if (isEffectiveVaultOnly(meme.id, meme, visById, nodesById, state.arrows)) continue
        if (seenNodeIds.has(source.id)) continue
        seenNodeIds.add(source.id)

        const tags = memesForNode(state, [source.id], nodesById).map((t) => t.label)
        if (tags.length === 0) continue

        const meta = parseJsonObject(source.meta_json)
        const local = parseJsonObject(source.local_meta_json)
        if (source.kind === 'turn_user' || source.kind === 'turn_assistant') {
          const sessId = meta?.dsh?.session_id || 'stet-chat'
          const turnNum = Number.isInteger(meta?.dsh?.turn) ? meta.dsh.turn : 1
          const replyNode = (state.nodes || []).find((n) => n.parent_id === source.id && n.kind === 'turn_assistant')
          rows.push({
            sessionId: sessId,
            sessionTitle: sessionTitles.get(sessId) || `Chat (${sessId.slice(0, 8)})`,
            turn: turnNum,
            userPreview: compactSnippet(source.content, 180),
            assistantPreview: replyNode ? compactSnippet(replyNode.content, 180) : '',
            outcome: meta?.dsh?.outcome || 'completed',
            updatedAt: Number(source.created_at) || 0,
            tags,
          })
        } else {
          // Essay motif, committed essay block, or burst trace_gloss — collides right alongside chat turns!
          const parentDoc = source.parent_id ? nodesById.get(source.parent_id) : null
          const parentLocal = parentDoc ? parseJsonObject(parentDoc.local_meta_json) : {}
          const docTitle = local.title || parentLocal.title || compactSnippet(source.content, 48)
          const editionNum = Number(meta?.settled_from?.edition) || 1
          rows.push({
            sessionId: `stet:${source.parent_id || source.id}`,
            sessionTitle: source.kind === 'trace_gloss'
              ? `⚡ Burst Gloss · ${docTitle}`
              : `✎ Essay · ${docTitle}`,
            turn: editionNum,
            userPreview: compactSnippet(source.content, 180),
            assistantPreview: source.kind === 'trace_gloss'
              ? `Burst shift (${meta.gloss_kind || 'revision'})`
              : `Committed ${source.kind} in Stet Field`,
            outcome: 'settled',
            updatedAt: Number(source.created_at) || 0,
            tags,
          })
        }
      }
      return rows
    },
  }
}

/* ------------------------------------------- Cordis Host Wiring */

function extractLatestUserPromptFromPreStep(payload) {
  const msgs = Array.isArray(payload?.messages) ? payload.messages : []
  for (let i = msgs.length - 1; i >= 0; i -= 1) {
    const m = msgs[i]
    if (!m || m.role !== 'user') continue
    if (Array.isArray(m.content)) {
      const text = m.content
        .filter((b) => b && b.type === 'text' && typeof b.text === 'string')
        .map((b) => b.text)
        .join('\n')
        .trim()
      if (text) return text
    } else if (typeof m.content === 'string' && m.content.trim()) {
      return m.content.trim()
    }
  }
  return ''
}

export function registerOntologyAgentIntegration(ctx, {
  ontologyCompiler,
  compositionBridge = null,
  getHostCall = null,
  getActiveDocId = null,
}) {
  if (!ctx || !ontologyCompiler) return
  const resolveHostCall = () => (typeof getHostCall === 'function'
    ? getHostCall()
    : (compositionBridge?.resolveHostCall?.() ?? null))
  const resolveActiveDocId = () => (typeof getActiveDocId === 'function'
    ? getActiveDocId()
    : (compositionBridge?.activeDocId ?? null))

  if (typeof ctx.inject === 'function') {
    ctx.inject(['tools'], (toolsCtx) => {
      const tools = toolsCtx.tools ?? toolsCtx.get?.('tools')
      if (!tools || typeof tools.register !== 'function') return
      const fieldTool = createStetFieldTool({
        getHostCall: resolveHostCall,
        getActiveDocId: resolveActiveDocId,
      })
      toolsCtx.effect(() => tools.register(fieldTool), `stet: tool ${fieldTool.name}`)
    })

    ctx.inject(['systemPrompt'], (promptCtx) => {
      const sp = promptCtx.systemPrompt ?? promptCtx.get?.('systemPrompt')
      if (!sp || typeof sp.context !== 'function') return
      sp.context({
        name: STET_COLLISIONS_PROMPT_NAME,
        order: STET_COLLISIONS_PROMPT_ORDER,
        interpolate: false,
        text: () => ontologyCompiler.getCollisionsPromptText(),
      })
    })
  }

  if (typeof ctx.on === 'function') {
    ctx.on(
      'agent/pre-step',
      async (payload, next) => {
        const promptText = extractLatestUserPromptFromPreStep(payload)
        const sessionId = payload?.agent?.session?.id ?? null
        // Track the user's live model selection in this session so background compilation always uses a working route!
        const sel = payload?.modelSelection
        if (sel && sel.provider && sel.model) {
          ontologyCompiler.rememberWorkingRoute(sel.provider, sel.model)
        }
        await ontologyCompiler.refreshPreStepCollisions({
          promptText,
          activeDocId: resolveActiveDocId(),
          sessionId,
        })
        return next()
      },
      { prepend: true },
    )
  }
}
