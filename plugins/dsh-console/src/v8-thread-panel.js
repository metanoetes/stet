// Right-Panel Thread / Prompt / Draft Breakdown & Context Subgraph (`src/v8-thread-panel.js`).
//
// Entry Point #2 of `@stet/dsh-console`: opens inside DSH's native per-session right side panel
// (`sidebarRight`), scoped strictly to the active thread's prompts, bound Draft/bursts, active
// `#meme` anchors, and 1-2 hop vault context subgraph (`walk_arrows`). Zero full-vault dumps.
//
// Pure model & layout functions (`buildThreadSubgraphModel`, `computeThreadSubgraphLayout`) have
// zero DOM measurement or external dependencies so they run identically in browsers and Node/JSDOM.

import { renderCjk } from '../../../packages/ui-shared/src/cjk-bridge.js'
import { hasDraftBridge, openDocInDraft, subscribeDraftBridge } from '../../../packages/ui-shared/src/draft-bridge.js'
import { createV8BurstMap } from '../../../packages/ui-shared/src/v8-burst-map.js'
import {
  callFieldHost,
  deriveEssayTitle,
  isBurstSnapshotNode,
  nodeProvenance,
  nodeTitle,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
} from '../../../packages/ui-shared/src/v8-field.js'

export const STET_THREAD_TAB_ID = '@stet/dsh-console/thread'
export const STET_THREAD_TAB_KIND = 'stet-thread'

export const SUBGRAPH_LENSES = Object.freeze([
  Object.freeze({ id: 'default', label: 'Context', title: 'Balanced context subgraph around this thread' }),
  Object.freeze({ id: 'spar', label: 'Tensions', title: 'Surface contradictions, objections, and unbacked claims' }),
  Object.freeze({ id: 'lineage', label: 'Lineage', title: 'Trace supersessions and temporal evolution' }),
  Object.freeze({ id: 'crossover', label: 'Bridges', title: 'Find cross-domain conceptual bridges' }),
])

export const ROLE_PALETTE = Object.freeze({
  prompt: Object.freeze({
    fill: 'rgba(212, 175, 55, 0.22)',
    stroke: '#D4AF37',
    label: 'Prompt',
  }),
  draft: Object.freeze({
    fill: 'rgba(52, 211, 153, 0.20)',
    stroke: '#34D399',
    label: 'Draft',
  }),
  meme: Object.freeze({
    fill: 'rgba(224, 154, 86, 0.22)',
    stroke: '#E09A56',
    label: '#meme',
  }),
  ghost_meme: Object.freeze({
    fill: 'rgba(244, 114, 182, 0.16)',
    stroke: '#F472B6',
    label: 'Ghost cut',
  }),
  context: Object.freeze({
    fill: 'rgba(148, 163, 184, 0.18)',
    stroke: '#94A3B8',
    label: 'Context',
  }),
  contested: Object.freeze({
    fill: 'rgba(248, 113, 113, 0.22)',
    stroke: '#F87171',
    label: 'Contested',
  }),
  superseded: Object.freeze({
    fill: 'rgba(251, 191, 36, 0.20)',
    stroke: '#FBBF24',
    label: 'Superseded',
  }),
})

function truncateLabel(text, maxLen = 22) {
  const clean = String(text ?? '').replace(/\s+/g, ' ').trim()
  if (!clean) return 'Untitled'
  return clean.length > maxLen ? `${clean.slice(0, maxLen - 1)}\u2026` : clean
}

function edgeTone(type, status) {
  const t = String(type || '')
  if (status === 'pruned') return 'muted'
  if (t === 'contradicts' || t === 'stet:objection_to' || t === 'stet:falsifier_of' || t === 'rejects') return 'contested'
  if (t === 'supersedes') return 'superseded'
  if (t === 'supports' || t === 'synthesizes' || t === 'compiles_from' || t === 'stet:evidence_for') return 'support'
  if (t === 'tagged_with') return 'meme'
  return 'neutral'
}

/**
 * Assemble a focused, bounded thread/prompt/draft breakdown and context subgraph model from
 * `get_session_turns`, `composition_sync`, optional `burst_graph`, and `walk_arrows`.
 *
 * Pure function — deterministic, side-effect free, testable in Node without DOM.
 */
