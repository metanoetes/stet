// Interactive 2D Graphical Burst Trajectory & Semantic Meme-Graph Map (`src/v8-burst-map.js`).
//
// Renders every compiled L2 keystroke burst (`kind = 'snapshot'`, `meta.snapshot_role = 'l2_burst'`),
// live unsealed open burst, per-burst `#meme` semantic hubs (distinguishing surviving `canon` concepts
// from negative-space `ghost` cuts), `trace_gloss` interpretations, and settled `block` nodes (`compiles_from`)
// as an interactive 3-band 2D SVG node-link graph with zoom, filter controls, and click-to-inspect telemetry.
//
// Pure layout math (`buildBurstGraphModel`, `computeBurstGraphLayout`) has zero DOM measurement or external
// library dependencies so it runs identically in browsers, Tauri WebView, Vitest, and JSDOM.

import {
  deriveEssayTitle,
  isBurstSnapshotNode,
  isEssayNode,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
} from './v8-field.js'
import { renderCjk } from './cjk/cjk-react.js'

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
  replies_to: Object.freeze({ stroke: 'rgba(148, 163, 184, 0.62)', width: 1.8, dash: '' }),
  forks_from: Object.freeze({ stroke: 'rgb(251, 191, 36)', width: 2.1, dash: '5 3' }),
  supersedes: Object.freeze({ stroke: 'rgb(192, 132, 252)', width: 1.8, dash: '3 3' }),
  tagged_canon: Object.freeze({ stroke: 'rgba(96, 165, 250, 0.58)', width: 1.6, dash: '' }),
  tagged_ghost: Object.freeze({ stroke: 'rgba(232, 121, 249, 0.68)', width: 1.6, dash: '4 3' }),
  supports: Object.freeze({ stroke: 'rgb(52, 211, 153)', width: 2.0, dash: '' }),
  contradicts: Object.freeze({ stroke: 'rgb(248, 113, 113)', width: 2.1, dash: '5 2' }),
  synthesizes: Object.freeze({ stroke: 'rgb(250, 204, 21)', width: 2.0, dash: '' }),
  abstracts: Object.freeze({ stroke: 'rgb(129, 140, 248)', width: 1.8, dash: '' }),
  aliases: Object.freeze({ stroke: 'rgba(148, 163, 184, 0.55)', width: 1.5, dash: '2 2' }),
  compiles_from: Object.freeze({ stroke: 'rgba(52, 211, 153, 0.45)', width: 1.4, dash: '2 3' }),
  distills: Object.freeze({ stroke: 'rgb(56, 189, 248)', width: 1.8, dash: '4 2' }),
  interprets: Object.freeze({ stroke: 'rgba(251, 113, 133, 0.65)', width: 1.6, dash: '4 2' }),
  'stet:prompts_on': Object.freeze({ stroke: 'rgba(56, 189, 248, 0.65)', width: 1.6, dash: '3 3' }),
  'stet:quotes': Object.freeze({ stroke: 'rgb(56, 189, 248)', width: 1.8, dash: '' }),
  'stet:edits_draft': Object.freeze({ stroke: 'rgb(250, 204, 21)', width: 1.9, dash: '4 2' }),
  'stet:catalyzed_by': Object.freeze({ stroke: 'rgb(251, 113, 133)', width: 1.7, dash: '2 2' }),
})

function shortSnippet(text, max = 26) {
  const clean = String(text ?? '')
    .replace(/^\[cut\]\s*−\s*/i, '− ')
    .replace(/\s+/g, ' ')
    .trim()
  if (!clean) return '(keystroke burst)'
  return clean.length <= max ? clean : `${clean.slice(0, max - 1).trimEnd()}…`
}

/**
 * Extract normalized burst graph entities from `fieldState` + optional `burstGraphData` (`burst_graph` RPC),
 * optionally scoped to `docId` (`"all"` or `null` shows all documents' bursts).
 */
