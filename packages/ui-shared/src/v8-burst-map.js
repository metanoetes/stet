// Interactive 2D Semantic Meme Graph (`src/v8-burst-map.js`).
//
// Renders a pure `#meme` graph populated from BOTH kept text (drafts, bursts, settled blocks,
// thread turns) AND genuine ghosts (deleted/rewritten negative-space cuts that yield a `#meme`),
// linked by typed `#meme -> #meme` relations — especially `[deleted version] <-- supersedes -- [kept version]`.
//
// Pure layout math (`buildBurstGraphModel`, `computeBurstGraphLayout`) has zero DOM measurement or
// external library dependencies so it runs identically in browsers, Tauri WebView, Vitest, and JSDOM.

import {
  deriveEssayTitle,
  isBurstSnapshotNode,
  isEssayNode,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
} from './v8-field.js'
import { renderCjk } from './cjk-bridge.js'

export const BURST_MAP_STAGE_HEIGHT_KEY = 'dsh.stetV8.burstMapStageHeight'
export const BURST_MAP_MIN_STAGE_HEIGHT = 140
export const BURST_MAP_MAX_STAGE_HEIGHT = 900

export const MEME_STATUS_PALETTE = Object.freeze({
  kept: Object.freeze({
    fill: 'rgba(37, 99, 235, 0.20)',
    stroke: 'rgb(96, 165, 250)',
    badge: '● kept',
    label: 'Kept concept from active text',
    dash: '',
  }),
  ghost: Object.freeze({
    fill: 'rgba(168, 85, 247, 0.16)',
    stroke: 'rgb(217, 70, 239)',
    badge: '✂ ghost',
    label: 'Deleted / abandoned concept (negative-space ghost)',
    dash: '4 3',
  }),
  superseded: Object.freeze({
    fill: 'rgba(192, 132, 252, 0.14)',
    stroke: 'rgb(192, 132, 252)',
    badge: '↶ superseded',
    label: 'Earlier concept superseded by a kept revision',
    dash: '4 2',
  }),
  revised: Object.freeze({
    fill: 'rgba(16, 185, 129, 0.18)',
    stroke: 'rgb(52, 211, 153)',
    badge: '↺ revised',
    label: 'Concept cut and kept across revisions',
    dash: '',
  }),
  thread: Object.freeze({
    fill: 'rgba(14, 165, 233, 0.16)',
    stroke: 'rgb(56, 189, 248)',
    badge: '◆ thread',
    label: 'Concept from thread prompts (not yet landed in draft)',
    dash: '3 2',
  }),
})

// Kept exported for backward compatibility with callers inspecting burst telemetry metadata.
export const POSTURE_PALETTE = Object.freeze({
  rollover: Object.freeze({
    fill: 'rgba(16, 185, 129, 0.22)',
    stroke: 'rgb(52, 211, 153)',
    badge: '⚡ rollover',
    label: 'High-fluency rollover typing',
  }),
  fluent: Object.freeze({
    fill: 'rgba(59, 130, 246, 0.20)',
    stroke: 'rgb(122, 170, 255)',
    badge: '● fluent',
    label: 'Steady forward burst',
  }),
  revision: Object.freeze({
    fill: 'rgba(245, 158, 11, 0.22)',
    stroke: 'rgb(251, 191, 36)',
    badge: '↺ revision',
    label: 'Mixed insert + delete rewrite',
  }),
  friction: Object.freeze({
    fill: 'rgba(244, 63, 94, 0.22)',
    stroke: 'rgb(251, 113, 133)',
    badge: '▲ friction',
    label: 'High-friction pause/oscillation',
  }),
  cut: Object.freeze({
    fill: 'rgba(168, 85, 247, 0.20)',
    stroke: 'rgb(192, 132, 252)',
    badge: '✂ cut',
    label: 'Negative-space deletion',
  }),
  open: Object.freeze({
    fill: 'rgba(148, 163, 184, 0.16)',
    stroke: 'rgb(203, 213, 225)',
    badge: '◌ live',
    label: 'Open in-progress burst',
  }),
})

export const EDGE_STYLE_BY_TYPE = Object.freeze({
  supersedes: Object.freeze({ stroke: 'rgb(192, 132, 252)', width: 2.0, dash: '4 2', marker: 'supersedes' }),
  supports: Object.freeze({ stroke: 'rgb(52, 211, 153)', width: 1.85, dash: '', marker: 'support' }),
  prefers: Object.freeze({ stroke: 'rgb(52, 211, 153)', width: 1.85, dash: '', marker: 'support' }),
  'stet:entails': Object.freeze({ stroke: 'rgb(212, 175, 55)', width: 1.85, dash: '', marker: 'entails' }),
  'stet:premise_of': Object.freeze({ stroke: 'rgba(147, 197, 253, 0.82)', width: 1.65, dash: '', marker: 'neutral' }),
  'stet:evidence_for': Object.freeze({ stroke: 'rgb(52, 211, 153)', width: 1.7, dash: '', marker: 'support' }),
  contradicts: Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 2.0, dash: '5 3', marker: 'tension' }),
  rejects: Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 1.9, dash: '5 3', marker: 'tension' }),
  'stet:objection_to': Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 1.95, dash: '5 3', marker: 'tension' }),
  'stet:rebuttal_to': Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 1.85, dash: '5 3', marker: 'tension' }),
  'stet:falsifier_of': Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 1.95, dash: '5 3', marker: 'tension' }),
  'stet:concession_on': Object.freeze({ stroke: 'rgb(251, 191, 36)', width: 1.75, dash: '4 3', marker: 'refine' }),
  'stet:refines': Object.freeze({ stroke: 'rgb(251, 191, 36)', width: 1.85, dash: '4 2', marker: 'refine' }),
  synthesizes: Object.freeze({ stroke: 'rgb(250, 204, 21)', width: 1.9, dash: '', marker: 'entails' }),
  abstracts: Object.freeze({ stroke: 'rgb(129, 140, 248)', width: 1.75, dash: '', marker: 'neutral' }),
  aliases: Object.freeze({ stroke: 'rgba(148, 163, 184, 0.72)', width: 1.5, dash: '2 2', marker: 'neutral' }),
})

const MARKER_COLORS = Object.freeze({
  supersedes: 'rgb(192, 132, 252)',
  support: 'rgb(52, 211, 153)',
  entails: 'rgb(212, 175, 55)',
  tension: 'rgb(248, 113, 113)',
  refine: 'rgb(251, 191, 36)',
  neutral: 'rgba(148, 163, 184, 0.85)',
})