export function buildThreadSubgraphModel({
  sessionId = null,
  sessionTurns = null,
  compositionSync = null,
  boundDocNode = null,
  burstGraph = null,
  walkResult = null,
  lens = 'default',
} = {}) {
  const nodesById = new Map()
  const edgesById = new Map()
  const rawNodesById = new Map()

  const turnNodes = Array.isArray(sessionTurns?.nodes) ? sessionTurns.nodes : []
  const turnArrows = Array.isArray(sessionTurns?.arrows) ? sessionTurns.arrows : []
  const boundDocId = (typeof compositionSync?.bound_doc_id === 'string' && compositionSync.bound_doc_id.trim())
    ? compositionSync.bound_doc_id.trim()
    : (typeof boundDocNode?.id === 'string' ? boundDocNode.id : null)

  const prompts = []
  const replies = []
  const memesById = new Map()
  const draftBlocks = []
  const draftBursts = []
  const collisions = []

  const registerRaw = (node) => {
    if (node && typeof node.id === 'string' && node.id && !rawNodesById.has(node.id)) {
      rawNodesById.set(node.id, node)
    }
  }

  // 1. Thread prompts, replies, and session-tagged #memes.
  const sortedTurns = [...turnNodes].sort((a, b) => (a.created_at || 0) - (b.created_at || 0))
  let promptOrdinal = 0
  for (const n of sortedTurns) {
    if (!n || typeof n.id !== 'string') continue
    registerRaw(n)
    if (n.kind === 'turn_user') {
      promptOrdinal += 1
      const title = truncateLabel(nodeTitle(n, 48), 28)
      const entry = {
        id: n.id,
        role: 'prompt',
        ordinal: promptOrdinal,
        shortTag: `P${promptOrdinal}`,
        label: title,
        fullText: n.content || '',
        kind: n.kind,
        provenance: nodeProvenance(n),
        createdAt: n.created_at || 0,
        memeIds: [],
        node: n,
      }
      prompts.push(entry)
      nodesById.set(n.id, entry)
    } else if (n.kind === 'turn_assistant') {
      replies.push(n)
    } else if (n.kind === 'meme' || n.kind === 'motif') {
      const label = truncateLabel(nodeTitle(n, 32), 22)
      const entry = {
        id: n.id,
        role: 'meme',
        isGhost: false,
        canonHits: 1,
        ghostHits: 0,
        promptHits: 1,
        label,
        fullText: n.content || '',
        kind: n.kind,
        provenance: nodeProvenance(n),
        createdAt: n.created_at || 0,
        node: n,
      }
      memesById.set(n.id, entry)
      nodesById.set(n.id, entry)
    }
  }

  // Attach tagged_with meme links onto prompts and edges.
  for (const a of turnArrows) {
    if (!a || !a.id || !a.source_id || !a.target_id) continue
    if (a.status === 'pruned') continue
    if (nodesById.has(a.source_id) && nodesById.has(a.target_id)) {
      const src = nodesById.get(a.source_id)
      if (src.role === 'prompt' && memesById.has(a.target_id) && !src.memeIds.includes(a.target_id)) {
        src.memeIds.push(a.target_id)
      }
      edgesById.set(a.id, {
        id: a.id,
        sourceId: a.source_id,
        targetId: a.target_id,
        role: a.role || 'associative',
        type: a.type || 'tagged_with',
        status: a.status || 'canon',
        tone: edgeTone(a.type, a.status),
        rationale: parseArrowMeta(a).rationale || '',
      })
    }
  }

  // Chain consecutive prompts subtly so the thread progression reads left-to-right.
  for (let i = 1; i < prompts.length; i += 1) {
    const prev = prompts[i - 1]
    const curr = prompts[i]
    const synthId = `thread_seq:${prev.id}:${curr.id}`
    if (!edgesById.has(synthId)) {
      edgesById.set(synthId, {
        id: synthId,
        sourceId: prev.id,
        targetId: curr.id,
        role: 'causal',
        type: 'replies_to',
        status: 'canon',
        tone: 'neutral',
        synthetic: true,
        rationale: 'Thread sequence',
      })
    }
  }

  // 2. Bound Draft document, settled blocks, bursts, and burst canon/ghost #memes.
  let draftSummary = null
  if (boundDocId) {
    if (boundDocNode) registerRaw(boundDocNode)
    const local = boundDocNode ? parseLocalMeta(boundDocNode) : {}
    const draftLabel = boundDocNode
      ? deriveEssayTitle(boundDocNode.content, local.title || 'Draft')
      : 'Bound Draft'
    const draftEntry = {
      id: boundDocId,
      role: 'draft',
      isRootDraft: true,
      shortTag: 'Draft',
      label: truncateLabel(draftLabel, 26),
      fullText: boundDocNode?.content || '',
      kind: boundDocNode?.kind || 'block',
      provenance: boundDocNode ? nodeProvenance(boundDocNode) : 'signed',
      createdAt: boundDocNode?.created_at || 0,
      mirrorPath: typeof local.mirror_path === 'string' ? local.mirror_path : '',
      node: boundDocNode || { id: boundDocId, kind: 'block', content: draftLabel },
    }
    nodesById.set(boundDocId, draftEntry)

    const bgBlocks = Array.isArray(burstGraph?.block_nodes) ? burstGraph.block_nodes : []
    const bgBursts = Array.isArray(burstGraph?.burst_nodes) ? burstGraph.burst_nodes : []
    const bgMemes = Array.isArray(burstGraph?.meme_nodes) ? burstGraph.meme_nodes : []
    const bgArrows = Array.isArray(burstGraph?.arrows) ? burstGraph.arrows : []
    const bgWitnesses = Array.isArray(burstGraph?.witnesses) ? burstGraph.witnesses : []
    const bgDpo = Array.isArray(burstGraph?.dpo_pairs) ? burstGraph.dpo_pairs : []
    const memePromptHits = (burstGraph?.meme_prompt_hits && typeof burstGraph.meme_prompt_hits === 'object')
      ? burstGraph.meme_prompt_hits
      : {}

    for (const blk of bgBlocks) {
      if (!blk || !blk.id) continue
      registerRaw(blk)
      if (blk.id === boundDocId) continue
      draftBlocks.push(blk)
      // Include up to 4 most recent settled blocks directly on the subgraph canvas.
      if (draftBlocks.length <= 4 && !nodesById.has(blk.id)) {
        nodesById.set(blk.id, {
          id: blk.id,
          role: 'draft',
          isRootDraft: false,
          shortTag: `B${draftBlocks.length}`,
          label: truncateLabel(nodeTitle(blk, 32), 22),
          fullText: blk.content || '',
          kind: blk.kind || 'block',
          provenance: nodeProvenance(blk),
          createdAt: blk.created_at || 0,
          node: blk,
        })
        edgesById.set(`draft_contains:${boundDocId}:${blk.id}`, {
          id: `draft_contains:${boundDocId}:${blk.id}`,
          sourceId: boundDocId,
          targetId: blk.id,
          role: 'structural',
          type: 'contains',
          status: 'canon',
          tone: 'support',
          synthetic: true,
          rationale: 'Settled block in Draft',
        })
      }
    }

    for (const b of bgBursts) {
      if (b && b.id) {
        registerRaw(b)
        draftBursts.push(b)
      }
    }

    const survivedByArrow = new Map()
    for (const w of bgWitnesses) {
      if (!w || !w.arrow_id) continue
      const prev = survivedByArrow.get(w.arrow_id) || { canon: 0, ghost: 0 }
      if (w.survived) prev.canon += 1
      else prev.ghost += 1
      survivedByArrow.set(w.arrow_id, prev)
    }

    const memeHitsFromBg = new Map()
    for (const a of bgArrows) {
      if (!a || !a.id || a.status === 'pruned') continue
      if (a.type === 'tagged_with') {
        const w = survivedByArrow.get(a.id)
        const cur = memeHitsFromBg.get(a.target_id) || { canon: 0, ghost: 0 }
        cur.canon += w ? w.canon : Number(a.canon_hits || 0)
        cur.ghost += w ? w.ghost : Number(a.ghost_hits || 0)
        memeHitsFromBg.set(a.target_id, cur)
      }
    }

    for (const m of bgMemes) {
      if (!m || !m.id) continue
      registerRaw(m)
      const hitStats = memeHitsFromBg.get(m.id) || { canon: 1, ghost: 0 }
      const isGhostOnly = hitStats.canon === 0 && hitStats.ghost > 0
      const pHits = Number(memePromptHits[m.id] || 0)
      if (memesById.has(m.id)) {
        const existing = memesById.get(m.id)
        existing.canonHits += hitStats.canon
        existing.ghostHits += hitStats.ghost
        existing.promptHits += pHits
      } else {
        const entry = {
          id: m.id,
          role: 'meme',
          isGhost: isGhostOnly,
          canonHits: hitStats.canon,
          ghostHits: hitStats.ghost,
          promptHits: pHits,
          label: truncateLabel(nodeTitle(m, 32), 22),
          fullText: m.content || '',
          kind: m.kind || 'meme',
          provenance: nodeProvenance(m),
          createdAt: m.created_at || 0,
          node: m,
        }
        memesById.set(m.id, entry)
        nodesById.set(m.id, entry)
      }
      // Link bound Draft root -> meme hub so the visual bridge is clear.
      const linkId = `draft_meme:${boundDocId}:${m.id}`
      if (!edgesById.has(linkId)) {
        edgesById.set(linkId, {
          id: linkId,
          sourceId: boundDocId,
          targetId: m.id,
          role: 'associative',
          type: isGhostOnly ? 'ghost_cut' : 'tagged_with',
          status: 'canon',
          tone: isGhostOnly ? 'contested' : 'meme',
          synthetic: true,
          rationale: isGhostOnly ? 'Negative-space cut in Draft' : 'Active concept in Draft',
        })
      }
    }

    for (const a of bgArrows) {
      if (!a || !a.id || a.status === 'pruned') continue
      if (nodesById.has(a.source_id) && nodesById.has(a.target_id) && !edgesById.has(a.id)) {
        edgesById.set(a.id, {
          id: a.id,
          sourceId: a.source_id,
          targetId: a.target_id,
          role: a.role || 'associative',
          type: a.type || 'tagged_with',
          status: a.status || 'canon',
          tone: edgeTone(a.type, a.status),
          rationale: parseArrowMeta(a).rationale || '',
        })
      }
    }

    draftSummary = {
      docId: boundDocId,
      title: draftLabel,
      mirrorPath: draftEntry.mirrorPath,
      blockCount: bgBlocks.filter((b) => b && b.id !== boundDocId).length,
      burstCount: draftBursts.length,
      dpoCount: bgDpo.length,
      ghostMemeCount: Array.from(memesById.values()).filter((m) => m.ghostHits > 0).length,
      hasOpenBurst: Boolean(burstGraph?.open_burst),
      blocks: draftBlocks,
      bursts: draftBursts,
    }
  }

  // 3. 1-2 hop Context Subgraph neighbors from `walk_arrows`.
  const unbackedSet = new Set(Array.isArray(walkResult?.unbacked_claims) ? walkResult.unbacked_claims : [])
  const walkNodes = Array.isArray(walkResult?.nodes) ? walkResult.nodes : []
  const walkArrows = Array.isArray(walkResult?.arrows) ? walkResult.arrows : []
  const inboxItems = Array.isArray(walkResult?.subconscious_inbox) ? walkResult.subconscious_inbox : []

  for (const wn of walkNodes) {
    const n = wn?.node
    if (!n || typeof n.id !== 'string') continue
    if (isBurstSnapshotNode(n)) continue
    registerRaw(n)
    const stance = typeof wn.stance === 'string' ? wn.stance : 'endorsed'
    const score = Number.isFinite(wn.score) ? wn.score : 0
    const pathArrows = Array.isArray(wn?.path?.arrow_ids) ? wn.path.arrow_ids : []
    const pathNodes = Array.isArray(wn?.path?.node_ids) ? wn.path.node_ids : []

    if (nodesById.has(n.id)) {
      // Enrich already-present seed/meme node with walk telemetry.
      const existing = nodesById.get(n.id)
      existing.walkScore = score
      existing.stance = stance
      existing.unbacked = unbackedSet.has(n.id)
      continue
    }

    if (n.kind === 'meme' || n.kind === 'motif') {
      if (memesById.size < 16) {
        const entry = {
          id: n.id,
          role: 'meme',
          isGhost: false,
          canonHits: 0,
          ghostHits: 0,
          promptHits: 0,
          walkScore: score,
          stance,
          unbacked: unbackedSet.has(n.id),
          label: truncateLabel(nodeTitle(n, 32), 22),
          fullText: n.content || '',
          kind: n.kind,
          provenance: nodeProvenance(n),
          createdAt: n.created_at || 0,
          node: n,
        }
        memesById.set(n.id, entry)
        nodesById.set(n.id, entry)
      }
      continue
    }

    if (collisions.length < 14) {
      const entry = {
        id: n.id,
        role: 'context',
        stance,
        polarity: Number.isFinite(wn.polarity) ? wn.polarity : 1,
        walkScore: score,
        unbacked: unbackedSet.has(n.id),
        pathNodeIds: pathNodes,
        pathArrowIds: pathArrows,
        label: truncateLabel(nodeTitle(n, 36), 24),
        fullText: n.content || '',
        kind: n.kind || 'block',
        provenance: nodeProvenance(n),
        createdAt: n.created_at || 0,
        node: n,
      }
      collisions.push(entry)
      nodesById.set(n.id, entry)
    }
  }

  for (const a of walkArrows) {
    if (!a || !a.id || a.status === 'pruned') continue
    if (nodesById.has(a.source_id) && nodesById.has(a.target_id) && !edgesById.has(a.id)) {
      edgesById.set(a.id, {
        id: a.id,
        sourceId: a.source_id,
        targetId: a.target_id,
        role: a.role || 'associative',
        type: a.type || 'supports',
        status: a.status || 'canon',
        tone: edgeTone(a.type, a.status),
        rationale: parseArrowMeta(a).rationale || '',
      })
    }
  }

  // Sort collisions: contested first, then superseded, then highest PPR score.
  const stanceRank = (s) => (s === 'contested' ? 0 : s === 'superseded' ? 1 : 2)
  collisions.sort((a, b) => stanceRank(a.stance) - stanceRank(b.stance) || (b.walkScore || 0) - (a.walkScore || 0))

  const memes = Array.from(memesById.values()).sort(
    (a, b) => ((b.canonHits + b.promptHits + b.ghostHits) - (a.canonHits + a.promptHits + a.ghostHits))
      || ((b.walkScore || 0) - (a.walkScore || 0)),
  )

  return {
    sessionId,
    lens,
    boundDocId,
    draftSummary,
    prompts,
    replies,
    memes,
    collisions,
    inboxItems,
    nodes: Array.from(nodesById.values()),
    nodesById,
    edges: Array.from(edgesById.values()),
    isEmpty: prompts.length === 0 && !boundDocId && memes.length === 0 && collisions.length === 0,
  }
}