export function buildBurstGraphModel(fieldState, burstGraphData = null, docId = null) {
  const allNodes = Array.isArray(fieldState?.nodes) ? fieldState.nodes : []
  const allArrows = Array.isArray(fieldState?.arrows) ? fieldState.arrows : []
  const rpcBursts = Array.isArray(burstGraphData?.burst_nodes) ? burstGraphData.burst_nodes : []
  const rpcMemes = Array.isArray(burstGraphData?.meme_nodes) ? burstGraphData.meme_nodes : []
  const rpcBlocks = Array.isArray(burstGraphData?.block_nodes) ? burstGraphData.block_nodes : []
  const rpcPrompts = Array.isArray(burstGraphData?.prompt_nodes) ? burstGraphData.prompt_nodes : []
  const rpcMemePromptHits = burstGraphData?.meme_prompt_hits && typeof burstGraphData.meme_prompt_hits === 'object'
    ? burstGraphData.meme_prompt_hits
    : {}
  const rpcArrows = Array.isArray(burstGraphData?.arrows) ? burstGraphData.arrows : []
  const witnesses = Array.isArray(burstGraphData?.witnesses) ? burstGraphData.witnesses : []
  const dpoPairs = Array.isArray(burstGraphData?.dpo_pairs)
    ? burstGraphData.dpo_pairs
    : (Array.isArray(fieldState?.dpo_pairs) ? fieldState.dpo_pairs : [])

  const nodesById = new Map()
  for (const n of [...allNodes, ...rpcBursts, ...rpcMemes, ...rpcBlocks, ...rpcPrompts]) {
    if (n && typeof n.id === 'string') nodesById.set(n.id, n)
  }

  const arrowsById = new Map()
  for (const a of [...allArrows, ...rpcArrows]) {
    if (a && typeof a.id === 'string' && a.status !== 'pruned') arrowsById.set(a.id, a)
  }

  // Available documents that either are essays or own burst children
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

  // 1. Collect L2 burst nodes
  const bursts = []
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
      rolloverRate: typeof b.rollover_rate === 'number' ? b.rollover_rate : null,
      dwellP50Us: typeof b.dwell_p50_us === 'number' ? b.dwell_p50_us : null,
      flightP50Us: typeof b.flight_p50_us === 'number' ? b.flight_p50_us : null,
      rhythmBreaks: Number(b.rhythm_breaks) || 0,
      stallGaps: Number(b.stall_gaps) || 0,
      undoCount: Number(b.undo_count) || 0,
      insertedText: typeof b.inserted_text === 'string' ? b.inserted_text : '',
      deletedText: typeof b.deleted_text === 'string' ? b.deleted_text : '',
      content: n.content || '',
      isOpen: false,
      createdAt: Number(n.created_at) || 0,
    })
  }

  bursts.sort((a, b) => a.createdAt - b.createdAt || a.ord - b.ord || a.id.localeCompare(b.id))

  // Append trailing unsealed live open burst when present
  const openRaw = burstGraphData?.open_burst
  if (openRaw && typeof openRaw === 'object' && (!scopedDocId || openRaw.post_id === scopedDocId || burstGraphData?.doc_id === scopedDocId)) {
    const insText = openRaw.text?.inserted || ''
    const delText = openRaw.text?.deleted || ''
    bursts.push({
      id: `open_burst:${scopedDocId || openRaw.post_id || 'live'}`,
      node: null,
      docId: scopedDocId || openRaw.post_id || '',
      ord: bursts.length,
      blockId: openRaw.node_id || 'b_0',
      posture: 'open',
      closeReason: 'typing…',
      charsInserted: Number(openRaw.chars_inserted) || 0,
      charsDeleted: Number(openRaw.chars_deleted) || 0,
      durationMs: Math.round(Math.max(0, (Number(openRaw.t_end_hw_us) || 0) - (Number(openRaw.t_start_hw_us) || 0)) / 1000),
      highFriction: Boolean(openRaw.high_friction),
      isRevision: (Number(openRaw.chars_inserted) || 0) > 0 && (Number(openRaw.chars_deleted) || 0) > 0,
      rolloverRate: typeof openRaw.rollover_rate === 'number' ? openRaw.rollover_rate : null,
      dwellP50Us: openRaw.dwell?.p50_us ?? null,
      flightP50Us: openRaw.flight?.p50_us ?? null,
      rhythmBreaks: Number(openRaw.rhythm_breaks) || 0,
      stallGaps: Number(openRaw.stall_gaps) || 0,
      undoCount: Number(openRaw.undo_count) || 0,
      insertedText: insText,
      deletedText: delText,
      content: insText || (delText ? `[cut] − ${delText}` : '[live typing burst…]'),
      isOpen: true,
      createdAt: Date.now(),
    })
  }

  const burstIds = new Set(bursts.map((b) => b.id))

  // 2. Collect settled blocks & trace_gloss nodes for this scope
  const blocksAndGlosses = []
  for (const n of nodesById.values()) {
    if (n.kind !== 'block' && n.kind !== 'trace_gloss') continue
    const meta = parseNodeMeta(n)
    if (meta.census_role === 'prompt' || meta.census_role === 'option') continue
    if (scopedDocId && n.parent_id !== scopedDocId) continue
    blocksAndGlosses.push({
      id: n.id,
      node: n,
      kind: n.kind,
      blockId: meta.settled_from?.block_id || meta.block_id || '',
      edition: meta.settled_from?.edition || null,
      glossKind: meta.gloss_kind || null,
      traced: Boolean(meta.trace && meta.trace.schema === 'stet.trace.v1'),
      content: n.content || '',
      createdAt: Number(n.created_at) || 0,
    })
  }
  blocksAndGlosses.sort((a, b) => a.createdAt - b.createdAt || a.id.localeCompare(b.id))
  const blockGlossIds = new Set(blocksAndGlosses.map((bg) => bg.id))

  // Witness survival lookup `(content_node_id, arrow_id) -> survived`
  const witnessSurvived = new Map()
  for (const w of witnesses) {
    if (w && typeof w.content_node_id === 'string' && typeof w.arrow_id === 'string') {
      witnessSurvived.set(`${w.content_node_id}:${w.arrow_id}`, Boolean(w.survived))
    }
  }

  // 3. Filter relevant arrows & collect connected `#meme` hubs and external colliding / engaged prompt nodes
  const promptTurnIds = new Set(rpcPrompts.map((p) => p?.id).filter(Boolean))
  const focalSet = new Set([...burstIds, ...blockGlossIds, ...promptTurnIds])
  if (scopedDocId) focalSet.add(scopedDocId)

  const edges = []
  const memeIdSet = new Set()
  const externalCollidingNodes = new Map()
  for (const p of rpcPrompts) {
    if (p && typeof p.id === 'string') externalCollidingNodes.set(p.id, p)
  }

  for (const arrow of arrowsById.values()) {
    if (arrow.valid_until) continue
    const srcFocal = focalSet.has(arrow.source_id)
    const dstFocal = focalSet.has(arrow.target_id)
    if (!srcFocal && !dstFocal) continue

    const srcNode = nodesById.get(arrow.source_id)
    const dstNode = nodesById.get(arrow.target_id)

    // Skip structural container edge from parent motif doc -> settled block to avoid visual clutter
    if (arrow.role === 'structural' && arrow.type === 'contains') continue

    if (srcNode?.kind === 'meme') memeIdSet.add(srcNode.id)
    if (dstNode?.kind === 'meme') memeIdSet.add(dstNode.id)

    // Track external colliding nodes (e.g. a prior chat turn or another essay supported/contradicted by a burst)
    for (const [endId, endNode, isFoc] of [
      [arrow.source_id, srcNode, srcFocal],
      [arrow.target_id, dstNode, dstFocal],
    ]) {
      if (!isFoc && endNode && endNode.kind !== 'meme' && endNode.id !== scopedDocId) {
        externalCollidingNodes.set(endId, endNode)
      }
    }

    const aMeta = parseArrowMeta(arrow)
    const wKey = `${arrow.source_id}:${arrow.id}`
    const isGhostCut = witnessSurvived.has(wKey)
      ? witnessSurvived.get(wKey) === false
      : (aMeta.origin === 'negative_space_cut' || aMeta.survived === false || ((Number(arrow.ghost_hits) || 0) > 0 && (Number(arrow.canon_hits) || 0) === 0))

    edges.push({
      id: arrow.id,
      arrow,
      sourceId: arrow.source_id,
      targetId: arrow.target_id,
      role: arrow.role,
      type: arrow.type,
      status: arrow.status || 'canon',
      weight: Number(arrow.weight) || 1.0,
      canonHits: Number(arrow.canon_hits) || 0,
      ghostHits: Number(arrow.ghost_hits) || 0,
      isGhostCut,
      rationale: aMeta.rationale || '',
    })
  }

  // Also include cross-meme or meme->external collision edges when a meme hub is in `memeIdSet`
  if (memeIdSet.size > 0) {
    const existingEdgeIds = new Set(edges.map((e) => e.id))
    for (const arrow of arrowsById.values()) {
      if (arrow.valid_until || existingEdgeIds.has(arrow.id)) continue
      if (memeIdSet.has(arrow.source_id) && memeIdSet.has(arrow.target_id)) {
        edges.push({
          id: arrow.id,
          arrow,
          sourceId: arrow.source_id,
          targetId: arrow.target_id,
          role: arrow.role,
          type: arrow.type,
          status: arrow.status || 'canon',
          weight: Number(arrow.weight) || 1.0,
          canonHits: Number(arrow.canon_hits) || 0,
          ghostHits: Number(arrow.ghost_hits) || 0,
          isGhostCut: false,
          rationale: parseArrowMeta(arrow).rationale || '',
        })
      }
    }
  }

  const memes = [...memeIdSet].map((id) => {
    const n = nodesById.get(id)
    let canonCount = 0
    let ghostCount = 0
    let promptCount = Number(rpcMemePromptHits[id]) || 0
    for (const e of edges) {
      if (e.targetId === id || e.sourceId === id) {
        const otherId = e.targetId === id ? e.sourceId : e.targetId
        const otherNode = nodesById.get(otherId)
        if (otherNode && (otherNode.kind === 'turn_user' || otherNode.kind === 'turn_assistant')) {
          if (!rpcMemePromptHits[id]) promptCount += 1
        } else if (e.isGhostCut) {
          ghostCount += Math.max(1, e.ghostHits)
        } else {
          canonCount += Math.max(1, e.canonHits)
        }
      }
    }
    return {
      id,
      node: n,
      label: n?.content || id,
      canonCount,
      ghostCount,
      promptCount,
      isPureGhost: ghostCount > 0 && canonCount === 0 && promptCount === 0,
      isPromptScaffolding: promptCount > 0 && canonCount === 0,
    }
  })

  // Connect live open burst visually to the last sealed burst
  if (bursts.length >= 2 && bursts[bursts.length - 1].isOpen) {
    const openB = bursts[bursts.length - 1]
    const prevB = bursts[bursts.length - 2]
    edges.push({
      id: `edge_open:${openB.id}`,
      arrow: null,
      sourceId: openB.id,
      targetId: prevB.id,
      role: 'causal',
      type: 'replies_to',
      status: 'proposed',
      weight: 1.0,
      canonHits: 0,
      ghostHits: 0,
      isGhostCut: false,
      rationale: 'Live open typing burst',
    })
  }

  const relevantDpo = dpoPairs.filter(
    (p) => !scopedDocId || focalSet.has(p.meme_or_node_id) || String(p.prompt_context || '').includes(scopedDocId),
  )

  return {
    scopedDocId,
    documents,
    bursts,
    memes,
    blocksAndGlosses,
    externalNodes: [...externalCollidingNodes.values()],
    edges,
    dpoPairs: relevantDpo,
  }
}