function cleanMemeLabel(raw, fallback = '') {
  const s = String(raw ?? '').replace(/^#+\s*/, '').replace(/\s+/g, ' ').trim()
  return s || fallback
}

function shortSnippet(text, max = 26) {
  const clean = String(text ?? '')
    .replace(/^\[cut\]\s*−\s*/i, '− ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!clean) return ''
  return clean.length <= max ? clean : `${clean.slice(0, max - 1).trimEnd()}…`
}

function humanEdgeLabel(type) {
  return String(type || 'relates_to').replace(/^stet:/, '').replace(/_/g, ' ')
}

function isGhostTaggedArrow(arrow, aMeta, witnessSurvived) {
  const wKey = `${arrow.source_id}:${arrow.id}`
  if (witnessSurvived.has(wKey)) return witnessSurvived.get(wKey) === false
  if (aMeta.origin === 'negative_space_cut' || aMeta.survived === false) return true
  if ((Number(arrow.ghost_hits) || 0) > 0 && (Number(arrow.canon_hits) || 0) === 0) return true
  const rat = String(aMeta.rationale || arrow.rationale || '')
  if (/negative-space|ghost cut/i.test(rat)) return true
  return false
}

function extractSourceExcerpt(node, isGhost) {
  if (!node) return ''
  const meta = parseNodeMeta(node)
  if (isBurstSnapshotNode(node)) {
    const b = meta.burst || {}
    if (isGhost) return String(b.deleted_text || node.content || '').trim()
    return String(b.inserted_text || node.content || '').trim()
  }
  return String(node.content || '').trim()
}

function trimPointToBox(fromX, fromY, toX, toY, halfW, halfH) {
  const dx = toX - fromX
  const dy = toY - fromY
  if (Math.abs(dx) < 1e-4 && Math.abs(dy) < 1e-4) return { x: fromX, y: fromY }
  const tx = Math.abs(dx) > 1e-4 ? halfW / Math.abs(dx) : Infinity
  const ty = Math.abs(dy) > 1e-4 ? halfH / Math.abs(dy) : Infinity
  const t = Math.min(1, Math.min(tx, ty))
  return {
    x: fromX + dx * t,
    y: fromY + dy * t,
  }
}

/**
 * Extract a pure `#meme` graph model from `fieldState`, optional `burstGraphData` (`burst_graph`),
 * and optional `sessionTurns` (`get_session_turns`), scoped cleanly to `docId` (and/or the active
 * thread session).
 *
 * - Nodes are strictly `#meme` nodes populated from kept text AND genuine ghosts (deleted/rewritten
 *   negative-space cuts or rejected turns that yielded a `#meme`).
 * - Edges are strictly `#meme -> #meme` relations (`supersedes`, `contradicts`, `supports`,
 *   `stet:refines`, `stet:entails`, etc.), including backward-compatible inferred `supersedes`
 *   edges (`[deleted version] <-- supersedes -- [kept version]`) derived from rewrite bursts/blocks.
 */
export function buildBurstGraphModel(
  fieldState,
  burstGraphData = null,
  docId = null,
  sessionTurns = null,
  extraDocNode = null,
) {
  const allNodes = Array.isArray(fieldState?.nodes) ? fieldState.nodes : []
  const allArrows = Array.isArray(fieldState?.arrows) ? fieldState.arrows : []
  const rpcBursts = Array.isArray(burstGraphData?.burst_nodes) ? burstGraphData.burst_nodes : []
  const rpcMemes = Array.isArray(burstGraphData?.meme_nodes) ? burstGraphData.meme_nodes : []
  const rpcBlocks = Array.isArray(burstGraphData?.block_nodes) ? burstGraphData.block_nodes : []
  const rpcPrompts = Array.isArray(burstGraphData?.prompt_nodes) ? burstGraphData.prompt_nodes : []
  const sessionTurnNodes = Array.isArray(sessionTurns?.nodes) ? sessionTurns.nodes : []
  const sessionTurnArrows = Array.isArray(sessionTurns?.arrows) ? sessionTurns.arrows : []
  const rpcMemePromptHits = burstGraphData?.meme_prompt_hits && typeof burstGraphData.meme_prompt_hits === 'object'
    ? burstGraphData.meme_prompt_hits
    : {}
  const rpcArrows = Array.isArray(burstGraphData?.arrows) ? burstGraphData.arrows : []
  const witnesses = Array.isArray(burstGraphData?.witnesses) ? burstGraphData.witnesses : []
  const dpoPairs = Array.isArray(burstGraphData?.dpo_pairs)
    ? burstGraphData.dpo_pairs
    : (Array.isArray(fieldState?.dpo_pairs) ? fieldState.dpo_pairs : [])

  const nodesById = new Map()
  for (const n of [
    ...allNodes,
    ...rpcBursts,
    ...rpcMemes,
    ...rpcBlocks,
    ...rpcPrompts,
    ...sessionTurnNodes,
    ...(extraDocNode ? [extraDocNode] : []),
  ]) {
    if (n && typeof n.id === 'string') nodesById.set(n.id, n)
  }

  const arrowsById = new Map()
  for (const a of [...allArrows, ...rpcArrows, ...sessionTurnArrows]) {
    if (a && typeof a.id === 'string' && a.status !== 'pruned') arrowsById.set(a.id, a)
  }

  // Document picker list (for full non-panel mode)
  const burstCountByDoc = new Map()
  for (const n of nodesById.values()) {
    if (isBurstSnapshotNode(n) && n.parent_id) {
      burstCountByDoc.set(n.parent_id, (burstCountByDoc.get(n.parent_id) || 0) + 1)
    }
  }
  const documents = []
  for (const n of nodesById.values()) {
    if (!n.parent_id && (isEssayNode(n) || burstCountByDoc.has(n.id))) {
      const local = parseLocalMeta(n)
      documents.push({
        id: n.id,
        title: deriveEssayTitle(n.content, local.title || 'Untitled essay'),
        burstCount: burstCountByDoc.get(n.id) || 0,
      })
    }
  }

  const scopedDocId = docId && docId !== 'all' ? docId : null
  const isAllDocsMode = docId === 'all' || (!scopedDocId && sessionTurns === null)

  // 1. Identify in-scope provenance sources (bursts, blocks, turns) — never rendered as canvas nodes.
  const bursts = []
  if (scopedDocId || isAllDocsMode) {
    for (const n of nodesById.values()) {
      if (!isBurstSnapshotNode(n)) continue
      if (scopedDocId && n.parent_id !== scopedDocId) continue
      const meta = parseNodeMeta(n)
      const b = meta.burst || {}
      const posture = POSTURE_PALETTE[b.posture]
        ? b.posture
        : (b.high_friction ? 'friction' : b.is_revision ? 'revision' : 'fluent')
      bursts.push({
        id: n.id,
        node: n,
        docId: n.parent_id || b.burst_doc_id || '',
        ord: Number.isFinite(Number(b.burst_ord)) ? Number(b.burst_ord) : bursts.length,
        blockId: b.block_id || 'b_0',
        posture,
        closeReason: b.close_reason || 'pause',
        charsInserted: Number(b.chars_inserted) || 0,
        charsDeleted: Number(b.chars_deleted) || 0,
        durationMs: Number(b.duration_ms) || 0,
        highFriction: Boolean(b.high_friction),
        isRevision: Boolean(b.is_revision),
        insertedText: typeof b.inserted_text === 'string' ? b.inserted_text : '',
        deletedText: typeof b.deleted_text === 'string' ? b.deleted_text : '',
        content: n.content || '',
        createdAt: Number(n.created_at) || 0,
      })
    }
    bursts.sort((a, b) => a.createdAt - b.createdAt || a.ord - b.ord || a.id.localeCompare(b.id))
  }
  const burstById = new Map(bursts.map((b) => [b.id, b]))

  const blockIds = new Set()
  if (scopedDocId || isAllDocsMode) {
    for (const n of nodesById.values()) {
      if (n.kind !== 'block' && n.kind !== 'trace_gloss') continue
      const meta = parseNodeMeta(n)
      if (meta.census_role === 'prompt' || meta.census_role === 'option') continue
      if (scopedDocId && n.parent_id !== scopedDocId) continue
      blockIds.add(n.id)
    }
  }

  const turnIds = new Set()
  for (const n of sessionTurnNodes) {
    if (n && typeof n.id === 'string' && (n.kind === 'turn_user' || n.kind === 'turn_assistant')) {
      turnIds.add(n.id)
    }
  }
  if (scopedDocId || isAllDocsMode) {
    for (const p of rpcPrompts) {
      if (p && typeof p.id === 'string' && (p.kind === 'turn_user' || p.kind === 'turn_assistant')) {
        turnIds.add(p.id)
      }
    }
  }

  const focalSourceIds = new Set([...burstById.keys(), ...blockIds, ...turnIds])
  if (scopedDocId) focalSourceIds.add(scopedDocId)

  // Witness survival lookup `(content_node_id:arrow_id) -> survived`
  const witnessSurvived = new Map()
  for (const w of witnesses) {
    if (w && typeof w.content_node_id === 'string' && typeof w.arrow_id === 'string') {
      witnessSurvived.set(`${w.content_node_id}:${w.arrow_id}`, Boolean(w.survived))
    }
  }

  // Track superseded bursts/blocks and rejected turns so memes that ONLY survived in an older
  // superseded version are classified accurately as superseded/ghost rather than live canon!
  const supersededSourceIds = new Set()
  const rejectedTurnIds = new Set()
  const sourceRewritePairs = [] // { newerId, olderId, kind }
  for (const arrow of arrowsById.values()) {
    if (arrow.valid_until) continue
    if (
      arrow.type === 'supersedes'
      && focalSourceIds.has(arrow.source_id)
      && focalSourceIds.has(arrow.target_id)
    ) {
      supersededSourceIds.add(arrow.target_id)
      sourceRewritePairs.push({ newerId: arrow.source_id, olderId: arrow.target_id, kind: 'supersedes' })
    } else if (
      arrow.type === 'forks_from'
      && burstById.has(arrow.source_id)
      && burstById.has(arrow.target_id)
    ) {
      sourceRewritePairs.push({ newerId: arrow.source_id, olderId: arrow.target_id, kind: 'forks_from' })
    } else if (
      (arrow.type === 'rejects' || arrow.type === 'stet:refines')
      && turnIds.has(arrow.source_id)
      && turnIds.has(arrow.target_id)
    ) {
      if (arrow.type === 'rejects') rejectedTurnIds.add(arrow.target_id)
      sourceRewritePairs.push({ newerId: arrow.source_id, olderId: arrow.target_id, kind: arrow.type })
    }
  }

  // 2. Collect all `#meme` nodes in scope (populated from BOTH kept text AND ghosts!).
  const memeIdSet = new Set()
  for (const n of sessionTurnNodes) {
    if (n && typeof n.id === 'string' && n.kind === 'meme') memeIdSet.add(n.id)
  }
  if (scopedDocId || isAllDocsMode) {
    for (const n of rpcMemes) {
      if (n && typeof n.id === 'string' && n.kind === 'meme') memeIdSet.add(n.id)
    }
  }

  // Also collect `#meme` nodes directly tagged from any focal source node
  for (const arrow of arrowsById.values()) {
    if (arrow.valid_until) continue
    const srcFocal = focalSourceIds.has(arrow.source_id)
    const dstFocal = focalSourceIds.has(arrow.target_id)
    if (!srcFocal && !dstFocal) continue
    const srcNode = nodesById.get(arrow.source_id)
    const dstNode = nodesById.get(arrow.target_id)
    if (srcNode?.kind === 'meme') memeIdSet.add(srcNode.id)
    if (dstNode?.kind === 'meme') memeIdSet.add(dstNode.id)
  }

  // Global fallback when viewing `'all'` without focal bursts/blocks
  if (isAllDocsMode && memeIdSet.size === 0) {
    for (const n of allNodes) {
      if (n && typeof n.id === 'string' && n.kind === 'meme') memeIdSet.add(n.id)
    }
  }

  // Pull in 1-hop `#meme` endpoints connected via `supersedes` (so deleted/ghost versions
  // replaced by an in-scope kept meme always appear alongside it!)
  if (memeIdSet.size > 0) {
    const extraMemeIds = []
    for (const arrow of arrowsById.values()) {
      if (arrow.valid_until || arrow.type !== 'supersedes') continue
      const srcIn = memeIdSet.has(arrow.source_id)
      const dstIn = memeIdSet.has(arrow.target_id)
      if (srcIn && !dstIn) {
        const dstNode = nodesById.get(arrow.target_id)
        if (dstNode?.kind === 'meme') extraMemeIds.push(dstNode.id)
      } else if (dstIn && !srcIn) {
        const srcNode = nodesById.get(arrow.source_id)
        if (srcNode?.kind === 'meme') extraMemeIds.push(srcNode.id)
      }
    }
    for (const id of extraMemeIds) memeIdSet.add(id)
  }

  // 3. Tally per-meme kept vs ghost witnesses from sources (`tagged_with`)
  const memeStats = new Map()
  const ensureMemeStat = (id) => {
    let entry = memeStats.get(id)
    if (!entry) {
      entry = {
        liveCanonCount: 0,
        historicalCanonCount: 0,
        ghostCount: 0,
        promptCount: Number(rpcMemePromptHits[id]) || 0,
        hasExplicitPromptHit: Boolean(rpcMemePromptHits[id]),
        keptWitnesses: [],
        ghostWitnesses: [],
        sourceDocIds: new Set(),
        firstSeenAt: Number(nodesById.get(id)?.created_at) || 0,
      }
      memeStats.set(id, entry)
    }
    return entry
  }
  for (const id of memeIdSet) ensureMemeStat(id)

  // Per-source kept vs ghost meme sets (for inferring `supersedes` on pre-existing bursts/rewrites)
  const keptMemesBySource = new Map()
  const ghostMemesBySource = new Map()
  const addToSetMap = (map, key, val) => {
    let list = map.get(key)
    if (!list) {
      list = []
      map.set(key, list)
    }
    if (!list.includes(val)) list.push(val)
  }

  const seenWitnessKey = new Set()
  for (const arrow of arrowsById.values()) {
    if (arrow.valid_until || arrow.type !== 'tagged_with') continue
    if (!focalSourceIds.has(arrow.source_id) || !memeIdSet.has(arrow.target_id)) continue
    const srcNode = nodesById.get(arrow.source_id)
    const stat = ensureMemeStat(arrow.target_id)
    const aMeta = parseArrowMeta(arrow)
    const ghostCut = isGhostTaggedArrow(arrow, aMeta, witnessSurvived)
    const isTurn = srcNode && (srcNode.kind === 'turn_user' || srcNode.kind === 'turn_assistant')
    const isRejectedTurn = isTurn && rejectedTurnIds.has(arrow.source_id)
    const isSupersededSrc = supersededSourceIds.has(arrow.source_id)
    const docOwner = srcNode?.parent_id || (scopedDocId || '')
    if (docOwner && !isTurn) stat.sourceDocIds.add(docOwner)

    const srcTs = Number(srcNode?.created_at) || Number(arrow.created_at) || 0
    if (srcTs > 0 && (stat.firstSeenAt === 0 || srcTs < stat.firstSeenAt)) {
      stat.firstSeenAt = srcTs
    }

    const excerpt = extractSourceExcerpt(srcNode, ghostCut || isRejectedTurn)
    const burstObj = burstById.get(arrow.source_id) || null
    const wRecord = {
      sourceId: arrow.source_id,
      arrowId: arrow.id,
      kind: srcNode?.kind || 'block',
      isBurst: Boolean(burstObj),
      posture: burstObj?.posture || null,
      blockId: burstObj?.blockId || null,
      burstOrd: burstObj ? burstObj.ord : null,
      excerpt,
      rationale: aMeta.rationale || arrow.rationale || '',
      createdAt: srcTs,
      superseded: isSupersededSrc,
    }
    const dedupKey = `${arrow.target_id}:${arrow.source_id}:${ghostCut || isRejectedTurn ? 'g' : 'k'}`

    if (ghostCut || isRejectedTurn) {
      stat.ghostCount += Math.max(1, Number(arrow.ghost_hits) || 1)
      addToSetMap(ghostMemesBySource, arrow.source_id, arrow.target_id)
      if (!seenWitnessKey.has(dedupKey)) {
        seenWitnessKey.add(dedupKey)
        stat.ghostWitnesses.push(wRecord)
      }
    } else if (isTurn) {
      if (!stat.hasExplicitPromptHit) stat.promptCount += 1
      addToSetMap(keptMemesBySource, arrow.source_id, arrow.target_id)
      if (!seenWitnessKey.has(dedupKey)) {
        seenWitnessKey.add(dedupKey)
        stat.keptWitnesses.push(wRecord)
      }
    } else {
      const hits = Math.max(1, Number(arrow.canon_hits) || 1)
      if (isSupersededSrc) stat.historicalCanonCount += hits
      else stat.liveCanonCount += hits
      addToSetMap(keptMemesBySource, arrow.source_id, arrow.target_id)
      if (!seenWitnessKey.has(dedupKey)) {
        seenWitnessKey.add(dedupKey)
        stat.keptWitnesses.push(wRecord)
      }
    }
  }

  // 4. Collect persisted `#meme -> #meme` arrows
  const edges = []
  const edgePairKeys = new Set()
  const supersedesPairs = new Set()

  for (const arrow of arrowsById.values()) {
    if (arrow.valid_until) continue
    if (arrow.source_id === arrow.target_id) continue
    if (!memeIdSet.has(arrow.source_id) || !memeIdSet.has(arrow.target_id)) continue
    if (arrow.type === 'tagged_with' || arrow.type === 'contains') continue
    const aMeta = parseArrowMeta(arrow)
    const pairKey = `${arrow.source_id}->${arrow.target_id}:${arrow.type}`
    if (edgePairKeys.has(pairKey)) continue
    edgePairKeys.add(pairKey)
    if (arrow.type === 'supersedes') {
      supersedesPairs.add(`${arrow.source_id}->${arrow.target_id}`)
    }
    edges.push({
      id: arrow.id,
      arrow,
      sourceId: arrow.source_id,
      targetId: arrow.target_id,
      role: arrow.role || 'associative',
      type: arrow.type,
      status: arrow.status || 'canon',
      weight: Number(arrow.weight) || 1.0,
      inferred: false,
      rationale: aMeta.rationale || arrow.rationale || '',
    })
  }

  // 5. Infer `[deleted version] <-- supersedes -- [kept version]` edges for already-recorded
  //    rewrite bursts, cut-then-replace burst sequences, superseded blocks, or refined turns
  //    that haven't yet persisted explicit `#meme -> #meme` supersedes arrows.
  const addInferredSupersedes = (keptId, deletedId, rationale, sourceBurstId = null) => {
    if (!keptId || !deletedId || keptId === deletedId) return
    if (!memeIdSet.has(keptId) || !memeIdSet.has(deletedId)) return
    const key = `${keptId}->${deletedId}`
    if (supersedesPairs.has(key) || supersedesPairs.has(`${deletedId}->${keptId}`)) return
    supersedesPairs.add(key)
    edgePairKeys.add(`${key}:supersedes`)
    edges.push({
      id: `inferred_supersedes:${keptId}:${deletedId}`,
      arrow: null,
      sourceId: keptId,
      targetId: deletedId,
      role: 'associative',
      type: 'supersedes',
      status: 'proposed',
      weight: 0.8,
      inferred: true,
      sourceBurstId,
      rationale,
    })
  }

  // 5a. Same-burst rewrite (one burst tagged both kept memes and ghost-cut memes)
  for (const b of bursts) {
    const kept = keptMemesBySource.get(b.id) || []
    const ghosts = ghostMemesBySource.get(b.id) || []
    if (kept.length > 0 && ghosts.length > 0) {
      ghosts.slice(0, 3).forEach((gid, idx) => {
        const kid = kept[Math.min(idx, kept.length - 1)]
        const kLbl = cleanMemeLabel(nodesById.get(kid)?.content, kid)
        const gLbl = cleanMemeLabel(nodesById.get(gid)?.content, gid)
        addInferredSupersedes(kid, gid, `kept #${kLbl} superseded deleted #${gLbl}`, b.id)
      })
    }
  }

  // 5b. Pure-cut burst followed by a replacement burst on the same block
  const pendingCutMemesByBlock = new Map()
  for (const b of bursts) {
    const kept = keptMemesBySource.get(b.id) || []
    const ghosts = ghostMemesBySource.get(b.id) || []
    if (kept.length === 0 && ghosts.length > 0) {
      pendingCutMemesByBlock.set(b.blockId, [...ghosts])
    } else if (kept.length > 0 && pendingCutMemesByBlock.has(b.blockId)) {
      const pending = pendingCutMemesByBlock.get(b.blockId)
      pendingCutMemesByBlock.delete(b.blockId)
      pending.slice(0, 3).forEach((gid, idx) => {
        const kid = kept[Math.min(idx, kept.length - 1)]
        const kLbl = cleanMemeLabel(nodesById.get(kid)?.content, kid)
        const gLbl = cleanMemeLabel(nodesById.get(gid)?.content, gid)
        addInferredSupersedes(kid, gid, `kept #${kLbl} superseded deleted #${gLbl}`, b.id)
      })
    }
  }

  // 5c. Explicit source-level rewrite pairs (`burst_2 supersedes burst_1`, `block_2 supersedes block_1`,
  //     `turn_2 rejects/refines turn_1`)
  for (const pair of sourceRewritePairs) {
    const newerKept = keptMemesBySource.get(pair.newerId) || []
    const olderAll = [
      ...(ghostMemesBySource.get(pair.newerId) || []),
      ...(keptMemesBySource.get(pair.olderId) || []),
      ...(ghostMemesBySource.get(pair.olderId) || []),
    ]
    if (newerKept.length === 0 || olderAll.length === 0) continue
    const newerSet = new Set(newerKept)
    const olderSet = new Set(olderAll)
    const newOnly = newerKept.filter((id) => !olderSet.has(id))
    const oldOnly = [...new Set(olderAll)].filter((id) => !newerSet.has(id))
    if (newOnly.length === 0 || oldOnly.length === 0) continue
    oldOnly.slice(0, 2).forEach((gid, idx) => {
      const kid = newOnly[Math.min(idx, newOnly.length - 1)]
      const kLbl = cleanMemeLabel(nodesById.get(kid)?.content, kid)
      const gLbl = cleanMemeLabel(nodesById.get(gid)?.content, gid)
      addInferredSupersedes(kid, gid, `kept #${kLbl} superseded earlier #${gLbl}`, pair.newerId)
    })
  }

  // 6. Finalize `#meme` nodes with clear kept / ghost / superseded / revised / thread status
  const supersededMemeIds = new Set()
  const supersedingMemeIds = new Set()
  for (const e of edges) {
    if (e.type === 'supersedes') {
      supersedingMemeIds.add(e.sourceId)
      supersededMemeIds.add(e.targetId)
    }
  }

  const relevantDpo = dpoPairs.filter(
    (p) => !scopedDocId || focalSourceIds.has(p.meme_or_node_id) || memeIdSet.has(p.meme_or_node_id) || String(p.prompt_context || '').includes(scopedDocId),
  )

  const memes = [...memeIdSet].map((id) => {
    const n = nodesById.get(id)
    const label = cleanMemeLabel(n?.content, id.slice(0, 12))
    const stat = ensureMemeStat(id)
    const isSuperseded = supersededMemeIds.has(id)
    const isSuperseding = supersedingMemeIds.has(id)
    const liveCanon = stat.liveCanonCount
    const totalCanon = stat.liveCanonCount + stat.historicalCanonCount
    const ghostCount = stat.ghostCount
    const promptCount = stat.promptCount

    // Determine primary status:
    // - `ghost`: deleted/cut with no live surviving hits (including superseded versions that were deleted)
    // - `superseded`: older version replaced by a kept version (no live surviving hits, or explicitly superseded)
    // - `revised`: survived in live text AND also had ghost cuts
    // - `thread`: only mentioned in thread prompts so far (scaffolding)
    // - `kept`: active kept concept
    const isPureGhost = (ghostCount > 0 && liveCanon === 0 && promptCount === 0)
      || (isSuperseded && liveCanon === 0 && promptCount === 0 && !isSuperseding)
    const isSupersededVersion = isSuperseded && !isPureGhost && !isSuperseding
    const isRevised = !isPureGhost && !isSupersededVersion && ghostCount > 0 && (liveCanon > 0 || promptCount > 0)
    const isPromptScaffolding = !isPureGhost && !isSupersededVersion && promptCount > 0 && totalCanon === 0 && ghostCount === 0

    const status = isPureGhost
      ? 'ghost'
      : isSupersededVersion
        ? 'superseded'
        : isRevised
          ? 'revised'
          : isPromptScaffolding
            ? 'thread'
            : 'kept'

    return {
      id,
      node: n,
      label,
      status,
      canonCount: liveCanon > 0 ? liveCanon : (isPureGhost ? 0 : totalCanon),
      liveCanonCount: liveCanon,
      historicalCanonCount: stat.historicalCanonCount,
      ghostCount,
      promptCount,
      isPureGhost,
      isSuperseded,
      isSuperseding,
      isRevised,
      isPromptScaffolding,
      keptWitnesses: stat.keptWitnesses,
      ghostWitnesses: stat.ghostWitnesses,
      sourceDocIds: [...stat.sourceDocIds],
      firstSeenAt: stat.firstSeenAt,
    }
  })

  memes.sort((a, b) => a.firstSeenAt - b.firstSeenAt || a.label.localeCompare(b.label))

  return {
    scopedDocId,
    documents,
    memes,
    edges,
    bursts,
    dpoPairs: relevantDpo,
  }
}

/**
 * Compute deterministic 2D SVG coordinates for the pure `#meme` graph:
 * - Connected components with `supersedes` edges render first with evolutionary left-to-right columns
 *   so `[deleted version]` sits left of `[kept version]` and the `supersedes` arrow points left:
 *   `[deleted version] ◀── supersedes ── [kept version]`.
 * - Non-supersedes connected components follow neatly; standalone `#meme`s wrap in a compact grid
 *   sized for a right-sidebar panel (no 3,000px horizontal ribbon).
 * - Every edge is trimmed cleanly to node box rims with a centered readable relation label pill.
 */
export function computeBurstGraphLayout(model, options = {}) {
  const showGhostMemes = options.showGhostMemes !== false
  const supersedesOnly = Boolean(options.supersedesOnly)
  const panelMode = Boolean(options.panelMode)

  const allMemes = Array.isArray(model?.memes) ? model.memes : []
  const allEdges = Array.isArray(model?.edges) ? model.edges : []

  let visibleMemes = allMemes.filter((m) => showGhostMemes || !m.isPureGhost)
  let visibleIds = new Set(visibleMemes.map((m) => m.id))
  let visibleEdges = allEdges.filter(
    (e) => visibleIds.has(e.sourceId) && visibleIds.has(e.targetId) && (!supersedesOnly || e.type === 'supersedes'),
  )

  if (supersedesOnly) {
    const supIds = new Set()
    for (const e of visibleEdges) {
      supIds.add(e.sourceId)
      supIds.add(e.targetId)
    }
    visibleMemes = visibleMemes.filter((m) => supIds.has(m.id) || m.isPureGhost || m.isSuperseded)
    visibleIds = new Set(visibleMemes.map((m) => m.id))
    visibleEdges = visibleEdges.filter((e) => visibleIds.has(e.sourceId) && visibleIds.has(e.targetId))
  }

  const memeById = new Map(visibleMemes.map((m) => [m.id, m]))
  const padX = 36
  const padTop = 34
  const colSpacing = 256 // Room for two meme pills + centered `supersedes` pill label between them
  const rowSpacing = 82

  const measureMeme = (m) => {
    const display = `#${m.label}`
    const clippedLen = Math.min(24, display.length)
    const width = Math.round(Math.min(184, Math.max(108, clippedLen * 6.9 + 30)))
    const height = 42
    return { width, height }
  }

  const memeSubtitle = (m) => {
    if (m.status === 'ghost') {
      return m.ghostCount > 1 ? `✂ ghost · ${m.ghostCount} cuts` : '✂ ghost · deleted'
    }
    if (m.status === 'superseded') return '↶ superseded'
    if (m.status === 'revised') return `↺ ${m.canonCount} kept · ${m.ghostCount} cut`
    if (m.status === 'thread') return `${m.promptCount} prompt scaffolding`
    return m.canonCount > 1 ? `● kept · ${m.canonCount} hits` : '● kept'
  }

  // 1. Partition into connected components over visible edges
  const adj = new Map(visibleMemes.map((m) => [m.id, new Set()]))
  for (const e of visibleEdges) {
    adj.get(e.sourceId)?.add(e.targetId)
    adj.get(e.targetId)?.add(e.sourceId)
  }

  const visited = new Set()
  const connectedComponents = []
  const singletons = []
  for (const m of visibleMemes) {
    if (visited.has(m.id)) continue
    if ((adj.get(m.id)?.size || 0) === 0) {
      visited.add(m.id)
      singletons.push(m)
      continue
    }
    const comp = []
    const queue = [m.id]
    visited.add(m.id)
    while (queue.length > 0) {
      const cur = queue.shift()
      const node = memeById.get(cur)
      if (node) comp.push(node)
      for (const nxt of adj.get(cur) || []) {
        if (!visited.has(nxt)) {
          visited.add(nxt)
          queue.push(nxt)
        }
      }
    }
    const compSet = new Set(comp.map((x) => x.id))
    const compEdges = visibleEdges.filter((e) => compSet.has(e.sourceId) && compSet.has(e.targetId))
    const hasSupersedes = compEdges.some((e) => e.type === 'supersedes')
    connectedComponents.push({ nodes: comp, edges: compEdges, hasSupersedes })
  }

  // Prioritize components with `supersedes` chains at the top, then larger components
  connectedComponents.sort(
    (a, b) => Number(b.hasSupersedes) - Number(a.hasSupersedes)
      || b.nodes.length - a.nodes.length
      || a.nodes[0].label.localeCompare(b.nodes[0].label),
  )

  const positionedNodes = new Map()
  let cursorY = padTop

  // 2. Place each connected component
  for (const comp of connectedComponents) {
    const compIds = new Set(comp.nodes.map((n) => n.id))
    // Evolutionary ordering: for `kept --supersedes--> deleted`, `deleted` is earlier (col 0),
    // `kept` is later (col 1) so arrows render `[deleted] ◀── supersedes ── [kept]`.
    const olderParents = new Map(comp.nodes.map((n) => [n.id, []]))
    const newerChildren = new Map(comp.nodes.map((n) => [n.id, []]))
    for (const e of comp.edges) {
      if (e.type === 'supersedes') {
        // source = kept (newer), target = deleted (older)
        olderParents.get(e.sourceId)?.push(e.targetId)
        newerChildren.get(e.targetId)?.push(e.sourceId)
      } else if (e.type === 'stet:premise_of' || e.type === 'stet:entails' || e.type === 'supports' || e.type === 'synthesizes' || e.type === 'stet:refines') {
        olderParents.get(e.targetId)?.push(e.sourceId)
        newerChildren.get(e.sourceId)?.push(e.targetId)
      }
    }

    const colOf = new Map()
    const computeCol = (id, stack = new Set()) => {
      if (colOf.has(id)) return colOf.get(id)
      if (stack.has(id)) return 0
      stack.add(id)
      const ps = (olderParents.get(id) || []).filter((p) => compIds.has(p))
      const c = ps.length === 0 ? 0 : Math.max(...ps.map((p) => computeCol(p, stack))) + 1
      stack.delete(id)
      colOf.set(id, c)
      return c
    }
    for (const n of comp.nodes) computeCol(n.id)

    // Group by column; order within each column by ghost-first / neighbor barycenter
    const byCol = new Map()
    for (const n of comp.nodes) {
      const c = colOf.get(n.id) || 0
      const list = byCol.get(c) || []
      list.push(n)
      byCol.set(c, list)
    }
    const cols = [...byCol.keys()].sort((a, b) => a - b)

    // Place column 0 first, then align subsequent columns vertically to the average Y of their older parents
    const tempY = new Map()
    let compMaxY = cursorY
    for (const c of cols) {
      const list = byCol.get(c)
      list.sort((a, b) => {
        const ya = (olderParents.get(a.id) || []).map((p) => tempY.get(p)).filter((v) => v !== undefined)
        const yb = (olderParents.get(b.id) || []).map((p) => tempY.get(p)).filter((v) => v !== undefined)
        const avgA = ya.length > 0 ? ya.reduce((s, v) => s + v, 0) / ya.length : Number(a.isPureGhost ? 0 : 1) * 10
        const avgB = yb.length > 0 ? yb.reduce((s, v) => s + v, 0) / yb.length : Number(b.isPureGhost ? 0 : 1) * 10
        return avgA - avgB || a.label.localeCompare(b.label)
      })
      const x = padX + 94 + c * colSpacing
      let colCursorY = cursorY + 24
      for (const n of list) {
        const parentYs = (olderParents.get(n.id) || []).map((p) => tempY.get(p)).filter((v) => v !== undefined)
        const desiredY = parentYs.length > 0
          ? Math.round(parentYs.reduce((s, v) => s + v, 0) / parentYs.length)
          : colCursorY
        const y = Math.max(colCursorY, desiredY)
        colCursorY = y + rowSpacing
        tempY.set(n.id, y)
        const { width, height } = measureMeme(n)
        positionedNodes.set(n.id, {
          id: n.id,
          band: 'meme',
          col: c,
          x,
          y,
          r: 20,
          width,
          height,
          title: `#${n.label}`,
          subtitle: memeSubtitle(n),
          status: n.status,
          data: n,
        })
        compMaxY = Math.max(compMaxY, y + height / 2)
      }
    }
    cursorY = Math.round(compMaxY + 56)
  }

  // 3. Place standalone `#meme` nodes neatly in a wrapped grid below connected components
  if (singletons.length > 0) {
    // Group ghosts beside kept memes cleanly (kept first, then ghosts)
    const orderedSingletons = singletons.slice().sort(
      (a, b) => Number(a.isPureGhost) - Number(b.isPureGhost) || a.firstSeenAt - b.firstSeenAt || a.label.localeCompare(b.label),
    )
    const colsPerRow = panelMode ? 2 : 3
    const gridCellW = 204
    const gridRowH = 68
    const startY = cursorY + (connectedComponents.length > 0 ? 18 : 24)
    orderedSingletons.forEach((m, idx) => {
      const col = idx % colsPerRow
      const row = Math.floor(idx / colsPerRow)
      const { width, height } = measureMeme(m)
      const x = padX + 94 + col * gridCellW
      const y = startY + row * gridRowH
      positionedNodes.set(m.id, {
        id: m.id,
        band: 'meme',
        col,
        x,
        y,
        r: 20,
        width,
        height,
        title: `#${m.label}`,
        subtitle: memeSubtitle(m),
        status: m.status,
        data: m,
      })
    })
  }

  // 4. Route rim-trimmed quadratic Bezier edges + centered relation pill labels
  const pairCounts = new Map()
  for (const e of visibleEdges) {
    const key = e.sourceId < e.targetId ? `${e.sourceId}::${e.targetId}` : `${e.targetId}::${e.sourceId}`
    pairCounts.set(key, (pairCounts.get(key) || 0) + 1)
  }
  const pairSeen = new Map()

  const layoutEdges = []
  for (const e of visibleEdges) {
    const src = positionedNodes.get(e.sourceId)
    const dst = positionedNodes.get(e.targetId)
    if (!src || !dst) continue

    const dxAll = dst.x - src.x
    const dyAll = dst.y - src.y
    const dist = Math.hypot(dxAll, dyAll)
    if (dist < 1) continue

    const pairKey = e.sourceId < e.targetId ? `${e.sourceId}::${e.targetId}` : `${e.targetId}::${e.sourceId}`
    const multiCount = pairCounts.get(pairKey) || 1
    const seenIdx = pairSeen.get(pairKey) || 0
    pairSeen.set(pairKey, seenIdx + 1)

    const mx = (src.x + dst.x) / 2
    const my = (src.y + dst.y) / 2
    const nx = -dyAll / dist
    const ny = dxAll / dist

    // Bow parallel edges or multi-column jumps so curves never smash through intermediate nodes
    const colSpan = Math.abs((src.col || 0) - (dst.col || 0))
    const sameRowJump = Math.abs(dyAll) < 16 && colSpan >= 2
    const bow = multiCount > 1
      ? (seenIdx - (multiCount - 1) / 2) * 34
      : sameRowJump
        ? -44
        : (Math.abs(dyAll) < 8 ? 0 : Math.min(18, dist * 0.08) * (e.sourceId < e.targetId ? 1 : -1))
    const ctrlX = mx + nx * bow
    const ctrlY = my + ny * bow

    // Trim strictly to source & target box borders (+5px clearance at target for crisp arrowhead!)
    const startPt = trimPointToBox(src.x, src.y, ctrlX, ctrlY, src.width / 2 + 2, src.height / 2 + 2)
    const endPt = trimPointToBox(dst.x, dst.y, ctrlX, ctrlY, dst.width / 2 + 7, dst.height / 2 + 7)

    const sx = Math.round(startPt.x * 10) / 10
    const sy = Math.round(startPt.y * 10) / 10
    const qx = Math.round(ctrlX * 10) / 10
    const qy = Math.round(ctrlY * 10) / 10
    const ex = Math.round(endPt.x * 10) / 10
    const ey = Math.round(endPt.y * 10) / 10
    const pathD = `M ${sx} ${sy} Q ${qx} ${qy}, ${ex} ${ey}`

    // Exact midpoint on quadratic Bezier (t = 0.5) for readable relation pill
    const labelX = Math.round((0.25 * sx + 0.5 * qx + 0.25 * ex) * 10) / 10
    const labelY = Math.round((0.25 * sy + 0.5 * qy + 0.25 * ey) * 10) / 10
    const label = humanEdgeLabel(e.type)
    const labelWidth = Math.round(Math.max(46, label.length * 5.6 + 14))
    const style = EDGE_STYLE_BY_TYPE[e.type] || {
      stroke: 'rgba(148, 163, 184, 0.72)',
      width: 1.6,
      dash: '',
      marker: 'neutral',
    }

    layoutEdges.push({
      ...e,
      label,
      labelX,
      labelY,
      labelWidth,
      pathD,
      fromPt: src,
      toPt: dst,
      isGhostCut: dst.data.isPureGhost || e.type === 'supersedes',
      style,
    })
  }

  const allPts = [...positionedNodes.values()]
  const maxX = allPts.length > 0 ? Math.max(...allPts.map((p) => p.x + p.width / 2)) : 460
  const maxY = allPts.length > 0 ? Math.max(...allPts.map((p) => p.y + p.height / 2)) : 200

  return {
    width: Math.max(panelMode ? 480 : 540, Math.round(maxX + 48)),
    height: Math.max(220, Math.round(maxY + 48)),
    connectedCount: connectedComponents.length,
    singletonCount: singletons.length,
    nodes: allPts,
    nodesById: positionedNodes,
    edges: layoutEdges,
  }
}

const BURST_MAP_CSS = `
.stet-bmap { display: flex; flex-direction: column; gap: 10px; color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-bmap--compact { gap: 6px; padding: 8px 10px; border-top: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); background: rgba(15, 17, 21, 0.55); }
.stet-bmap--panel { height: 100%; min-height: 0; overflow: hidden; padding: 8px 10px; box-sizing: border-box; gap: 6px; background: var(--dsw-alias-bg-base, transparent); }
.stet-bmap-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 6px 8px; flex: none; }
.stet-bmap-legend { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 12px; font-size: 11px; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); flex: none; }
.stet-bmap-dot { display: inline-block; width: 8px; height: 8px; border-radius: 999px; margin-right: 4px; vertical-align: middle; }
.stet-bmap-stage {
  position: relative;
  width: 100%;
  flex: none;
  min-height: 140px;
  overflow: auto;
  overscroll-behavior: contain;
  border-radius: var(--dsw-radius-md, 10px);
  background: radial-gradient(circle at 22% 18%, rgba(192, 132, 252, 0.06), transparent 56%), var(--dsw-alias-bg-layer-1, rgb(17, 18, 22));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
}
.stet-bmap-resizeBar {
  flex: none;
  height: 12px;
  margin: -2px 0;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: row-resize;
  user-select: none;
  touch-action: none;
  border-radius: 4px;
  transition: background 120ms ease;
}
.stet-bmap-resizeBar:hover, .stet-bmap-resizeBar:focus-visible, .stet-bmap-resizeBar[data-dragging="true"] {
  background: var(--dsw-alias-interactive-bg-hover, rgba(212, 175, 55, 0.10));
  outline: none;
}
.stet-bmap-resizeGrip {
  width: 40px;
  height: 3px;
  border-radius: 999px;
  background: var(--dsw-alias-border-l2, rgba(180, 174, 160, 0.35));
  transition: background 120ms ease, width 120ms ease;
}
.stet-bmap-resizeBar:hover .stet-bmap-resizeGrip,
.stet-bmap-resizeBar:focus-visible .stet-bmap-resizeGrip,
.stet-bmap-resizeBar[data-dragging="true"] .stet-bmap-resizeGrip {
  width: 56px;
  background: var(--dsw-alias-link, #D4AF37);
}
.stet-bmap-svg { display: block; user-select: none; }
.stet-bmap-node { cursor: pointer; transition: opacity 120ms ease; }
.stet-bmap-node:hover { opacity: 1 !important; }
.stet-bmap-inspector {
  padding: 10px 12px;
  border-radius: var(--dsw-radius-md, 10px);
  background: var(--dsw-alias-bg-layer-1, rgb(31, 32, 36));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  font-size: 12.5px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.stet-bmap--panel .stet-bmap-inspector {
  flex: 1 1 auto;
  min-height: 96px;
  overflow-y: auto;
  overscroll-behavior: contain;
}
.stet-bmap-metrics { display: flex; flex-wrap: wrap; gap: 6px; align-items: center; }
.stet-bmap-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  background: rgba(255, 255, 255, 0.06);
  box-shadow: inset 0 0 0 0.5px rgba(255, 255, 255, 0.12);
}
.stet-bmap-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  height: 22px;
  padding: 0 7px;
  border: 0;
  border-radius: var(--dsw-radius-sm, 4px);
  background: transparent;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.16));
  color: inherit;
  font: inherit;
  font-size: 11px;
  cursor: pointer;
  white-space: nowrap;
}
.stet-bmap-btn:hover:not(:disabled) {
  background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.08));
}
.stet-bmap-diffIns { padding: 6px 9px; border-radius: 7px; background: rgba(16, 185, 129, 0.11); border-left: 2.5px solid rgb(52, 211, 153); white-space: pre-wrap; overflow-wrap: anywhere; font-size: 12px; }
.stet-bmap-diffDel { padding: 6px 9px; border-radius: 7px; background: rgba(192, 132, 252, 0.11); border-left: 2.5px solid rgb(217, 70, 239); white-space: pre-wrap; overflow-wrap: anywhere; font-size: 12px; }
.stet-bmap-subLabel { font-size: 10.5px; font-weight: 600; letter-spacing: 0.05em; text-transform: uppercase; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); }
`

function clampStageHeight(raw, maxHeight = BURST_MAP_MAX_STAGE_HEIGHT) {
  if (raw === null || raw === undefined || String(raw).trim() === '') return null
  const cap = Math.max(BURST_MAP_MIN_STAGE_HEIGHT + 40, Math.min(BURST_MAP_MAX_STAGE_HEIGHT, maxHeight))
  const n = Number(raw)
  if (!Number.isFinite(n)) return null
  return Math.max(BURST_MAP_MIN_STAGE_HEIGHT, Math.min(cap, Math.round(n)))
}

function readStoredStageHeight(storage, fallback) {
  try {
    const store = storage || (typeof window !== 'undefined' ? window.localStorage : null)
    if (!store || typeof store.getItem !== 'function') return fallback
    const saved = clampStageHeight(store.getItem(BURST_MAP_STAGE_HEIGHT_KEY))
    return saved ?? fallback
  } catch {
    return fallback
  }
}

function writeStoredStageHeight(height, storage) {
  try {
    const store = storage || (typeof window !== 'undefined' ? window.localStorage : null)
    if (store && typeof store.setItem === 'function') {
      store.setItem(BURST_MAP_STAGE_HEIGHT_KEY, String(Math.round(height)))
    }
  } catch {
    // ignore storage errors
  }
}

/**
 * Create the React `<BurstSemanticMap />` pure `#meme` graph visualizer component.
 */
export function createV8BurstMap(React) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useRef, useState } = React

  return function BurstSemanticMap({
    state,
    callV8,
    activeDocId = null,
    sessionId = null,
    sessionTurns: externalSessionTurns = null,
    compact = false,
    panelMode = false,
    tabVisible = true,
    storage = null,
    onOpenEssay,
    onGraphMutated,
  } = {}) {
    const normalizedSessionId = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    const defaultStageHeight = panelMode ? 340 : (compact ? 250 : 380)

    const [selectedDocId, setSelectedDocId] = useState(() => activeDocId || (normalizedSessionId ? '' : 'all'))
    const [burstGraphData, setBurstGraphData] = useState(null)
    const [fetchedSessionTurns, setFetchedSessionTurns] = useState(null)
    const [fetchedBoundDocNode, setFetchedBoundDocNode] = useState(null)
    const [selectedNodeId, setSelectedNodeId] = useState(null)
    const [showGhostMemes, setShowGhostMemes] = useState(true)
    const [supersedesOnly, setSupersedesOnly] = useState(false)
    const [zoom, setZoom] = useState(compact && !panelMode ? 0.92 : 1.0)
    const [stageHeight, setStageHeight] = useState(() => readStoredStageHeight(storage, defaultStageHeight))
    const [draggingResize, setDraggingResize] = useState(false)
    const [compileRoute, setCompileRoute] = useState('')
    const [availableProviders, setAvailableProviders] = useState([])
    const [modelPickerOpen, setModelPickerOpen] = useState(false)
    const [customRouteInput, setCustomRouteInput] = useState('')
    const [compiling, setCompiling] = useState(false)
    const [compileNote, setCompileNote] = useState(null)

    const mountedRef = useRef(true)
    const requestSeqRef = useRef(0)
    const rootRef = useRef(null)
    const stageRef = useRef(null)
    const stageHeightRef = useRef(stageHeight)
    stageHeightRef.current = stageHeight
    const resizeCleanupRef = useRef(null)

    useEffect(() => {
      mountedRef.current = true
      return () => {
        mountedRef.current = false
        if (typeof resizeCleanupRef.current === 'function') {
          resizeCleanupRef.current()
          resizeCleanupRef.current = null
        }
      }
    }, [])

    useEffect(() => {
      if (activeDocId) {
        setSelectedDocId(activeDocId)
      } else if (normalizedSessionId) {
        setSelectedDocId('')
      }
      setSelectedNodeId(null)
    }, [activeDocId, normalizedSessionId])

    const loadBurstRpc = useCallback(async () => {
      if (typeof callV8 !== 'function') return
      const reqSeq = ++requestSeqRef.current
      try {
        if (!normalizedSessionId) {
          const params = selectedDocId && selectedDocId !== 'all' ? { doc_id: selectedDocId } : {}
          const res = await callV8('burst_graph', params)
          if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
          if (res && typeof res === 'object') setBurstGraphData(res)
          return
        }

        // Session-scoped panel mode: load memes from THIS thread's turns + bound draft (never unrelated docs)
        const [compSync, turnsRes] = await Promise.all([
          !selectedDocId
            ? callV8('composition_sync', { session_id: normalizedSessionId }).catch(() => null)
            : Promise.resolve(null),
          externalSessionTurns
            ? Promise.resolve(externalSessionTurns)
            : callV8('get_session_turns', {
                session_id: normalizedSessionId,
                limit: 80,
                include_assistant: true,
                dedup: true,
              }).catch(() => null),
        ])
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        if (!externalSessionTurns) setFetchedSessionTurns(turnsRes && typeof turnsRes === 'object' ? turnsRes : null)

        const resolvedDocId = selectedDocId
          || (typeof compSync?.bound_doc_id === 'string' && compSync.bound_doc_id.trim() ? compSync.bound_doc_id.trim() : null)
        if (resolvedDocId && resolvedDocId !== selectedDocId) {
          setSelectedDocId(resolvedDocId)
        }

        if (resolvedDocId) {
          const hasDocInState = Boolean(state?.nodes?.some((n) => n && n.id === resolvedDocId))
          const [bgRes, docRes] = await Promise.all([
            callV8('burst_graph', { doc_id: resolvedDocId }).catch(() => null),
            !hasDocInState ? callV8('get_nodes_by_ids', { ids: [resolvedDocId] }).catch(() => null) : Promise.resolve(null),
          ])
          if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
          setBurstGraphData(bgRes && typeof bgRes === 'object' ? bgRes : null)
          if (docRes) {
            const docList = Array.isArray(docRes.nodes) ? docRes.nodes : (Array.isArray(docRes) ? docRes : [])
            setFetchedBoundDocNode(docList.find((n) => n && n.id === resolvedDocId) || null)
          }
        } else {
          setBurstGraphData(null)
          setFetchedBoundDocNode(null)
        }
      } catch {
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        setBurstGraphData(null)
      }
    }, [callV8, selectedDocId, normalizedSessionId, externalSessionTurns, state?.nodes])

    useEffect(() => {
      if (!tabVisible) return
      void loadBurstRpc()
    }, [loadBurstRpc, tabVisible, state?.nodes?.length, state?.arrows?.length])

    const loadCompileModels = useCallback(async () => {
      if (typeof callV8 !== 'function') return
      try {
        const res = await callV8('list_available_models', {})
        if (!mountedRef.current || !res || typeof res !== 'object') return
        if (Array.isArray(res.providers)) setAvailableProviders(res.providers)
        const effRoute = res.model_routing?.effective?.compile?.route
          || res.model_routing?.config?.compile?.route
          || ''
        setCompileRoute(typeof effRoute === 'string' ? effRoute : '')
        setCustomRouteInput(typeof effRoute === 'string' ? effRoute : '')
      } catch {
        // Optional host endpoint; ignore when unavailable in standalone mocks.
      }
    }, [callV8])

    useEffect(() => {
      if (!tabVisible || !panelMode) return
      void loadCompileModels()
    }, [tabVisible, panelMode, loadCompileModels])

    const saveCompileRoute = useCallback(async (nextRoute) => {
      if (typeof callV8 !== 'function') return
      const clean = String(nextRoute || '').trim()
      try {
        const res = clean
          ? await callV8('set_model_routing', { compile: { route: clean, enabled: true } })
          : await callV8('set_model_routing', { clear_roles: ['compile'] })
        if (!mountedRef.current) return
        const effRoute = res?.effective?.compile?.route || res?.config?.compile?.route || clean
        setCompileRoute(clean ? effRoute : '')
        setCustomRouteInput(clean ? effRoute : '')
        setCompileNote(clean ? `Meme extractor set to ${effRoute}.` : 'Cleared Meme extractor model.')
        setModelPickerOpen(false)
      } catch (err) {
        if (mountedRef.current) setCompileNote(err?.message || String(err))
      }
    }, [callV8])

    const triggerManualCompile = useCallback(async () => {
      if (typeof callV8 !== 'function' || compiling) return
      setCompiling(true)
      setCompileNote(null)
      try {
        const docParam = selectedDocId && selectedDocId !== 'all' ? selectedDocId : null
        const res = await callV8('compile_meme_graph', {
          ...(docParam ? { doc_id: docParam } : {}),
          ...(normalizedSessionId ? { session_id: normalizedSessionId } : {}),
          force: true,
        })
        if (!mountedRef.current) return
        if (res?.action === 'NO_MODEL') {
          setModelPickerOpen(true)
          setCompileNote('Select an LLM for meme extraction first (also editable in Settings → Stet).')
        } else if (res?.action === 'COMPILE') {
          setCompileNote(`Extracted ${res.wrote || 0} meme link${res.wrote === 1 ? '' : 's'} via ${res.model || compileRoute || 'LLM'}.`)
          await loadBurstRpc()
          onGraphMutated?.()
        } else {
          setCompileNote('No new substantive concepts to extract yet.')
          await loadBurstRpc()
        }
      } catch (err) {
        if (mountedRef.current) setCompileNote(err?.message || String(err))
      } finally {
        if (mountedRef.current) setCompiling(false)
      }
    }, [callV8, compiling, selectedDocId, normalizedSessionId, compileRoute, loadBurstRpc, onGraphMutated])

    const effectiveSessionTurns = externalSessionTurns || fetchedSessionTurns
    const effectiveDocId = selectedDocId || (normalizedSessionId ? null : 'all')

    const model = useMemo(
      () => buildBurstGraphModel(state, burstGraphData, effectiveDocId, effectiveSessionTurns, fetchedBoundDocNode),
      [state, burstGraphData, effectiveDocId, effectiveSessionTurns, fetchedBoundDocNode],
    )

    useEffect(() => {
      if (!activeDocId && !normalizedSessionId && selectedDocId === 'all' && model.documents.length === 1) {
        setSelectedDocId(model.documents[0].id)
      }
    }, [activeDocId, normalizedSessionId, selectedDocId, model.documents])

    const layout = useMemo(
      () => computeBurstGraphLayout(model, { showGhostMemes, supersedesOnly, panelMode }),
      [model, showGhostMemes, supersedesOnly, panelMode],
    )

    const selectedEntry = useMemo(() => {
      if (selectedNodeId && layout.nodesById.has(selectedNodeId)) {
        return layout.nodesById.get(selectedNodeId)
      }
      return null
    }, [selectedNodeId, layout])

    const incidentIds = useMemo(() => {
      if (!selectedEntry) return null
      const set = new Set([selectedEntry.id])
      for (const e of layout.edges) {
        if (e.sourceId === selectedEntry.id || e.targetId === selectedEntry.id) {
          set.add(e.sourceId)
          set.add(e.targetId)
        }
      }
      return set
    }, [selectedEntry, layout.edges])

    const ghostMemeCount = useMemo(
      () => model.memes.filter((m) => m.isPureGhost || m.isSuperseded).length,
      [model.memes],
    )
    const supersedesCount = useMemo(
      () => model.edges.filter((e) => e.type === 'supersedes').length,
      [model.edges],
    )

    const computeMaxStageHeight = useCallback(() => {
      const rootHeight = rootRef.current?.getBoundingClientRect?.().height || 0
      if (panelMode && rootHeight > 260) {
        return Math.max(BURST_MAP_MIN_STAGE_HEIGHT + 60, Math.round(rootHeight - 170))
      }
      const winHeight = typeof window !== 'undefined' && Number.isFinite(window.innerHeight) ? window.innerHeight : 900
      return Math.min(BURST_MAP_MAX_STAGE_HEIGHT, Math.max(360, Math.round(winHeight * 0.78)))
    }, [panelMode])

    const applyStageHeight = useCallback((nextRaw, persist = false) => {
      const clamped = clampStageHeight(nextRaw, computeMaxStageHeight())
      if (clamped === null) return
      stageHeightRef.current = clamped
      setStageHeight(clamped)
      if (persist) writeStoredStageHeight(clamped, storage)
    }, [computeMaxStageHeight, storage])

    const startHorizontalResize = useCallback((startEvent) => {
      if (!startEvent || resizeCleanupRef.current) return
      if (typeof startEvent.button === 'number' && startEvent.button !== 0) return
      startEvent.preventDefault?.()
      const startY = Number(startEvent.clientY)
      if (!Number.isFinite(startY)) return
      const startHeight = stageHeightRef.current
      setDraggingResize(true)

      const onMove = (ev) => {
        const curY = Number(ev?.clientY)
        if (!Number.isFinite(curY)) return
        applyStageHeight(startHeight + (curY - startY), false)
      }
      const cleanup = (persist) => {
        resizeCleanupRef.current = null
        if (mountedRef.current) setDraggingResize(false)
        if (persist) writeStoredStageHeight(stageHeightRef.current, storage)
        if (typeof window !== 'undefined') {
          window.removeEventListener('pointermove', onMove)
          window.removeEventListener('pointerup', onEnd)
          window.removeEventListener('pointercancel', onEnd)
          window.removeEventListener('mousemove', onMove)
          window.removeEventListener('mouseup', onEnd)
        }
      }
      const onEnd = () => cleanup(true)
      resizeCleanupRef.current = () => cleanup(false)
      if (typeof window !== 'undefined') {
        window.addEventListener('pointermove', onMove)
        window.addEventListener('pointerup', onEnd)
        window.addEventListener('pointercancel', onEnd)
        window.addEventListener('mousemove', onMove)
        window.addEventListener('mouseup', onEnd)
      }
    }, [applyStageHeight, storage])

    const fitToWidth = useCallback(() => {
      const containerW = stageRef.current?.clientWidth || stageRef.current?.getBoundingClientRect?.().width || 0
      if (containerW <= 40 || layout.width <= 0) {
        setZoom(1.0)
        return
      }
      const fitted = Math.max(0.45, Math.min(1.5, Math.round(((containerW - 16) / layout.width) * 100) / 100))
      setZoom(fitted)
    }, [layout.width])

    const scaledW = Math.round(layout.width * zoom)
    const scaledH = Math.round(layout.height * zoom)
    const hasGraphContent = layout.nodes.length > 0

    return h('section', {
      ref: rootRef,
      className: 'stet-bmap'
        + (panelMode ? ' stet-bmap--panel' : (compact ? ' stet-bmap--compact' : '')),
      'aria-label': 'Semantic Meme Graph',
      'data-stet-v8-burst-map': '',
      'data-stet-meme-count': String(model.memes.length),
      'data-stet-ghost-count': String(ghostMemeCount),
      'data-stet-supersedes-count': String(supersedesCount),
    },
    h('style', null, BURST_MAP_CSS),

    // Controls Toolbar
    h('div', { className: 'stet-bmap-bar' },
      !compact && !panelMode ? h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Filter meme graph by essay',
        'data-stet-bmap-doc-select': '',
        value: selectedDocId,
        onChange: (ev) => {
          setSelectedDocId(ev.target.value)
          setSelectedNodeId(null)
        },
      },
      h('option', { value: 'all' }, `All drafts (${model.documents.length})`),
      model.documents.map((doc) => h('option', { key: doc.id, value: doc.id }, doc.title))) : null,

      h('label', { style: { display: 'inline-flex', alignItems: 'center', gap: '4px', fontSize: '11.5px', cursor: 'pointer' } },
        h('input', {
          type: 'checkbox',
          checked: showGhostMemes,
          'data-stet-bmap-toggle-ghost': '',
          onChange: (ev) => setShowGhostMemes(ev.target.checked),
        }),
        'Ghosts (deleted)'),

      supersedesCount > 0 ? h('label', { style: { display: 'inline-flex', alignItems: 'center', gap: '4px', fontSize: '11.5px', cursor: 'pointer' } },
        h('input', {
          type: 'checkbox',
          checked: supersedesOnly,
          'data-stet-bmap-toggle-supersedes': '',
          onChange: (ev) => setSupersedesOnly(ev.target.checked),
        }),
        'Supersedes only') : null,

      h('span', { style: { fontSize: '11px', opacity: 0.78, marginLeft: 'auto' } },
        `${layout.nodes.length} #meme${layout.nodes.length === 1 ? '' : 's'} · ${ghostMemeCount} ghost${ghostMemeCount === 1 ? '' : 's'} · ${supersedesCount} supersedes`),

      h('div', { style: { display: 'inline-flex', gap: '3px', alignItems: 'center' } },
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          title: 'Zoom out',
          onClick: () => setZoom((z) => Math.max(0.45, Math.round((z - 0.15) * 100) / 100)),
        }, '−'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          title: 'Reset zoom',
          onClick: () => setZoom(compact && !panelMode ? 0.92 : 1.0),
        }, `${Math.round(zoom * 100)}%`),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          title: 'Zoom in',
          onClick: () => setZoom((z) => Math.min(1.75, Math.round((z + 0.15) * 100) / 100)),
        }, '+'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          'data-stet-bmap-fit': '',
          title: 'Fit graph width to panel',
          onClick: fitToWidth,
        }, 'Fit'),
        panelMode ? h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          'data-stet-bmap-compile': '',
          disabled: compiling,
          title: compileRoute
            ? `Run LLM meme extraction now (${compileRoute})`
            : 'Run LLM meme extraction (configure model in Settings → Stet)',
          onClick: () => { void triggerManualCompile() },
        }, compiling ? '…' : '⚡ Extract') : null,
        panelMode ? h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          'data-stet-bmap-model-toggle': '',
          title: compileRoute
            ? `Meme extractor LLM: ${compileRoute} (click to change; also in Settings → Stet)`
            : 'Choose which LLM runs Meme Graph extraction (also in Settings → Stet)',
          onClick: () => {
            if (!modelPickerOpen) void loadCompileModels()
            setModelPickerOpen((v) => !v)
          },
        }, compileRoute ? `⚙ ${shortSnippet(compileRoute.split('/').pop() || compileRoute, 14)}` : '⚙ Set LLM') : null,
        panelMode ? h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
          'data-stet-bmap-refresh': '',
          title: 'Refresh meme graph',
          onClick: () => { void loadBurstRpc() },
        }, '↻') : null),
    ),

    // Compact Inline Meme-Extractor LLM Selector (synced with Settings → Stet `compile` role)
    modelPickerOpen ? h('div', {
      className: 'stet-bmap-bar',
      'data-stet-bmap-model-picker': '',
      style: {
        padding: '6px 8px',
        borderRadius: '7px',
        background: 'rgba(255, 255, 255, 0.04)',
        boxShadow: 'inset 0 0 0 0.5px rgba(212, 175, 55, 0.28)',
      },
    },
    h('span', { style: { fontSize: '11px', opacity: 0.85 } }, 'Extractor LLM:'),
    availableProviders.some((p) => Array.isArray(p.models) && p.models.length > 0) ? h('select', {
      className: 'stet-v8-select',
      style: { flex: '1 1 150px', fontSize: '11px', height: '24px' },
      'aria-label': 'Meme extractor LLM',
      'data-stet-bmap-model-select': '',
      value: compileRoute,
      onChange: (ev) => { void saveCompileRoute(ev.target.value) },
    },
    h('option', { value: '' }, 'Unset (off)'),
    availableProviders.map((p) => (
      Array.isArray(p.models) && p.models.length > 0
        ? h('optgroup', { key: p.id, label: p.name || p.id },
          p.models.map((m) => h('option', { key: m.route, value: m.route }, `${p.id}/${m.id}`)))
        : null
    ))) : null,
    h('input', {
      type: 'text',
      className: 'stet-v8-select',
      style: { flex: '1 1 130px', fontSize: '11px', height: '24px' },
      'aria-label': 'Custom provider/model for meme extractor',
      'data-stet-bmap-model-input': '',
      placeholder: 'provider/model',
      value: customRouteInput,
      onChange: (ev) => setCustomRouteInput(ev.target.value),
    }),
    h('button', {
      type: 'button',
      className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
      'data-stet-bmap-model-save': '',
      onClick: () => { void saveCompileRoute(customRouteInput) },
    }, 'Save')) : null,

    compileNote ? h('div', {
      style: { fontSize: '11px', opacity: 0.82, padding: '0 2px' },
      'data-stet-bmap-compile-note': '',
    }, compileNote) : null,

    // Minimal Meme Legend
    h('div', { className: 'stet-bmap-legend' },
      h('span', { title: MEME_STATUS_PALETTE.kept.label },
        h('span', { className: 'stet-bmap-dot', style: { background: MEME_STATUS_PALETTE.kept.stroke } }),
        '● kept'),
      h('span', { title: MEME_STATUS_PALETTE.ghost.label },
        h('span', { className: 'stet-bmap-dot', style: { background: MEME_STATUS_PALETTE.ghost.stroke } }),
        '✂ ghost (deleted)'),
      h('span', { title: MEME_STATUS_PALETTE.revised.label },
        h('span', { className: 'stet-bmap-dot', style: { background: MEME_STATUS_PALETTE.revised.stroke } }),
        '↺ revised'),
      h('span', { style: { opacity: 0.85 } }, '[deleted] ◀── supersedes ── [kept]')),

    // 2D SVG Meme Graph Canvas + Draggable Horizontal Resize Bar
    h(React.Fragment, null,
      h('div', {
        ref: stageRef,
        className: 'stet-bmap-stage',
        'data-stet-bmap-stage': '',
        style: { height: `${stageHeight}px` },
      },
      !hasGraphContent
        ? h('div', {
            style: {
              padding: '18px 16px',
              fontSize: '12.5px',
              lineHeight: '1.55',
              opacity: 0.78,
            },
            'data-stet-bmap-empty': '',
          },
          model.memes.length > 0 && !showGhostMemes
            ? 'All memes here are ghost cuts. Enable "Ghosts (deleted)" above to inspect them.'
            : 'No #memes extracted yet. Write or revise in Draft (or discuss ideas in this thread) — kept concepts and substantive deleted ghost concepts will appear here with supersedes links.')
        : h('svg', {
          className: 'stet-bmap-svg',
          width: scaledW,
          height: scaledH,
          viewBox: `0 0 ${layout.width} ${layout.height}`,
          role: 'img',
          'aria-label': '2D Semantic Meme Graph',
          'data-stet-bmap-svg': '',
          onClick: (ev) => {
            if (ev.target === ev.currentTarget) setSelectedNodeId(null)
          },
        },
        h('defs', null,
          Object.entries(MARKER_COLORS).map(([tone, fill]) => h('marker', {
            key: tone,
            id: `stet-bmap-arrow-${tone}`,
            viewBox: '0 0 10 10',
            refX: '9',
            refY: '5',
            markerWidth: '6',
            markerHeight: '6',
            orient: 'auto',
          }, h('path', { d: 'M 0 1.2 L 9.5 5 L 0 8.8 z', fill })))),

        // Rim-trimmed Directed Meme Relations + Centered Relation Label Pills
        h('g', { 'data-stet-bmap-edges': '' },
          layout.edges.map((edge) => {
            const highlighted = !incidentIds || (incidentIds.has(edge.sourceId) && incidentIds.has(edge.targetId))
            const markerTone = edge.style.marker || 'neutral'
            const tip = `${edge.fromPt.title} —[${edge.label}]→ ${edge.toPt.title}${edge.rationale ? ` (${edge.rationale})` : ''}`
            return h('g', {
              key: edge.id,
              opacity: highlighted ? 0.96 : 0.22,
              'data-stet-bmap-edge-group': edge.id,
            },
            h('title', null, tip),
            h('path', {
              d: edge.pathD,
              fill: 'none',
              stroke: edge.style.stroke,
              strokeWidth: highlighted ? edge.style.width + 0.35 : edge.style.width,
              strokeDasharray: edge.style.dash || undefined,
              markerEnd: `url(#stet-bmap-arrow-${markerTone})`,
              'data-stet-bmap-edge': edge.type,
              'data-stet-bmap-ghost': edge.isGhostCut ? 'true' : 'false',
            }),
            h('g', { transform: `translate(${edge.labelX}, ${edge.labelY})`, style: { pointerEvents: 'none' } },
              h('rect', {
                x: -edge.labelWidth / 2,
                y: -9,
                width: edge.labelWidth,
                height: 18,
                rx: 9,
                fill: 'rgba(15, 17, 22, 0.94)',
                stroke: edge.style.stroke,
                strokeWidth: 0.9,
              }),
              h('text', {
                textAnchor: 'middle',
                dy: '3.5',
                fill: edge.style.stroke,
                fontSize: '9.5',
                fontWeight: '600',
              }, edge.label)))
          })),

        // `#meme` Nodes (Kept, Ghost/Deleted, Superseded, Revised, Thread)
        h('g', { 'data-stet-bmap-nodes': '' },
          layout.nodes.map((n) => {
            const isSel = selectedEntry && selectedEntry.id === n.id
            const dimmed = incidentIds && !incidentIds.has(n.id)
            const opacity = dimmed ? 0.32 : 1.0
            const pal = MEME_STATUS_PALETTE[n.status] || MEME_STATUS_PALETTE.kept
            const w = n.width || 120
            const hgt = n.height || 42
            const isGhostLike = n.status === 'ghost' || n.status === 'superseded'
            return h('g', {
              key: n.id,
              className: 'stet-bmap-node',
              transform: `translate(${n.x}, ${n.y})`,
              opacity,
              'data-stet-bmap-meme-node': n.data.label,
              'data-stet-bmap-meme-status': n.status,
              onClick: (ev) => {
                ev.stopPropagation()
                setSelectedNodeId((prev) => (prev === n.id ? null : n.id))
              },
            },
            h('title', null, `${n.title} (${pal.label})`),
            isSel ? h('rect', {
              x: -w / 2 - 4,
              y: -hgt / 2 - 4,
              width: w + 8,
              height: hgt + 8,
              rx: 13,
              fill: 'none',
              stroke: pal.stroke,
              strokeWidth: 1.5,
              strokeDasharray: '3 2',
            }) : null,
            h('rect', {
              x: -w / 2,
              y: -hgt / 2,
              width: w,
              height: hgt,
              rx: 10,
              fill: pal.fill,
              stroke: pal.stroke,
              strokeWidth: isSel ? 2.4 : 1.5,
              strokeDasharray: pal.dash || undefined,
            }),
            h('text', {
              textAnchor: 'middle',
              y: -3,
              fill: isGhostLike ? 'rgba(241, 233, 254, 0.88)' : 'rgb(248, 250, 252)',
              fontSize: '11',
              fontWeight: '600',
              textDecoration: n.status === 'ghost' ? 'line-through' : undefined,
            }, shortSnippet(n.title, 22)),
            h('text', {
              textAnchor: 'middle',
              y: 12,
              fill: pal.stroke,
              fontSize: '9.5',
              fontWeight: '500',
            }, n.subtitle))
          })))),

      // Horizontal Resize Bar between the 2D Meme Graph canvas and the inspector
      h('div', {
        className: 'stet-bmap-resizeBar',
        role: 'separator',
        'aria-orientation': 'horizontal',
        'aria-label': 'Resize meme graph height',
        'aria-valuemin': BURST_MAP_MIN_STAGE_HEIGHT,
        'aria-valuemax': BURST_MAP_MAX_STAGE_HEIGHT,
        'aria-valuenow': stageHeight,
        tabIndex: 0,
        title: 'Drag up/down to resize graph height (double-click to reset)',
        'data-stet-bmap-resize-bar': '',
        'data-dragging': draggingResize ? 'true' : 'false',
        onPointerDown: startHorizontalResize,
        onMouseDown: startHorizontalResize,
        onDoubleClick: () => applyStageHeight(defaultStageHeight, true),
        onKeyDown: (ev) => {
          if (ev.key === 'ArrowUp' || ev.key === 'ArrowDown') {
            ev.preventDefault()
            const step = ev.shiftKey ? 64 : 24
            applyStageHeight(stageHeightRef.current + (ev.key === 'ArrowDown' ? step : -step), true)
          } else if (ev.key === 'Home') {
            ev.preventDefault()
            applyStageHeight(defaultStageHeight, true)
          }
        },
      },
      h('div', { className: 'stet-bmap-resizeGrip', 'aria-hidden': 'true' })),
    ),

    // Interactive Selected Meme Inspector (shows supersedes chains + kept/ghost provenance)
    hasGraphContent ? h('div', {
      className: 'stet-bmap-inspector',
      'data-stet-bmap-inspector': selectedEntry ? selectedEntry.id : 'overview',
    },
    selectedEntry ? (() => {
      const m = selectedEntry.data
      const pal = MEME_STATUS_PALETTE[m.status] || MEME_STATUS_PALETTE.kept
      const touchingEdges = layout.edges.filter((e) => e.sourceId === m.id || e.targetId === m.id)
      const primaryDocId = m.sourceDocIds[0] || model.scopedDocId || null

      return h(React.Fragment, null,
        h('div', { style: { display: 'flex', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: '8px' } },
          h('div', { className: 'stet-bmap-metrics' },
            h('strong', null, `#${m.label}`),
            h('span', { className: 'stet-bmap-chip', style: { color: pal.stroke } }, pal.badge),
            m.canonCount > 0 ? h('span', { className: 'stet-bmap-chip' }, `kept: ${m.canonCount}`) : null,
            m.ghostCount > 0 ? h('span', { className: 'stet-bmap-chip', style: { color: 'rgb(217, 70, 239)' } }, `ghost cuts: ${m.ghostCount}`) : null,
            m.promptCount > 0 ? h('span', { className: 'stet-bmap-chip' }, `thread: ${m.promptCount}`) : null),
          primaryDocId && typeof onOpenEssay === 'function' ? h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm stet-bmap-btn',
            onClick: () => onOpenEssay(primaryDocId),
          }, 'Open in Draft') : null),

        touchingEdges.length > 0 ? h(React.Fragment, null,
          h('div', { className: 'stet-bmap-subLabel' }, 'Relations'),
          h('div', { className: 'stet-bmap-metrics' },
            touchingEdges.map((e) => {
              const isOut = e.sourceId === m.id
              const otherId = isOut ? e.targetId : e.sourceId
              const other = layout.nodesById.get(otherId)
              if (!other) return null
              const relText = e.type === 'supersedes'
                ? (isOut ? `supersedes → ${other.title}` : `superseded by ← ${other.title}`)
                : `${isOut ? '→' : '←'} ${e.label} ${other.title}`
              return h('span', {
                key: e.id,
                className: 'stet-bmap-chip',
                style: { border: `1px solid ${e.style.stroke}` },
              },
              h('button', {
                type: 'button',
                style: { border: 0, background: 'transparent', color: 'inherit', cursor: 'pointer', padding: 0, font: 'inherit' },
                onClick: () => setSelectedNodeId(other.id),
              }, relText),
              !e.inferred && e.status === 'proposed' && typeof callV8 === 'function' ? h('button', {
                type: 'button',
                style: { border: 0, background: 'transparent', color: 'rgb(52, 211, 153)', cursor: 'pointer', padding: '0 3px', fontWeight: 700 },
                title: 'Attest relation as canon',
                onClick: async () => {
                  try {
                    await callV8('attest_arrow', { arrow_id: e.id, standing: 'canon' })
                    await loadBurstRpc()
                    onGraphMutated?.()
                  } catch { /* ignore */ }
                },
              }, '✓') : null)
            }))) : null,

        m.keptWitnesses.length > 0 ? h(React.Fragment, null,
          h('div', { className: 'stet-bmap-subLabel' }, 'Kept text'),
          m.keptWitnesses.slice(0, 3).map((w, idx) => h('div', { key: `${w.sourceId}:k:${idx}`, className: 'stet-bmap-diffIns' },
            renderCjk(React, w.excerpt || '(kept witness)')))) : null,

        m.ghostWitnesses.length > 0 ? h(React.Fragment, null,
          h('div', { className: 'stet-bmap-subLabel' }, 'Ghost (deleted) text'),
          m.ghostWitnesses.slice(0, 3).map((w, idx) => h('div', { key: `${w.sourceId}:g:${idx}`, className: 'stet-bmap-diffDel' },
            renderCjk(React, `− ${w.excerpt || '(deleted cut)'}`)))) : null,
      )
    })() : (() => {
      const supEdges = layout.edges.filter((e) => e.type === 'supersedes')
      return h(React.Fragment, null,
        h('div', { style: { fontSize: '12px', opacity: 0.8 } },
          'Click any #meme node to inspect kept & deleted (ghost) versions and relations.'),
        supEdges.length > 0 ? h('div', { className: 'stet-bmap-metrics' },
          supEdges.slice(0, 6).map((e) => h('button', {
            key: e.id,
            type: 'button',
            className: 'stet-bmap-chip',
            style: { cursor: 'pointer', color: 'inherit', border: '1px solid rgba(192, 132, 252, 0.45)' },
            onClick: () => setSelectedNodeId(e.sourceId),
          }, `${e.toPt.title} ◀── supersedes ── ${e.fromPt.title}`))) : null)
    })()) : null,
    )
  }
}