/**
 * Deterministic 4-band right-panel SVG layout:
 *   Band 0 (top):    Thread Prompts (left) + Bound Draft & Blocks (right)
 *   Band 1 (middle): Active `#meme` / `motif` Anchors (bridging thread to vault)
 *   Band 2 (bottom): 1-2 Hop Vault Context Collisions (`walk_arrows`)
 */
export function computeThreadSubgraphLayout(model, { width = 520 } = {}) {
  const safeWidth = Math.max(380, Number.isFinite(width) ? width : 520)
  const padX = 36
  const innerW = safeWidth - padX * 2

  const promptNodes = model.nodes.filter((n) => n.role === 'prompt')
  const draftNodes = model.nodes.filter((n) => n.role === 'draft')
  const memeNodes = model.nodes.filter((n) => n.role === 'meme')
  const contextNodes = model.nodes.filter((n) => n.role === 'context')

  const layoutNodes = []
  const posById = new Map()

  const placeRow = (items, yBase, xStart, spanW, radius, stagger = 18) => {
    if (items.length === 0) return yBase
    const count = items.length
    const maxPerRow = Math.max(2, Math.floor(spanW / 86))
    const rows = Math.ceil(count / maxPerRow)
    for (let i = 0; i < count; i += 1) {
      const row = Math.floor(i / maxPerRow)
      const inRow = row === rows - 1 ? count - row * maxPerRow : maxPerRow
      const col = i % maxPerRow
      const step = spanW / (inRow + 1)
      const x = xStart + step * (col + 1)
      const y = yBase + row * 54 + (inRow > 3 && col % 2 === 1 ? stagger : 0)
      const item = items[i]
      const placed = { ...item, x, y, r: radius }
      layoutNodes.push(placed)
      posById.set(item.id, placed)
    }
    return yBase + (rows - 1) * 54 + (count > 3 ? stagger : 0)
  }

  let cursorY = 44
  const bands = []

  // Top band: Prompts + Bound Draft side-by-side when both exist, else full width.
  if (promptNodes.length > 0 || draftNodes.length > 0) {
    bands.push({ key: 'thread', y: cursorY - 26, label: draftNodes.length > 0 ? 'THREAD PROMPTS  ·  BOUND DRAFT' : 'THREAD PROMPTS' })
    if (promptNodes.length > 0 && draftNodes.length > 0) {
      const leftW = innerW * 0.56
      const rightW = innerW * 0.40
      const endLeft = placeRow(promptNodes.slice(0, 8), cursorY, padX, leftW, 13, 14)
      const endRight = placeRow(draftNodes.slice(0, 5), cursorY, padX + leftW + innerW * 0.04, rightW, 14, 14)
      cursorY = Math.max(endLeft, endRight) + 64
    } else if (promptNodes.length > 0) {
      cursorY = placeRow(promptNodes.slice(0, 10), cursorY, padX, innerW, 13, 14) + 64
    } else {
      cursorY = placeRow(draftNodes.slice(0, 6), cursorY, padX, innerW, 14, 14) + 64
    }
  }

  // Middle band: #meme hubs.
  if (memeNodes.length > 0) {
    bands.push({ key: 'memes', y: cursorY - 26, label: 'ACTIVE #MEME ANCHORS' })
    cursorY = placeRow(memeNodes.slice(0, 12), cursorY, padX, innerW, 15, 16) + 66
  }

  // Bottom band: Vault context collisions.
  if (contextNodes.length > 0) {
    bands.push({ key: 'context', y: cursorY - 26, label: 'CONTEXT SUBGRAPH (1–2 HOP VAULT COLLISIONS)' })
    cursorY = placeRow(contextNodes.slice(0, 12), cursorY, padX, innerW, 12, 16) + 52
  }

  const height = Math.max(210, cursorY + 12)

  const layoutEdges = []
  for (const e of model.edges) {
    const src = posById.get(e.sourceId)
    const dst = posById.get(e.targetId)
    if (!src || !dst) continue
    const dx = dst.x - src.x
    const dy = dst.y - src.y
    const dist = Math.hypot(dx, dy) || 1
    const startX = src.x + (dx / dist) * (src.r + 2)
    const startY = src.y + (dy / dist) * (src.r + 2)
    const endX = dst.x - (dx / dist) * (dst.r + 4)
    const endY = dst.y - (dy / dist) * (dst.r + 4)
    const midX = (startX + endX) / 2
    const midY = (startY + endY) / 2
    const bend = Math.abs(dy) < 12 ? -18 : (dx >= 0 ? 10 : -10)
    const ctrlX = midX - (dy / dist) * bend
    const ctrlY = midY + (dx / dist) * bend
    layoutEdges.push({
      ...e,
      d: `M ${startX.toFixed(1)} ${startY.toFixed(1)} Q ${ctrlX.toFixed(1)} ${ctrlY.toFixed(1)} ${endX.toFixed(1)} ${endY.toFixed(1)}`,
    })
  }

  return {
    width: safeWidth,
    height,
    bands,
    nodes: layoutNodes,
    nodesById: posById,
    edges: layoutEdges,
  }
}