/**
 * Compute deterministic 2D SVG coordinates `(x, y)` across 3 visual bands:
 * - Band 1 (Top): L2 Burst Trajectory DAG (X = chronological sequence, Y = block/fork branch lane)
 * - Band 2 (Middle): `#meme` Semantic Concept Hubs (barycenter-aligned under witnessing bursts + repulsion)
 * - Band 3 (Bottom): Settled `block`s, `trace_gloss` nodes, & colliding cross-text nodes
 */
export function computeBurstGraphLayout(model, options = {}) {
  const showGhostMemes = options.showGhostMemes !== false
  const showBlocks = options.showBlocks !== false

  const bursts = model.bursts || []
  const memes = (model.memes || []).filter((m) => showGhostMemes || !m.isPureGhost)
  const blocks = showBlocks ? (model.blocksAndGlosses || []) : []
  const externals = showBlocks ? (model.externalNodes || []).slice(0, 8) : []

  const padX = 76
  const stepX = 132
  const burstBaseY = 92
  const laneStepY = 58

  const positionedNodes = new Map()
  const blockLaneIndex = new Map()
  let forkToggle = 0

  // 1. Position Burst Trajectory Nodes (Band 1)
  bursts.forEach((b, idx) => {
    if (!blockLaneIndex.has(b.blockId)) {
      blockLaneIndex.set(b.blockId, blockLaneIndex.size % 3)
    }
    let lane = blockLaneIndex.get(b.blockId) || 0
    const isFork = (model.edges || []).some(
      (e) => e.sourceId === b.id && (e.type === 'forks_from' || e.type === 'supersedes'),
    )
    if (isFork) {
      forkToggle = (forkToggle + 1) % 2
      lane += forkToggle === 1 ? 0.65 : -0.45
    }
    const charVol = Math.max(1, b.charsInserted + b.charsDeleted)
    const r = Math.round(Math.min(26, Math.max(15, 13 + Math.log2(charVol + 1) * 2.1)))
    const x = padX + idx * stepX
    const y = Math.max(46, Math.round(burstBaseY + lane * laneStepY))
    positionedNodes.set(b.id, {
      id: b.id,
      band: 'burst',
      x,
      y,
      r,
      title: `#${idx + 1} · ${b.blockId}`,
      subtitle: shortSnippet(b.content, 22),
      posture: b.posture,
      data: b,
    })
  })

  const maxBurstY = bursts.length > 0
    ? Math.max(...[...positionedNodes.values()].map((n) => n.y))
    : burstBaseY
  const memeBandY = maxBurstY + 132

  // 2. Position Semantic `#meme` Hubs (Band 2) by barycenter of incident bursts/blocks + minimum spacing
  const memeTargets = memes.map((m, idx) => {
    const incidentXs = []
    for (const e of model.edges || []) {
      if (e.targetId === m.id && positionedNodes.has(e.sourceId)) {
        incidentXs.push(positionedNodes.get(e.sourceId).x)
      } else if (e.sourceId === m.id && positionedNodes.has(e.targetId)) {
        incidentXs.push(positionedNodes.get(e.targetId).x)
      }
    }
    const targetX = incidentXs.length > 0
      ? incidentXs.reduce((acc, v) => acc + v, 0) / incidentXs.length
      : padX + idx * 148
    return { meme: m, targetX }
  })
  memeTargets.sort((a, b) => a.targetX - b.targetX || a.meme.label.localeCompare(b.meme.label))

  const minMemeSpacing = 142
  let cursorX = padX
  memeTargets.forEach((entry, idx) => {
    const x = Math.round(Math.max(cursorX, entry.targetX))
    cursorX = x + minMemeSpacing
    const staggerY = (idx % 2) * 34
    const hitMass = entry.meme.canonCount + entry.meme.ghostCount
    const pillW = Math.min(132, Math.max(76, entry.meme.label.length * 6.8 + 26))
    positionedNodes.set(entry.meme.id, {
      id: entry.meme.id,
      band: 'meme',
      x,
      y: memeBandY + staggerY,
      r: Math.min(22, 14 + hitMass * 1.5),
      width: Math.round(pillW),
      height: 28,
      title: `#${entry.meme.label}`,
      subtitle: entry.meme.isPromptScaffolding
        ? `${entry.meme.promptCount} prompt scaffolding`
        : entry.meme.ghostCount > 0 && entry.meme.canonCount > 0
          ? `${entry.meme.canonCount} canon · ${entry.meme.ghostCount} cut`
          : entry.meme.isPureGhost
            ? `${entry.meme.ghostCount} ghost cut`
            : `${Math.max(1, entry.meme.canonCount)} hit${entry.meme.canonCount === 1 ? '' : 's'}`,
      data: entry.meme,
    })
  })

  // 3. Position Settled Blocks, Trace Glosses & External Collisions (Band 3)
  const bottomBandY = memes.length > 0 ? memeBandY + 136 : maxBurstY + 136
  const bottomItems = [
    ...blocks.map((bg) => ({ kind: bg.kind, id: bg.id, item: bg })),
    ...externals.map((ext) => ({ kind: 'external', id: ext.id, item: ext })),
  ]

  let bottomCursorX = padX
  bottomItems.forEach((entry, idx) => {
    const incidentXs = []
    for (const e of model.edges || []) {
      if (e.sourceId === entry.id && positionedNodes.has(e.targetId)) {
        incidentXs.push(positionedNodes.get(e.targetId).x)
      } else if (e.targetId === entry.id && positionedNodes.has(e.sourceId)) {
        incidentXs.push(positionedNodes.get(e.sourceId).x)
      }
    }
    const desiredX = incidentXs.length > 0
      ? incidentXs.reduce((acc, v) => acc + v, 0) / incidentXs.length
      : padX + idx * 168
    const x = Math.round(Math.max(bottomCursorX, desiredX))
    bottomCursorX = x + 164
    const extMeta = entry.kind === 'external' ? parseNodeMeta(entry.item) : {}
    const extTraced = Boolean(extMeta?.trace && extMeta.trace.schema === 'stet.trace.v1')
    const label = entry.kind === 'trace_gloss'
      ? `Gloss: ${entry.item.glossKind || 'shift'}`
      : entry.kind === 'external'
        ? (entry.item.kind === 'turn_user'
          ? `Prompt${extTraced ? ' (traced)' : ''}`
          : entry.item.kind === 'turn_assistant'
            ? 'LLM Reply'
            : `Collision (${entry.item.kind})`)
        : `Block ${entry.item.blockId || idx + 1}${entry.item.edition ? ` · Ed.${entry.item.edition}` : ''}`
    positionedNodes.set(entry.id, {
      id: entry.id,
      band: entry.kind === 'trace_gloss' ? 'gloss' : entry.kind === 'external' ? 'external' : 'block',
      x,
      y: bottomBandY + (idx % 2) * 24,
      r: 18,
      width: 146,
      height: 40,
      title: label,
      subtitle: shortSnippet(entry.item.content, 24),
      data: entry.item,
    })
  })

  // 4. Route SVG Bezier Edges between positioned nodes
  const layoutEdges = []
  for (const e of model.edges || []) {
    if (!showGhostMemes && e.isGhostCut) continue
    const src = positionedNodes.get(e.sourceId)
    const dst = positionedNodes.get(e.targetId)
    if (!src || !dst) continue

    // For chronological burst chains (`Burst k -> Burst k-1`), draw visual flow left-to-right
    // (`prev -> current`) while retaining canonical arrow metadata!
    const isCausalChain = e.role === 'causal' && (e.type === 'replies_to' || e.type === 'forks_from')
    const fromPt = isCausalChain ? dst : src
    const toPt = isCausalChain ? src : dst

    let pathD
    if (fromPt.band === 'burst' && toPt.band === 'burst') {
      const dx = toPt.x - fromPt.x
      const dy = toPt.y - fromPt.y
      const arcLift = e.type === 'supersedes' ? -46 : (e.type === 'forks_from' && Math.abs(dy) < 12 ? -32 : 0)
      const cx1 = Math.round(fromPt.x + dx * 0.42)
      const cy1 = Math.round(fromPt.y + arcLift)
      const cx2 = Math.round(fromPt.x + dx * 0.58)
      const cy2 = Math.round(toPt.y + arcLift)
      pathD = `M ${fromPt.x} ${fromPt.y} C ${cx1} ${cy1}, ${cx2} ${cy2}, ${toPt.x} ${toPt.y}`
    } else {
      const midY = Math.round((fromPt.y + toPt.y) / 2)
      pathD = `M ${fromPt.x} ${fromPt.y} C ${fromPt.x} ${midY}, ${toPt.x} ${midY}, ${toPt.x} ${toPt.y}`
    }

    const styleKey = e.type === 'tagged_with'
      ? (e.isGhostCut ? 'tagged_ghost' : 'tagged_canon')
      : (EDGE_STYLE_BY_TYPE[e.type] ? e.type : 'replies_to')

    layoutEdges.push({
      ...e,
      pathD,
      fromPt,
      toPt,
      style: EDGE_STYLE_BY_TYPE[styleKey] || EDGE_STYLE_BY_TYPE.replies_to,
    })
  }

  const allPts = [...positionedNodes.values()]
  const maxX = allPts.length > 0 ? Math.max(...allPts.map((p) => p.x + (p.width ? p.width / 2 : p.r))) : 560
  const maxY = allPts.length > 0 ? Math.max(...allPts.map((p) => p.y + (p.height ? p.height / 2 : p.r))) : 280

  return {
    width: Math.max(680, Math.round(maxX + 96)),
    height: Math.max(260, Math.round(maxY + 72)),
    burstBaseY,
    memeBandY: memes.length > 0 ? memeBandY : null,
    bottomBandY: bottomItems.length > 0 ? bottomBandY : null,
    nodes: allPts,
    nodesById: positionedNodes,
    edges: layoutEdges,
  }
}

const BURST_MAP_CSS = `
.stet-bmap { display: flex; flex-direction: column; gap: 10px; color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-bmap--compact { gap: 6px; padding: 8px 10px; border-top: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08)); background: rgba(15, 17, 21, 0.55); }
.stet-bmap-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
.stet-bmap-legend { display: flex; flex-wrap: wrap; align-items: center; gap: 10px; font-size: 11px; color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184)); }
.stet-bmap-dot { display: inline-block; width: 8px; height: 8px; border-radius: 999px; margin-right: 4px; vertical-align: middle; }
.stet-bmap-stage {
  position: relative;
  width: 100%;
  overflow: auto;
  border-radius: var(--dsw-radius-md, 12px);
  background: radial-gradient(circle at 20% 15%, rgba(59, 130, 246, 0.07), transparent 55%), rgb(17, 18, 22);
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  max-height: 480px;
}
.stet-bmap--compact .stet-bmap-stage { max-height: 250px; }
.stet-bmap-svg { display: block; user-select: none; }
.stet-bmap-node { cursor: pointer; transition: opacity 120ms ease; }
.stet-bmap-node:hover { opacity: 0.92; }
.stet-bmap-inspector {
  padding: 12px 14px;
  border-radius: var(--dsw-radius-md, 12px);
  background: var(--dsw-alias-bg-layer-1, rgb(31, 32, 36));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  font-size: 12.5px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.stet-bmap-metrics { display: flex; flex-wrap: wrap; gap: 6px; }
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
.stet-bmap-diffIns { padding: 6px 9px; border-radius: 7px; background: rgba(16, 185, 129, 0.11); border-left: 2.5px solid rgb(52, 211, 153); white-space: pre-wrap; overflow-wrap: anywhere; }
.stet-bmap-diffDel { padding: 6px 9px; border-radius: 7px; background: rgba(192, 132, 252, 0.11); border-left: 2.5px solid rgb(192, 132, 252); white-space: pre-wrap; overflow-wrap: anywhere; }
`