/**
 * Collect up to 12 highest-signal seed IDs for `walk_arrows` context expansion.
 */
export function selectContextSeedIds({ boundDocId = null, sessionTurns = null, burstGraph = null } = {}) {
  const seeds = []
  const push = (id) => {
    if (typeof id === 'string' && id && !seeds.includes(id) && seeds.length < 12) {
      seeds.push(id)
    }
  }
  if (boundDocId) push(boundDocId)
  const turnNodes = Array.isArray(sessionTurns?.nodes) ? sessionTurns.nodes : []
  // Prioritize active #memes from this thread, then recent human prompts.
  for (const n of turnNodes) {
    if (n && (n.kind === 'meme' || n.kind === 'motif')) push(n.id)
  }
  const bgMemes = Array.isArray(burstGraph?.meme_nodes) ? burstGraph.meme_nodes : []
  for (const m of bgMemes) {
    if (m?.id) push(m.id)
  }
  const prompts = turnNodes.filter((n) => n && n.kind === 'turn_user')
  for (let i = prompts.length - 1; i >= 0; i -= 1) {
    push(prompts[i].id)
  }
  const bgBlocks = Array.isArray(burstGraph?.block_nodes) ? burstGraph.block_nodes : []
  for (const b of bgBlocks) {
    if (b?.id) push(b.id)
  }
  return seeds
}

const THREAD_PANEL_CSS = `
.stet-tp-shell {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  overflow: hidden;
  background: var(--dsw-alias-bg-base, #090909);
  color: var(--dsw-alias-label-primary, #F6F3EC);
  font-family: var(--dsw-font-family, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif);
  font-size: 12.5px;
}
.stet-tp-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  padding: 8px 12px;
  border-bottom: 0.5px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.18));
  background: var(--dsw-alias-bg-layer-1, #111110);
  flex: none;
}
.stet-tp-title {
  font-size: 12.5px;
  font-weight: 600;
  letter-spacing: -0.01em;
  display: inline-flex;
  align-items: center;
  gap: 5px;
  margin-right: auto;
}
.stet-tp-gold { color: var(--dsw-alias-state-business-primary, #D4AF37); }
.stet-tp-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 24px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--dsw-radius-sm, 4px);
  background: transparent;
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.22));
  color: var(--dsw-alias-label-secondary, #B4AEA0);
  font: inherit;
  font-size: 11px;
  cursor: pointer;
  white-space: nowrap;
  transition: background 120ms ease, color 120ms ease;
}
.stet-tp-btn:hover:not(:disabled) {
  background: var(--dsw-alias-interactive-bg-hover, rgba(212, 175, 55, 0.1));
  color: var(--dsw-alias-label-primary, #F6F3EC);
}
.stet-tp-btn[aria-pressed="true"], .stet-tp-btn--active {
  background: var(--dsw-alias-interactive-bg-active, rgba(212, 175, 55, 0.18));
  color: var(--dsw-alias-label-primary, #F6F3EC);
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-selected, #D4AF37);
  font-weight: 600;
}
.stet-tp-btn:disabled { opacity: 0.45; cursor: not-allowed; }
.stet-tp-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px;
  padding: 6px 12px;
  border-bottom: 0.5px solid var(--dsw-alias-border-l1, rgba(212, 175, 55, 0.1));
  background: var(--dsw-alias-bg-base, #090909);
  flex: none;
}
.stet-tp-stats {
  font-size: 11px;
  color: var(--dsw-alias-label-tertiary, #7F796D);
  margin-left: auto;
}
.stet-tp-body {
  flex: 1 1 auto;
  min-height: 0;
  overflow-y: auto;
  padding: 10px 12px 24px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.stet-tp-svgCard {
  border-radius: var(--dsw-radius-md, 6px);
  border: 0.5px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.18));
  background: var(--dsw-alias-bg-layer-1, #111110);
  overflow: hidden;
}
.stet-tp-svg {
  display: block;
  width: 100%;
  height: auto;
  user-select: none;
}
.stet-tp-legend {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  border-top: 0.5px solid var(--dsw-alias-border-l1, rgba(212, 175, 55, 0.1));
  font-size: 10.5px;
  color: var(--dsw-alias-label-tertiary, #7F796D);
}
.stet-tp-dot {
  display: inline-block;
  width: 7px;
  height: 7px;
  border-radius: 999px;
  margin-right: 4px;
  vertical-align: middle;
}
.stet-tp-card {
  border-radius: var(--dsw-radius-md, 6px);
  border: 0.5px solid var(--dsw-alias-border-l2, rgba(212, 175, 55, 0.16));
  background: var(--dsw-alias-card-fill, #11110F);
  padding: 9px 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.stet-tp-card--clickable { cursor: pointer; }
.stet-tp-card--clickable:hover { background: var(--dsw-alias-card-fill-hover, #191815); }
.stet-tp-card--selected {
  border-color: var(--dsw-alias-border-selected, #D4AF37);
}
.stet-tp-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 5px;
  font-size: 11px;
}
.stet-tp-pill {
  display: inline-flex;
  align-items: center;
  padding: 1px 6px;
  border-radius: 999px;
  font-size: 10px;
  font-weight: 500;
  background: var(--dsw-alias-interactive-bg-hover, rgba(212, 175, 55, 0.1));
  color: var(--dsw-alias-label-secondary, #B4AEA0);
}
.stet-tp-pill--gold { background: rgba(212, 175, 55, 0.16); color: #D4AF37; }
.stet-tp-pill--emerald { background: rgba(52, 211, 153, 0.16); color: #34D399; }
.stet-tp-pill--contested { background: rgba(248, 113, 113, 0.18); color: #F87171; }
.stet-tp-pill--superseded { background: rgba(251, 191, 36, 0.18); color: #FBBF24; }
.stet-tp-excerpt {
  font-size: 12px;
  line-height: 1.5;
  color: var(--dsw-alias-label-primary, #F6F3EC);
  white-space: pre-wrap;
  word-break: break-word;
}
.stet-tp-empty {
  padding: 24px 14px;
  text-align: center;
  color: var(--dsw-alias-label-secondary, #B4AEA0);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
}
.stet-tp-tabTitleWrap {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.stet-tp-headerBtn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 26px;
  padding: 0 8px;
  border: 0;
  border-radius: var(--dsw-radius-md, 6px);
  background: transparent;
  color: var(--dsw-alias-label-secondary, inherit);
  font: inherit;
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
  transition: background 120ms ease, color 120ms ease;
}
.stet-tp-headerBtn:hover {
  background: var(--dsw-alias-interactive-bg-hover, rgba(212, 175, 55, 0.12));
  color: var(--dsw-alias-label-primary, inherit);
}
`

function nodeVisual(node) {
  if (node.role === 'prompt') return ROLE_PALETTE.prompt
  if (node.role === 'draft') return ROLE_PALETTE.draft
  if (node.role === 'meme') return node.isGhost ? ROLE_PALETTE.ghost_meme : ROLE_PALETTE.meme
  if (node.stance === 'contested') return ROLE_PALETTE.contested
  if (node.stance === 'superseded') return ROLE_PALETTE.superseded
  return ROLE_PALETTE.context
}

function edgeStroke(tone) {
  switch (tone) {
    case 'contested': return '#F87171'
    case 'superseded': return '#FBBF24'
    case 'support': return '#34D399'
    case 'meme': return '#D4AF37'
    case 'muted': return 'rgba(148, 163, 184, 0.25)'
    default: return 'rgba(180, 174, 160, 0.45)'
  }
}

export function createStetSubgraphIcon(React) {
  const h = React.createElement
  return function StetSubgraphIcon({ size = 14 } = {}) {
    const dim = typeof size === 'number' && Number.isFinite(size) && size > 0 ? size : 14
    return h('svg', {
      width: dim,
      height: dim,
      viewBox: '0 0 24 24',
      fill: 'none',
      'aria-hidden': true,
      focusable: false,
    },
      h('circle', { cx: 12, cy: 5.5, r: 2.5, stroke: 'currentColor', strokeWidth: 1.6 }),
      h('circle', { cx: 6, cy: 17.5, r: 2.5, stroke: 'currentColor', strokeWidth: 1.6 }),
      h('circle', { cx: 18, cy: 17.5, r: 2.5, stroke: 'currentColor', strokeWidth: 1.6 }),
      h('path', {
        d: 'M10.7 7.8L7.3 15.2M13.3 7.8L16.7 15.2M8.5 17.5h7',
        stroke: 'currentColor',
        strokeWidth: 1.4,
        strokeLinecap: 'round',
      }))
  }
}