/**
 * Create the React `<BurstSemanticMap />` visualizer component.
 */
export function createV8BurstMap(React) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useRef, useState } = React

  return function BurstSemanticMap({
    state,
    callV8,
    activeDocId = null,
    compact = false,
    onOpenEssay,
    onGraphMutated,
  } = {}) {
    const [selectedDocId, setSelectedDocId] = useState(() => activeDocId || 'all')
    const [burstGraphData, setBurstGraphData] = useState(null)
    const [selectedNodeId, setSelectedNodeId] = useState(null)
    const [showGhostMemes, setShowGhostMemes] = useState(true)
    const [showBlocks, setShowBlocks] = useState(!compact)
    const [zoom, setZoom] = useState(compact ? 0.88 : 1.0)

    const mountedRef = useRef(true)
    const requestSeqRef = useRef(0)

    useEffect(() => {
      mountedRef.current = true
      return () => { mountedRef.current = false }
    }, [])

    useEffect(() => {
      if (activeDocId) setSelectedDocId(activeDocId)
    }, [activeDocId])

    const loadBurstRpc = useCallback(async () => {
      if (typeof callV8 !== 'function') return
      const reqSeq = ++requestSeqRef.current
      try {
        const params = selectedDocId && selectedDocId !== 'all' ? { doc_id: selectedDocId } : {}
        const res = await callV8('burst_graph', params)
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        if (res && typeof res === 'object') setBurstGraphData(res)
      } catch {
        if (!mountedRef.current || reqSeq !== requestSeqRef.current) return
        // Fallback gracefully to `field_state` when `burst_graph` is unimplemented on a mock host.
        setBurstGraphData(null)
      }
    }, [callV8, selectedDocId])

    useEffect(() => {
      void loadBurstRpc()
    }, [loadBurstRpc, state?.nodes?.length, state?.arrows?.length])

    const model = useMemo(
      () => buildBurstGraphModel(state, burstGraphData, selectedDocId),
      [state, burstGraphData, selectedDocId],
    )

    // Auto-select first document with bursts when `'all'` has 1 essay and activeDocId wasn't passed
    useEffect(() => {
      if (!activeDocId && selectedDocId === 'all' && model.documents.length === 1) {
        setSelectedDocId(model.documents[0].id)
      }
    }, [activeDocId, selectedDocId, model.documents])

    const layout = useMemo(
      () => computeBurstGraphLayout(model, { showGhostMemes, showBlocks }),
      [model, showGhostMemes, showBlocks],
    )

    const selectedEntry = useMemo(() => {
      if (selectedNodeId && layout.nodesById.has(selectedNodeId)) {
        return layout.nodesById.get(selectedNodeId)
      }
      return layout.nodes.find((n) => n.band === 'burst') || layout.nodes[0] || null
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

    const scaledW = Math.round(layout.width * zoom)
    const scaledH = Math.round(layout.height * zoom)

    return h('section', {
      className: 'stet-bmap' + (compact ? ' stet-bmap--compact' : ''),
      'aria-label': '2D Burst Trajectory and Semantic Graph',
      'data-stet-v8-burst-map': '',
      'data-stet-burst-count': String(model.bursts.length),
      'data-stet-meme-count': String(model.memes.length),
    },
    h('style', null, BURST_MAP_CSS),

    // Controls Toolbar
    h('div', { className: 'stet-bmap-bar' },
      !compact ? h('select', {
        className: 'stet-v8-select',
        'aria-label': 'Filter burst graph by essay',
        'data-stet-bmap-doc-select': '',
        value: selectedDocId,
        onChange: (ev) => {
          setSelectedDocId(ev.target.value)
          setSelectedNodeId(null)
        },
      },
      h('option', { value: 'all' }, `All essays (${model.documents.reduce((s, d) => s + d.burstCount, 0)} bursts)`),
      model.documents.map((doc) => h('option', { key: doc.id, value: doc.id },
        `${doc.title} (${doc.burstCount} burst${doc.burstCount === 1 ? '' : 's'})`))) : null,

      h('label', { style: { display: 'inline-flex', alignItems: 'center', gap: '5px', fontSize: '11.5px', cursor: 'pointer' } },
        h('input', {
          type: 'checkbox',
          checked: showGhostMemes,
          'data-stet-bmap-toggle-ghost': '',
          onChange: (ev) => setShowGhostMemes(ev.target.checked),
        }),
        'Negative-space ghost cuts'),

      !compact ? h('label', { style: { display: 'inline-flex', alignItems: 'center', gap: '5px', fontSize: '11.5px', cursor: 'pointer' } },
        h('input', {
          type: 'checkbox',
          checked: showBlocks,
          onChange: (ev) => setShowBlocks(ev.target.checked),
        }),
        'Settled blocks & glosses') : null,

      h('span', { style: { fontSize: '11.5px', opacity: 0.75, marginLeft: 'auto' } },
        `${model.bursts.length} burst${model.bursts.length === 1 ? '' : 's'} · ${model.memes.length} #meme${model.memes.length === 1 ? '' : 's'} · ${layout.edges.length} edge${layout.edges.length === 1 ? '' : 's'}`),

      h('div', { style: { display: 'inline-flex', gap: '4px' } },
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Zoom out',
          onClick: () => setZoom((z) => Math.max(0.55, Math.round((z - 0.15) * 100) / 100)),
        }, '−'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Reset zoom',
          onClick: () => setZoom(compact ? 0.88 : 1.0),
        }, `${Math.round(zoom * 100)}%`),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Zoom in',
          onClick: () => setZoom((z) => Math.min(1.75, Math.round((z + 0.15) * 100) / 100)),
        }, '+')),
    ),

    // Biometric Posture Legend
    h('div', { className: 'stet-bmap-legend' },
      Object.entries(POSTURE_PALETTE).map(([key, pal]) => h('span', { key, title: pal.label },
        h('span', { className: 'stet-bmap-dot', style: { background: pal.stroke } }),
        pal.badge)),
      h('span', null, '— solid: canon concept · - - dashed: negative-space cut / fork')),

    // 2D SVG Graph Canvas
    model.bursts.length === 0 && model.memes.length === 0
      ? h('div', { className: 'stet-bmap-inspector', 'data-stet-bmap-empty': '' },
        'No compiled writing bursts yet. Type in the CodeMirror 6 Essay Composer — every closed burst (fluent, rollover, revision, or cut) compiles automatically into a trajectory node and semantic #meme subgraph here.')
      : h('div', { className: 'stet-bmap-stage' },
        h('svg', {
          className: 'stet-bmap-svg',
          width: scaledW,
          height: scaledH,
          viewBox: `0 0 ${layout.width} ${layout.height}`,
          role: 'img',
          'aria-label': '2D Burst Trajectory and Semantic Meme Graph',
          'data-stet-bmap-svg': '',
        },
        h('defs', null,
          h('marker', {
            id: 'stet-bmap-arrow',
            viewBox: '0 0 10 10',
            refX: '9',
            refY: '5',
            markerWidth: '5',
            markerHeight: '5',
            orient: 'auto-start-reverse',
          }, h('path', { d: 'M 0 1 L 10 5 L 0 9 z', fill: 'rgba(148, 163, 184, 0.72)' }))),

        // Subtle Horizontal Band Labels
        h('text', { x: 14, y: 24, fill: 'rgba(148, 163, 184, 0.45)', fontSize: '10.5', fontWeight: '600' },
          'L2 KEYSTROKE BURST TRAJECTORY (CHRONOLOGICAL & FORKS)'),
        layout.memeBandY ? h('text', { x: 14, y: layout.memeBandY - 38, fill: 'rgba(148, 163, 184, 0.45)', fontSize: '10.5', fontWeight: '600' },
          'SEMANTIC #MEME SUBGRAPHS (CANON CONCEPTS & GHOST CUTS)') : null,
        layout.bottomBandY ? h('text', { x: 14, y: layout.bottomBandY - 36, fill: 'rgba(148, 163, 184, 0.45)', fontSize: '10.5', fontWeight: '600' },
          'SETTLED BLOCKS (COMPILES_FROM) & LINEAGE GLOSSES') : null,

        // Directed & Semantic Bezier Edges
        h('g', { 'data-stet-bmap-edges': '' },
          layout.edges.map((edge) => {
            const highlighted = !incidentIds || (incidentIds.has(edge.sourceId) && incidentIds.has(edge.targetId))
            return h('path', {
              key: edge.id,
              d: edge.pathD,
              fill: 'none',
              stroke: edge.style.stroke,
              strokeWidth: highlighted ? edge.style.width + 0.5 : edge.style.width,
              strokeDasharray: edge.style.dash || undefined,
              opacity: highlighted ? 0.95 : 0.22,
              markerEnd: 'url(#stet-bmap-arrow)',
              'data-stet-bmap-edge': edge.type,
              'data-stet-bmap-ghost': edge.isGhostCut ? 'true' : 'false',
            })
          })),

        // Graph Nodes across all 3 bands
        h('g', { 'data-stet-bmap-nodes': '' },
          layout.nodes.map((n) => {
            const isSel = selectedEntry && selectedEntry.id === n.id
            const dimmed = incidentIds && !incidentIds.has(n.id)
            const opacity = dimmed ? 0.34 : 1.0

            if (n.band === 'burst') {
              const pal = POSTURE_PALETTE[n.posture] || POSTURE_PALETTE.fluent
              return h('g', {
                key: n.id,
                className: 'stet-bmap-node',
                transform: `translate(${n.x}, ${n.y})`,
                opacity,
                'data-stet-bmap-burst-node': n.id,
                'data-stet-bmap-posture': n.posture,
                onClick: () => setSelectedNodeId(n.id),
              },
              isSel ? h('circle', {
                r: n.r + 6,
                fill: 'none',
                stroke: pal.stroke,
                strokeWidth: 1.5,
                strokeDasharray: '3 2',
              }) : null,
              h('circle', {
                r: n.r,
                fill: pal.fill,
                stroke: pal.stroke,
                strokeWidth: isSel ? 2.6 : 1.8,
                strokeDasharray: n.posture === 'cut' || n.posture === 'open' ? '4 2' : undefined,
              }),
              h('text', {
                textAnchor: 'middle',
                dy: '4',
                fill: 'rgb(249, 250, 251)',
                fontSize: '10.5',
                fontWeight: '700',
              }, `B${n.data.ord + 1}`),
              h('text', {
                textAnchor: 'middle',
                y: n.r + 14,
                fill: 'rgba(226, 232, 240, 0.9)',
                fontSize: '10',
              }, n.subtitle),
              h('text', {
                textAnchor: 'middle',
                y: n.r + 26,
                fill: 'rgba(148, 163, 184, 0.72)',
                fontSize: '9.5',
              }, `+${n.data.charsInserted}/-${n.data.charsDeleted} · ${n.data.blockId}`))
            }

            if (n.band === 'meme') {
              const w = n.width || 96
              const hgt = n.height || 28
              const pureGhost = Boolean(n.data.isPureGhost)
              const scaffolding = Boolean(n.data.isPromptScaffolding)
              const stroke = pureGhost
                ? 'rgb(217, 70, 239)'
                : scaffolding
                  ? 'rgb(56, 189, 248)'
                  : 'rgb(96, 165, 250)'
              const fill = pureGhost
                ? 'rgba(168, 85, 247, 0.16)'
                : scaffolding
                  ? 'rgba(14, 165, 233, 0.16)'
                  : 'rgba(37, 99, 235, 0.20)'
              return h('g', {
                key: n.id,
                className: 'stet-bmap-node',
                transform: `translate(${n.x}, ${n.y})`,
                opacity,
                'data-stet-bmap-meme-node': n.data.label,
                onClick: () => setSelectedNodeId(n.id),
              },
              h('rect', {
                x: -w / 2,
                y: -hgt / 2,
                width: w,
                height: hgt,
                rx: 14,
                fill,
                stroke,
                strokeWidth: isSel ? 2.4 : 1.4,
                strokeDasharray: pureGhost || scaffolding ? '4 2' : undefined,
              }),
              h('text', {
                textAnchor: 'middle',
                dy: '4',
                fill: 'rgb(241, 245, 249)',
                fontSize: '10.5',
                fontWeight: '600',
              }, shortSnippet(n.title, 18)),
              h('text', {
                textAnchor: 'middle',
                y: hgt / 2 + 12,
                fill: 'rgba(148, 163, 184, 0.78)',
                fontSize: '9.5',
              }, n.subtitle))
            }

            // Band 3: Settled Block, Trace Gloss, or External Collision Node
            const w = n.width || 142
            const hgt = n.height || 38
            const stroke = n.band === 'gloss'
              ? 'rgb(251, 113, 133)'
              : n.band === 'external'
                ? 'rgb(250, 204, 21)'
                : 'rgb(52, 211, 153)'
            return h('g', {
              key: n.id,
              className: 'stet-bmap-node',
              transform: `translate(${n.x}, ${n.y})`,
              opacity,
              'data-stet-bmap-bottom-node': n.id,
              onClick: () => setSelectedNodeId(n.id),
            },
            h('rect', {
              x: -w / 2,
              y: -hgt / 2,
              width: w,
              height: hgt,
              rx: 8,
              fill: 'rgba(30, 41, 59, 0.75)',
              stroke,
              strokeWidth: isSel ? 2.3 : 1.2,
            }),
            h('text', {
              textAnchor: 'middle',
              y: -3,
              fill: stroke,
              fontSize: '10',
              fontWeight: '600',
            }, shortSnippet(n.title, 20)),
            h('text', {
              textAnchor: 'middle',
              y: 11,
              fill: 'rgba(226, 232, 240, 0.88)',
              fontSize: '9.5',
            }, shortSnippet(n.subtitle, 21)))
          }))),
      ),

    // Interactive Selected Node Telemetry & Semantic Subgraph Inspector
    selectedEntry ? h('div', {
      className: 'stet-bmap-inspector',
      'data-stet-bmap-inspector': selectedEntry.id,
    },
    selectedEntry.band === 'burst' ? (() => {
      const b = selectedEntry.data
      const pal = POSTURE_PALETTE[b.posture] || POSTURE_PALETTE.fluent
      const burstMemes = layout.edges
        .filter((e) => e.sourceId === b.id && layout.nodesById.get(e.targetId)?.band === 'meme')
        .map((e) => ({
          edge: e,
          meme: layout.nodesById.get(e.targetId)?.data,
        }))
        .filter((x) => x.meme)
      const burstDpo = model.dpoPairs.filter((p) => p.meme_or_node_id === b.id)

      return h(React.Fragment, null,
        h('div', { style: { display: 'flex', flexWrap: 'wrap', alignItems: 'center', justifyContent: 'space-between', gap: '8px' } },
          h('div', { style: { display: 'flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap' } },
            h('strong', null, `Burst #${b.ord + 1} · Paragraph ${b.blockId}`),
            h('span', { className: 'stet-bmap-chip', style: { color: pal.stroke } }, pal.badge),
            h('span', { className: 'stet-bmap-chip' }, `closed by: ${b.closeReason}`)),
          !compact && b.docId && typeof onOpenEssay === 'function'
            ? h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnSm',
              onClick: () => onOpenEssay(b.docId),
            }, 'Open in Composer')
            : null),

        h('div', { className: 'stet-bmap-metrics' },
          h('span', { className: 'stet-bmap-chip' }, `+${b.charsInserted} ins / −${b.charsDeleted} del`),
          h('span', { className: 'stet-bmap-chip' }, `span: ${(b.durationMs / 1000).toFixed(2)}s`),
          b.dwellP50Us !== null ? h('span', { className: 'stet-bmap-chip' }, `dwell p50: ${Math.round(b.dwellP50Us / 1000)}ms`) : null,
          b.flightP50Us !== null ? h('span', { className: 'stet-bmap-chip' }, `flight p50: ${Math.round(b.flightP50Us / 1000)}ms`) : null,
          b.rolloverRate !== null ? h('span', { className: 'stet-bmap-chip' }, `rollover: ${Math.round(b.rolloverRate * 100)}%`) : null,
          b.rhythmBreaks > 0 ? h('span', { className: 'stet-bmap-chip' }, `rhythm breaks: ${b.rhythmBreaks}`) : null,
          b.stallGaps > 0 ? h('span', { className: 'stet-bmap-chip' }, `stall gaps: ${b.stallGaps}`) : null,
          b.undoCount > 0 ? h('span', { className: 'stet-bmap-chip' }, `undos: ${b.undoCount}`) : null),

        b.insertedText
          ? h('div', { className: 'stet-bmap-diffIns' }, renderCjk(React, `+ ${b.insertedText}`))
          : (!b.deletedText ? h('div', { className: 'stet-bmap-diffIns' }, renderCjk(React, b.content)) : null),
        b.deletedText
          ? h('div', { className: 'stet-bmap-diffDel' }, renderCjk(React, `− ${b.deletedText}  (negative-space cut)`))
          : null,

        burstMemes.length > 0 ? h('div', { className: 'stet-bmap-metrics' },
          h('span', { style: { fontSize: '11.5px', opacity: 0.75 } }, 'Burst semantic concepts:'),
          burstMemes.map(({ edge, meme }) => h('button', {
            key: edge.id,
            type: 'button',
            className: 'stet-bmap-chip',
            style: {
              cursor: 'pointer',
              border: edge.isGhostCut ? '1px dashed rgb(217, 70, 239)' : '1px solid rgba(96, 165, 250, 0.5)',
              color: 'inherit',
            },
            onClick: () => setSelectedNodeId(meme.id),
          }, `#${meme.label}${edge.isGhostCut ? ' (cut)' : ''}`))) : null,

        burstDpo.length > 0 ? h('div', { style: { fontSize: '11.5px', opacity: 0.88 } },
          `Harvested burst_rewrite DPO pair: preferred “${shortSnippet(burstDpo[0].preferred_text, 54)}” over “${shortSnippet(burstDpo[0].rejected_text, 54)}”`) : null,
      )
    })() : selectedEntry.band === 'meme' ? (() => {
      const m = selectedEntry.data
      const touchingEdges = layout.edges.filter((e) => e.sourceId === m.id || e.targetId === m.id)
      return h(React.Fragment, null,
        h('div', { style: { display: 'flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap' } },
          h('strong', null, `#${m.label}`),
          h('span', { className: 'stet-bmap-chip' }, `surviving canon hits: ${m.canonCount}`),
          h('span', { className: 'stet-bmap-chip' }, `negative-space ghost cuts: ${m.ghostCount}`)),
        h('div', { className: 'stet-bmap-metrics' },
          touchingEdges.map((e) => {
            const otherId = e.sourceId === m.id ? e.targetId : e.sourceId
            const other = layout.nodesById.get(otherId)
            if (!other) return null
            return h('span', { key: e.id, className: 'stet-bmap-chip' },
              h('button', {
                type: 'button',
                style: { border: 0, background: 'transparent', color: 'inherit', cursor: 'pointer', padding: 0, font: 'inherit' },
                onClick: () => setSelectedNodeId(other.id),
              }, `${other.title} (${e.isGhostCut ? 'ghost cut' : e.type})`),
              e.status === 'proposed' && typeof callV8 === 'function' ? h('button', {
                type: 'button',
                style: { border: 0, background: 'transparent', color: 'rgb(52, 211, 153)', cursor: 'pointer', padding: '0 3px', fontWeight: 700 },
                title: 'Attest arrow as canon',
                onClick: async () => {
                  try {
                    await callV8('attest_arrow', { arrow_id: e.id, standing: 'canon' })
                    await loadBurstRpc()
                    onGraphMutated?.()
                  } catch { /* ignore */ }
                },
              }, '✓') : null)
          })))
    })() : h(React.Fragment, null,
      h('strong', null, renderCjk(React, selectedEntry.title)),
      h('div', { style: { whiteSpace: 'pre-wrap', opacity: 0.9 } }, renderCjk(React, selectedEntry.data?.content || ''))),
    ) : null,
    )
  }
}