export function createThreadBreakdownPanel(React, options = {}) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useRef, useState } = React
  const BurstSemanticMap = createV8BurstMap(React)
  const SubgraphIcon = createStetSubgraphIcon(React)

  return function ThreadBreakdownPanel({
    sessionId = null,
    tabVisible = true,
    onOpenFullConsole = options.onOpenFullConsole || null,
    onOpenInDraft = options.onOpenInDraft || null,
    fetchImpl = options.fetchImpl || globalThis.fetch,
    callV8: injectedCallV8 = options.callV8 || null,
  } = {}) {
    const callV8 = useCallback(
      (method, params = {}) => (
        typeof injectedCallV8 === 'function'
          ? injectedCallV8(method, params)
          : callFieldHost(method, params, fetchImpl)
      ),
      [injectedCallV8, fetchImpl],
    )

    const [lens, setLens] = useState('default')
    const [section, setSection] = useState('overview') // 'overview' | 'prompts' | 'draft' | 'context'
    const [loading, setLoading] = useState(true)
    const [error, setError] = useState(null)
    const [data, setData] = useState(null)
    const [selectedNodeId, setSelectedNodeId] = useState(null)
    const [hoveredNodeId, setHoveredNodeId] = useState(null)
    const [expandedSubgraph, setExpandedSubgraph] = useState(null)
    const [showBurstMap, setShowBurstMap] = useState(false)
    const [draftAvailable, setDraftAvailable] = useState(
      () => typeof onOpenInDraft === 'function' || hasDraftBridge(),
    )

    const mountedRef = useRef(true)
    const seqRef = useRef(0)

    useEffect(() => {
      mountedRef.current = true
      return () => { mountedRef.current = false }
    }, [])

    useEffect(() => {
      if (typeof onOpenInDraft === 'function') {
        setDraftAvailable(true)
        return undefined
      }
      setDraftAvailable(hasDraftBridge())
      return subscribeDraftBridge((available) => setDraftAvailable(available))
    }, [onOpenInDraft])

    const loadContext = useCallback(async ({ activeLens = lens } = {}) => {
      const seq = ++seqRef.current
      if (mountedRef.current) {
        setLoading(true)
        setError(null)
      }
      try {
        const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
        const [compSync, sessionTurns] = await Promise.all([
          sid ? callV8('composition_sync', { session_id: sid }).catch(() => null) : Promise.resolve(null),
          sid
            ? callV8('get_session_turns', { session_id: sid, limit: 80, include_assistant: true }).catch(() => null)
            : Promise.resolve(null),
        ])

        const boundDocId = (typeof compSync?.bound_doc_id === 'string' && compSync.bound_doc_id.trim())
          ? compSync.bound_doc_id.trim()
          : null

        const [burstGraph, boundDocRes] = boundDocId
          ? await Promise.all([
              callV8('burst_graph', { doc_id: boundDocId }).catch(() => null),
              callV8('get_nodes_by_ids', { ids: [boundDocId] }).catch(() => null),
            ])
          : [null, null]

        const boundDocNode = Array.isArray(boundDocRes?.nodes)
          ? (boundDocRes.nodes.find((n) => n && n.id === boundDocId) || null)
          : (Array.isArray(boundDocRes) ? (boundDocRes.find((n) => n && n.id === boundDocId) || null) : null)

        const seedIds = selectContextSeedIds({ boundDocId, sessionTurns, burstGraph })
        const walkResult = seedIds.length > 0
          ? await callV8('walk_arrows', {
              seed_ids: seedIds,
              lens: activeLens,
              limit: 32,
              min_score: 0.01,
            }).catch(() => null)
          : null

        if (!mountedRef.current || seq !== seqRef.current) return
        setData({
          sessionId: sid,
          sessionTurns,
          compositionSync: compSync,
          boundDocNode,
          burstGraph,
          walkResult,
          lens: activeLens,
        })
        setExpandedSubgraph(null)
        setLoading(false)
      } catch (err) {
        if (!mountedRef.current || seq !== seqRef.current) return
        setError(err && err.message ? err.message : String(err))
        setLoading(false)
      }
    }, [callV8, sessionId, lens])

    useEffect(() => {
      if (tabVisible) {
        void loadContext({ activeLens: lens })
      }
    }, [tabVisible, sessionId, lens, loadContext])

    const model = useMemo(
      () => buildThreadSubgraphModel(data || { sessionId, lens }),
      [data, sessionId, lens],
    )
    const layout = useMemo(() => computeThreadSubgraphLayout(model, { width: 520 }), [model])

    const activeNodeId = (selectedNodeId && model.nodesById.has(selectedNodeId))
      ? selectedNodeId
      : (model.boundDocId && model.nodesById.has(model.boundDocId)
        ? model.boundDocId
        : (model.prompts[model.prompts.length - 1]?.id || model.memes[0]?.id || model.nodes[0]?.id || null))

    const activeNode = activeNodeId ? model.nodesById.get(activeNodeId) : null
    const focusId = hoveredNodeId || activeNodeId
    const neighborhood = useMemo(() => {
      if (!focusId) return null
      const set = new Set([focusId])
      for (const e of layout.edges) {
        if (e.sourceId === focusId || e.targetId === focusId) {
          set.add(e.sourceId)
          set.add(e.targetId)
        }
      }
      return set
    }, [focusId, layout.edges])

    const activeEdges = useMemo(() => {
      if (!activeNodeId) return []
      return model.edges.filter((e) => e.sourceId === activeNodeId || e.targetId === activeNodeId)
    }, [activeNodeId, model.edges])

    const handleOpenDraft = (docId) => {
      if (!docId) return
      if (typeof onOpenInDraft === 'function') {
        onOpenInDraft(docId)
      } else {
        openDocInDraft(docId)
      }
    }

    const inspectNodeOneHop = async (nodeId) => {
      if (!nodeId) return
      try {
        const res = await callV8('get_node_subgraph', { content_node_id: nodeId })
        if (mountedRef.current) setExpandedSubgraph({ nodeId, subgraph: res })
      } catch (err) {
        if (mountedRef.current) setError(err && err.message ? err.message : String(err))
      }
    }

    return h('section', {
      className: 'stet-tp-shell',
      'data-stet-thread-panel': '',
      'data-stet-session-id': sessionId || '',
    },
      h('style', null, THREAD_PANEL_CSS),
      h('header', { className: 'stet-tp-header' },
        h('span', { className: 'stet-tp-title' },
          h('span', { className: 'stet-tp-gold' }, h(SubgraphIcon, { size: 14 })),
          'Thread Breakdown'),
        model.boundDocId && draftAvailable ? h('button', {
          type: 'button',
          className: 'stet-tp-btn',
          'data-stet-tp-open-draft': model.boundDocId,
          onClick: () => handleOpenDraft(model.boundDocId),
        }, 'Open Draft') : null,
        typeof onOpenFullConsole === 'function' ? h('button', {
          type: 'button',
          className: 'stet-tp-btn',
          'data-stet-tp-open-console': '',
          title: 'Open the full 4-tab Stet Console in the main view',
          onClick: () => onOpenFullConsole(),
        }, 'Full Console ↗') : null,
        h('button', {
          type: 'button',
          className: 'stet-tp-btn',
          'data-stet-tp-refresh': '',
          disabled: loading,
          title: 'Refresh thread subgraph',
          onClick: () => { void loadContext({ activeLens: lens }) },
        }, loading ? '…' : '↻')),

      h('div', { className: 'stet-tp-bar', role: 'toolbar', 'aria-label': 'Subgraph lens' },
        SUBGRAPH_LENSES.map((item) => h('button', {
          key: item.id,
          type: 'button',
          className: 'stet-tp-btn',
          'data-stet-tp-lens': item.id,
          'aria-pressed': lens === item.id ? 'true' : 'false',
          title: item.title,
          onClick: () => setLens(item.id),
        }, item.label)),
        h('span', { className: 'stet-tp-stats', 'data-stet-tp-stats': '' },
          `${model.prompts.length} prompt${model.prompts.length === 1 ? '' : 's'} · ${model.memes.length} #meme${model.memes.length === 1 ? '' : 's'} · ${model.collisions.length} context`)),

      h('div', { className: 'stet-tp-bar', role: 'tablist', 'aria-label': 'Thread breakdown sections' },
        [
          ['overview', 'Subgraph'],
          ['prompts', `Prompts (${model.prompts.length})`],
          ['draft', model.draftSummary ? `Draft (${model.draftSummary.blockCount}b)` : 'Draft'],
          ['context', `Context (${model.collisions.length})`],
        ].map(([id, label]) => h('button', {
          key: id,
          type: 'button',
          role: 'tab',
          'aria-selected': section === id ? 'true' : 'false',
          className: `stet-tp-btn${section === id ? ' stet-tp-btn--active' : ''}`,
          'data-stet-tp-tab': id,
          onClick: () => setSection(id),
        }, label))),

      h('div', { className: 'stet-tp-body' },
        error ? h('div', { className: 'stet-tp-card', role: 'alert' },
          h('span', { className: 'stet-tp-pill stet-tp-pill--contested' }, 'Error'),
          h('div', { className: 'stet-tp-excerpt' }, error)) : null,

        model.isEmpty && !loading ? h('div', { className: 'stet-tp-empty', 'data-stet-tp-empty': '' },
          h('div', null, 'No prompts, bound Draft, or linked #memes recorded for this thread yet.'),
          h('div', { style: { fontSize: '11.5px', opacity: 0.75 } },
            'Send a prompt or open a Draft in this thread to populate its live context subgraph.'),
          typeof onOpenFullConsole === 'function' ? h('button', {
            type: 'button',
            className: 'stet-tp-btn',
            onClick: () => onOpenFullConsole(),
          }, 'Open Full Stet Console ↗') : null) : null,

        // 1. Subgraph Canvas (shown in Overview & Context; compact context anchor)
        !model.isEmpty && (section === 'overview' || section === 'context') ? h('div', { className: 'stet-tp-svgCard' },
          h('svg', {
            className: 'stet-tp-svg',
            viewBox: `0 0 ${layout.width} ${layout.height}`,
            role: 'img',
            'aria-label': 'Thread context subgraph',
            'data-stet-tp-svg': '',
          },
            h('defs', null,
              h('marker', {
                id: 'stet-tp-arrow',
                viewBox: '0 0 8 8',
                refX: '7',
                refY: '4',
                markerWidth: '5',
                markerHeight: '5',
                orient: 'auto-start-reverse',
              }, h('path', { d: 'M 0 1 L 7 4 L 0 7 z', fill: 'rgba(212, 175, 55, 0.7)' }))),
            layout.bands.map((band) => h('text', {
              key: band.key,
              x: 14,
              y: band.y,
              fill: 'rgba(180, 174, 160, 0.55)',
              fontSize: 9.5,
              fontWeight: 600,
              letterSpacing: '0.06em',
            }, band.label)),
            layout.edges.map((edge) => {
              const related = !neighborhood || (neighborhood.has(edge.sourceId) && neighborhood.has(edge.targetId))
              return h('path', {
                key: edge.id,
                d: edge.d,
                fill: 'none',
                stroke: edgeStroke(edge.tone),
                strokeWidth: related ? 1.5 : 0.9,
                strokeDasharray: edge.synthetic ? '3 3' : (edge.tone === 'contested' ? '5 3' : undefined),
                opacity: related ? 0.85 : 0.18,
                markerEnd: 'url(#stet-tp-arrow)',
                'data-stet-tp-edge': edge.id,
              }, h('title', null, `${edge.type}${edge.rationale ? ` — ${edge.rationale}` : ''}`))
            }),
            layout.nodes.map((node) => {
              const vis = nodeVisual(node)
              const isSelected = node.id === activeNodeId
              const inFocus = !neighborhood || neighborhood.has(node.id)
              return h('g', {
                key: node.id,
                transform: `translate(${node.x.toFixed(1)}, ${node.y.toFixed(1)})`,
                style: { cursor: 'pointer', opacity: inFocus ? 1 : 0.3 },
                'data-stet-tp-node': node.id,
                'data-stet-tp-role': node.role,
                onClick: () => setSelectedNodeId(node.id),
                onMouseEnter: () => setHoveredNodeId(node.id),
                onMouseLeave: () => setHoveredNodeId((prev) => (prev === node.id ? null : prev)),
              },
                h('circle', {
                  r: node.r + (isSelected ? 2 : 0),
                  fill: vis.fill,
                  stroke: vis.stroke,
                  strokeWidth: isSelected ? 2.4 : 1.4,
                  strokeDasharray: node.isGhost ? '3 2' : undefined,
                }),
                node.shortTag ? h('text', {
                  textAnchor: 'middle',
                  dy: '0.35em',
                  fill: '#F6F3EC',
                  fontSize: 8.5,
                  fontWeight: 600,
                }, node.shortTag) : null,
                h('text', {
                  textAnchor: 'middle',
                  y: node.r + 12,
                  fill: isSelected ? '#F6F3EC' : 'rgba(216, 212, 202, 0.85)',
                  fontSize: 9.5,
                  fontWeight: isSelected ? 600 : 400,
                }, truncateLabel(node.label, 16)),
                h('title', null, `${vis.label}: ${node.label}`))
            })),
          h('div', { className: 'stet-tp-legend' },
            h('span', null, h('span', { className: 'stet-tp-dot', style: { background: ROLE_PALETTE.prompt.stroke } }), 'Prompt'),
            h('span', null, h('span', { className: 'stet-tp-dot', style: { background: ROLE_PALETTE.draft.stroke } }), 'Draft'),
            h('span', null, h('span', { className: 'stet-tp-dot', style: { background: ROLE_PALETTE.meme.stroke } }), '#meme'),
            h('span', null, h('span', { className: 'stet-tp-dot', style: { background: ROLE_PALETTE.context.stroke } }), 'Context'),
            h('span', null, h('span', { className: 'stet-tp-dot', style: { background: ROLE_PALETTE.contested.stroke } }), 'Contested'))) : null,

        // 2. Selected Node Inspector (Overview)
        !model.isEmpty && section === 'overview' && activeNode ? h('div', {
          className: 'stet-tp-card stet-tp-card--selected',
          'data-stet-tp-inspector': activeNode.id,
        },
          h('div', { className: 'stet-tp-meta' },
            h('span', {
              className: `stet-tp-pill ${
                activeNode.role === 'prompt' ? 'stet-tp-pill--gold'
                  : activeNode.role === 'draft' ? 'stet-tp-pill--emerald'
                    : activeNode.stance === 'contested' ? 'stet-tp-pill--contested'
                      : activeNode.stance === 'superseded' ? 'stet-tp-pill--superseded'
                        : ''
              }`,
            }, activeNode.shortTag || nodeVisual(activeNode).label),
            h('strong', null, renderCjk(React, activeNode.label)),
            activeNode.provenance ? h('span', { className: 'stet-tp-pill' }, activeNode.provenance) : null,
            activeNode.unbacked ? h('span', { className: 'stet-tp-pill stet-tp-pill--contested' }, 'unbacked claim') : null),
          activeNode.fullText ? h('div', { className: 'stet-tp-excerpt' },
            renderCjk(React, activeNode.fullText.length > 360 ? `${activeNode.fullText.slice(0, 359)}\u2026` : activeNode.fullText)) : null,
          activeEdges.length > 0 ? h('div', { className: 'stet-tp-meta' },
            activeEdges.slice(0, 8).map((e) => {
              const otherId = e.sourceId === activeNode.id ? e.targetId : e.sourceId
              const other = model.nodesById.get(otherId)
              const dir = e.sourceId === activeNode.id ? '→' : '←'
              return h('button', {
                key: e.id,
                type: 'button',
                className: 'stet-tp-btn',
                onClick: () => setSelectedNodeId(otherId),
              }, `${dir} ${e.type} ${truncateLabel(other?.label || otherId.slice(0, 8), 16)}`)
            })) : null,
          h('div', { className: 'stet-tp-meta' },
            activeNode.role === 'draft' && draftAvailable ? h('button', {
              type: 'button',
              className: 'stet-tp-btn',
              onClick: () => handleOpenDraft(activeNode.isRootDraft ? activeNode.id : model.boundDocId),
            }, 'Open in Draft') : null,
            h('button', {
              type: 'button',
              className: 'stet-tp-btn',
              'data-stet-tp-expand-1hop': activeNode.id,
              onClick: () => { void inspectNodeOneHop(activeNode.id) },
            }, 'Inspect 1-hop vault arrows')),
          expandedSubgraph && expandedSubgraph.nodeId === activeNode.id ? h('div', {
            className: 'stet-tp-meta',
            'data-stet-tp-1hop-result': activeNode.id,
            style: { fontSize: '11px', opacity: 0.85 },
          }, `1-hop arrows: ${(expandedSubgraph.subgraph?.outgoing?.length || 0)} out · ${(expandedSubgraph.subgraph?.incoming?.length || 0)} in`) : null) : null,

        // 3. Overview quick breakdown: Active #memes + Subconscious Region Signals
        !model.isEmpty && section === 'overview' && model.memes.length > 0 ? h('div', { className: 'stet-tp-card' },
          h('div', { className: 'stet-tp-meta' },
            h('strong', null, 'Active #memes in this thread'),
            h('span', { className: 'stet-tp-pill' }, String(model.memes.length))),
          h('div', { className: 'stet-tp-meta' },
            model.memes.map((m) => h('button', {
              key: m.id,
              type: 'button',
              className: `stet-tp-btn${m.id === activeNodeId ? ' stet-tp-btn--active' : ''}`,
              onClick: () => setSelectedNodeId(m.id),
            }, `${m.isGhost ? '👻 ' : ''}${m.label}`)))) : null,

        !model.isEmpty && section === 'overview' && model.inboxItems.length > 0 ? h('div', { className: 'stet-tp-card' },
          h('div', { className: 'stet-tp-meta' },
            h('span', { className: 'stet-tp-pill stet-tp-pill--gold' }, 'Subconscious'),
            h('strong', null, `${model.inboxItems.length} crawler signal${model.inboxItems.length === 1 ? '' : 's'} in this region`)),
          model.inboxItems.slice(0, 4).map((item, idx) => h('div', {
            key: item.id || idx,
            className: 'stet-tp-excerpt',
            style: { fontSize: '11.5px' },
          }, renderCjk(React, `${item.species ? `[${item.species}] ` : ''}${item.summary || item.content || ''}`)))) : null,

        // 4. Prompts Breakdown Tab
        section === 'prompts' ? (
          model.prompts.length === 0
            ? h('div', { className: 'stet-tp-empty' }, 'No captured prompts for this thread yet.')
            : model.prompts.map((p) => h('div', {
                key: p.id,
                className: `stet-tp-card stet-tp-card--clickable${p.id === activeNodeId ? ' stet-tp-card--selected' : ''}`,
                'data-stet-tp-prompt-card': p.id,
                onClick: () => {
                  setSelectedNodeId(p.id)
                  setSection('overview')
                },
              },
                h('div', { className: 'stet-tp-meta' },
                  h('span', { className: 'stet-tp-pill stet-tp-pill--gold' }, p.shortTag),
                  h('span', { className: 'stet-tp-pill' }, p.provenance),
                  p.memeIds.map((mid) => {
                    const m = model.nodesById.get(mid)
                    return m ? h('span', { key: mid, className: 'stet-tp-pill' }, m.label) : null
                  })),
                h('div', { className: 'stet-tp-excerpt' },
                  renderCjk(React, p.fullText.length > 260 ? `${p.fullText.slice(0, 259)}\u2026` : p.fullText))))
        ) : null,

        // 5. Draft Breakdown Tab
        section === 'draft' ? (
          !model.draftSummary
            ? h('div', { className: 'stet-tp-empty' }, 'No Draft document is bound to this thread yet.')
            : h(React.Fragment, null,
                h('div', { className: 'stet-tp-card', 'data-stet-tp-draft-summary': model.draftSummary.docId },
                  h('div', { className: 'stet-tp-meta' },
                    h('span', { className: 'stet-tp-pill stet-tp-pill--emerald' }, 'Bound Draft'),
                    h('strong', null, renderCjk(React, model.draftSummary.title))),
                  h('div', { className: 'stet-tp-meta' },
                    h('span', { className: 'stet-tp-pill' }, `${model.draftSummary.blockCount} settled block${model.draftSummary.blockCount === 1 ? '' : 's'}`),
                    h('span', { className: 'stet-tp-pill' }, `${model.draftSummary.burstCount} burst${model.draftSummary.burstCount === 1 ? '' : 's'}`),
                    model.draftSummary.ghostMemeCount > 0
                      ? h('span', { className: 'stet-tp-pill stet-tp-pill--contested' }, `${model.draftSummary.ghostMemeCount} ghost cut${model.draftSummary.ghostMemeCount === 1 ? '' : 's'}`)
                      : null,
                    model.draftSummary.dpoCount > 0
                      ? h('span', { className: 'stet-tp-pill' }, `${model.draftSummary.dpoCount} DPO pair${model.draftSummary.dpoCount === 1 ? '' : 's'}`)
                      : null),
                  h('div', { className: 'stet-tp-meta' },
                    draftAvailable ? h('button', {
                      type: 'button',
                      className: 'stet-tp-btn',
                      onClick: () => handleOpenDraft(model.draftSummary.docId),
                    }, 'Open in Draft') : null,
                    model.draftSummary.burstCount > 0 ? h('button', {
                      type: 'button',
                      className: 'stet-tp-btn',
                      'aria-pressed': showBurstMap ? 'true' : 'false',
                      onClick: () => setShowBurstMap((v) => !v),
                    }, showBurstMap ? 'Hide Burst Map' : '◈ Burst Trajectory') : null)),
                showBurstMap ? h(BurstSemanticMap, {
                  callV8,
                  activeDocId: model.draftSummary.docId,
                  compact: true,
                }) : null,
                model.draftSummary.blocks.map((blk, i) => h('div', {
                  key: blk.id,
                  className: 'stet-tp-card stet-tp-card--clickable',
                  onClick: () => {
                    setSelectedNodeId(blk.id)
                    setSection('overview')
                  },
                },
                  h('div', { className: 'stet-tp-meta' },
                    h('span', { className: 'stet-tp-pill stet-tp-pill--emerald' }, `Block ${i + 1}`),
                    h('span', { className: 'stet-tp-pill' }, nodeProvenance(blk))),
                  h('div', { className: 'stet-tp-excerpt' },
                    renderCjk(React, (blk.content || '').slice(0, 220))))))
        ) : null,

        // 6. Context Collisions Tab
        section === 'context' ? (
          model.collisions.length === 0
            ? h('div', { className: 'stet-tp-empty' }, 'No 1–2 hop vault collisions found under this lens.')
            : model.collisions.map((c) => h('div', {
                key: c.id,
                className: `stet-tp-card stet-tp-card--clickable${c.id === activeNodeId ? ' stet-tp-card--selected' : ''}`,
                'data-stet-tp-collision-card': c.id,
                onClick: () => setSelectedNodeId(c.id),
              },
                h('div', { className: 'stet-tp-meta' },
                  h('span', {
                    className: `stet-tp-pill ${
                      c.stance === 'contested' ? 'stet-tp-pill--contested'
                        : c.stance === 'superseded' ? 'stet-tp-pill--superseded'
                          : 'stet-tp-pill--gold'
                    }`,
                  }, c.stance),
                  h('strong', null, renderCjk(React, c.label)),
                  h('span', { className: 'stet-tp-pill' }, c.kind),
                  h('span', { className: 'stet-tp-stats' }, `PPR ${(c.walkScore || 0).toFixed(3)}`)),
                h('div', { className: 'stet-tp-excerpt' },
                  renderCjk(React, c.fullText.length > 240 ? `${c.fullText.slice(0, 239)}\u2026` : c.fullText))))
        ) : null))
  }
}

export function createThreadSidebarSurface(React, { layout = null, sidebarRight = null, fetchImpl, callV8 } = {}) {
  const h = React.createElement
  const SubgraphIcon = createStetSubgraphIcon(React)
  const ThreadBreakdownPanel = createThreadBreakdownPanel(React, {
    fetchImpl,
    callV8,
    onOpenFullConsole: layout && typeof layout.selectPanel === 'function'
      ? () => {
          try { layout.selectPanel('stet') } catch { /* ignore */ }
        }
      : null,
  })

  function ThreadTabBody(props = {}) {
    const { sessionId, useTabInfo } = props
    const info = typeof useTabInfo === 'function' ? useTabInfo() : null
    const tabVisible = info?.tab?.visible !== false
    return h(ThreadBreakdownPanel, {
      sessionId: typeof sessionId === 'string' && sessionId ? sessionId : null,
      tabVisible,
    })
  }

  function ThreadTabTitle() {
    return h('span', { className: 'stet-tp-tabTitleWrap', 'data-stet-thread-tab-title': '' },
      h(SubgraphIcon, { size: 13 }),
      h('span', null, 'Stet'))
  }

  function ThreadHeaderButton({ sessionId } = {}) {
    const sid = typeof sessionId === 'string' && sessionId.trim() ? sessionId.trim() : null
    if (!sid || !sidebarRight) return null

    const openThreadSubgraph = () => {
      const tabs = typeof sidebarRight.tabsIn === 'function' ? (sidebarRight.tabsIn(sid) || []) : []
      const soleGuide = tabs.length === 1 && tabs[0]?.kind === 'guide' ? tabs[0] : null
      const existing = tabs.find((t) => t && t.kind === STET_THREAD_TAB_KIND)
      if (existing) {
        const expanded = typeof sidebarRight.isExpanded === 'function' ? sidebarRight.isExpanded() : true
        if (!expanded) sidebarRight.toggleExpanded?.()
        sidebarRight.focus?.(existing.id)
        return
      }
      if (typeof sidebarRight.openTabIn === 'function') {
        sidebarRight.openTabIn(sid, STET_THREAD_TAB_KIND, soleGuide ? { replaceTab: soleGuide.id } : {})
      } else {
        sidebarRight.openTab?.(STET_THREAD_TAB_KIND, soleGuide ? { replaceTab: soleGuide.id } : {})
      }
    }

    return h(React.Fragment, null,
      h('style', null, THREAD_PANEL_CSS),
      h('button', {
        type: 'button',
        className: 'stet-tp-headerBtn',
        'data-stet-header-subgraph-btn': '',
        title: 'Open this thread\'s Stet prompt/draft breakdown and context subgraph in the right panel',
        onClick: openThreadSubgraph,
      },
      h(SubgraphIcon, { size: 14 }),
      h('span', null, 'Subgraph')))
  }

  return {
    SubgraphIcon,
    ThreadBreakdownPanel,
    ThreadTabBody,
    ThreadTabTitle,
    ThreadHeaderButton,
  }
}
