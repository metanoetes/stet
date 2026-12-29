// Interactive Radial Hasse Memome Visualizer (`src/v8-memome-map.js`).
//
// Renders the vault's living Memome as a concentric **Radial Hasse Astrolabe** in pure SVG:
// - Concentric rings (center → rim) = Hasse entailment depth from foundational axioms (`D0`)
//   outward through derived claims to frontier leaves.
// - Balanced sector placement around 360° with reconvergence diamonds (`◆`) positioned at the
//   circular barycenter of their multiple premises, plus deterministic angular repulsion.
// - Two lenses:
//   1. **Argument Web** (`get_meme_web`): clean `#meme` entailment/premise/objection/supersession
//      DAG filterable by individual essay or whole corpus, with verbatim quotes & chronology shifts.
//   2. **Hasse Strands** (`get_memome_strands`): exact Rust transitive-reduced empirical memosome
//      components (with noisy `#a × #b` pair-motifs hidden by default and toggleable on demand).
// - Graceful fallback to `field_state` when an older host or test mock does not expose the
//   bounded Memome RPCs.
// - Live Epigenetic chromatin flag controls (`promote` / `inhibit` / `insulator` / `clear`) and
//   Subconscious Crawler Inbox triage (`promote` / `acknowledge` / `dismiss`) anchored directly onto the map.
//
// Zero external dependencies and zero DOM measurement during layout so `buildRadialHasseModel`
// and `computeRadialHasseLayout` run identically in browsers, Tauri WebView, Vitest, and JSDOM.

import {
  isBurstSnapshotNode,
  isDshTurnNode,
  nodeTitle,
  parseArrowMeta,
  parseLocalMeta,
  parseNodeMeta,
} from '../../../packages/ui-shared/src/v8-field.js'
import { renderCjk } from '../../../packages/ui-shared/src/cjk-bridge.js'

const D2R = Math.PI / 180
const R2D = 180 / Math.PI

export const MAX_UNREAD_PER_SPECIES = 25
const INBOX_PAGE_SIZE = 12
const INBOX_BATCH_ACK_CAP = 25

const ARGUMENT_EDGE_RELATIONS = new Set([
  'stet:premise_of',
  'stet:entails',
  'stet:evidence_for',
  'stet:objection_to',
  'stet:rebuttal_to',
  'stet:concession_on',
  'stet:falsifier_of',
  'supports',
  'contradicts',
  'synthesizes',
  'abstracts',
  'supersedes',
  'aliases',
  'member_of',
])

const TENSION_RELATIONS = new Set([
  'contradicts',
  'stet:objection_to',
  'stet:rebuttal_to',
  'stet:falsifier_of',
  'stet:concession_on',
])

const EVOLUTION_RELATIONS = new Set(['supersedes'])

const EDGE_STYLE = Object.freeze({
  entails: Object.freeze({ stroke: 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))', width: 1.75, dash: '' }),
  premise: Object.freeze({ stroke: 'rgba(147, 197, 253, 0.72)', width: 1.55, dash: '' }),
  synthesis: Object.freeze({ stroke: 'rgb(52, 211, 153)', width: 1.85, dash: '' }),
  tension: Object.freeze({ stroke: 'rgb(244, 63, 94)', width: 2.0, dash: '5 3' }),
  evolution: Object.freeze({ stroke: 'rgb(192, 132, 252)', width: 1.85, dash: '3 3' }),
  motif: Object.freeze({ stroke: 'rgba(148, 163, 184, 0.34)', width: 1.15, dash: '2 3' }),
})

export function normDeg(deg) {
  return ((deg % 360) + 360) % 360
}

export function shortestDiffDeg(fromDeg, toDeg) {
  let diff = ((toDeg - fromDeg + 540) % 360) - 180
  if (diff <= -180) diff += 360
  return diff
}

function shortLabel(text, max = 26) {
  const clean = String(text ?? '').replace(/^#+/, '').replace(/\s+/g, ' ').trim()
  if (!clean) return 'untitled'
  return clean.length <= max ? clean : `${clean.slice(0, max - 1).trimEnd()}…`
}

function classifyEdgeKind(relation) {
  const r = String(relation || '').toLowerCase()
  if (TENSION_RELATIONS.has(r)) return 'tension'
  if (EVOLUTION_RELATIONS.has(r)) return 'evolution'
  if (r === 'synthesizes' || r === 'abstracts') return 'synthesis'
  if (r === 'member_of') return 'motif'
  if (r === 'stet:entails' || r === 'supports') return 'entails'
  return 'premise'
}

/** Whether a directed edge runs foundation -> derived (source = parent) or derived -> foundation. */
function orientHasseEdge(sourceId, targetId, relation) {
  const r = String(relation || '').toLowerCase()
  // Tension & alias edges are lateral chords; do not force depth hierarchy unless needed.
  if (TENSION_RELATIONS.has(r) || r === 'aliases') {
    return { parentId: null, childId: null, lateral: true }
  }
  // `supersedes`: newer supersedes older -> older is ancestor, newer is outer/later.
  if (r === 'supersedes') {
    return { parentId: targetId, childId: sourceId, lateral: false }
  }
  // `stet:premise_of`, `stet:entails`, `stet:evidence_for`, `supports`, `synthesizes`, `abstracts`, `member_of`:
  // source supports/entails/feeds into target -> source sits closer to the axiomatic core.
  return { parentId: sourceId, childId: targetId, lateral: false }
}

/** Format a relation predicate cleanly for human reading. */
export function humanRelation(relation) {
  const raw = String(relation || 'relates_to').replace(/^stet:/, '')
  return raw.replace(/_/g, ' ')
}

/**
 * Summarize epigenetic flags by target_id so nodes can display chromatin state (`promoted`,
 * `inhibited`, `insulated`, `poised`) without scanning all flags per render.
 */
function indexFlagsByTarget(flags) {
  const map = new Map()
  if (!Array.isArray(flags)) return map
  for (const flag of flags) {
    if (!flag || typeof flag.target_id !== 'string') continue
    const list = map.get(flag.target_id) || []
    list.push(flag)
    map.set(flag.target_id, list)
  }
  return map
}

function summarizeNodeFlag(flagList) {
  if (!Array.isArray(flagList) || flagList.length === 0) return null
  const hasInsulator = flagList.some((f) => f.mark_kind === 'insulator')
  const hasPoised = flagList.some((f) => f.mark_kind === 'poised')
  const hasInhibit = flagList.some((f) => f.polarity === 'inhibit' && f.mark_kind !== 'refractory')
  const hasPromote = flagList.some((f) => f.polarity === 'promote' && f.mark_kind !== 'refractory')
  if (hasInsulator) return 'insulated'
  if (hasInhibit && !hasPromote) return 'inhibited'
  if (hasPoised) return 'poised'
  if (hasPromote) return 'promoted'
  return null
}

function indexInboxByAnchor(inbox) {
  const map = new Map()
  const items = Array.isArray(inbox?.items) ? inbox.items : (Array.isArray(inbox) ? inbox : [])
  for (const item of items) {
    if (!item || typeof item.anchor_id !== 'string') continue
    if (item.inbox_state && item.inbox_state !== 'unread' && item.inbox_state !== 'surfaced') continue
    const list = map.get(item.anchor_id) || []
    list.push(item)
    map.set(item.anchor_id, list)
  }
  return map
}

/**
 * Break any directed cycles deterministically and compute longest-path Hasse depth (`0..N`)
 * plus transitive-reduced parent/child adjacency for Radial Hasse layout.
 */
function computeHasseHierarchy(nodeIds, rawEdges, precomputedDepth = null) {
  const idSet = new Set(nodeIds)
  const rawParents = new Map(nodeIds.map((id) => [id, new Set()]))
  const lateralEdges = []
  const directedEdges = []

  for (const edge of rawEdges) {
    if (!idSet.has(edge.sourceId) || !idSet.has(edge.targetId) || edge.sourceId === edge.targetId) continue
    const oriented = orientHasseEdge(edge.sourceId, edge.targetId, edge.relation)
    if (oriented.lateral) {
      lateralEdges.push(edge)
      continue
    }
    rawParents.get(oriented.childId)?.add(oriented.parentId)
    directedEdges.push({ ...edge, parentId: oriented.parentId, childId: oriented.childId })
  }

  // Deterministic topological-friendly ordering (fewer raw parents first, then id).
  const ordered = [...nodeIds].sort((a, b) => {
    const da = precomputedDepth?.get(a)
    const db = precomputedDepth?.get(b)
    if (da !== undefined && db !== undefined && da !== db) return da - db
    const pa = rawParents.get(a)?.size || 0
    const pb = rawParents.get(b)?.size || 0
    if (pa !== pb) return pa - pb
    return a.localeCompare(b)
  })
  const rank = new Map(ordered.map((id, idx) => [id, idx]))

  const parents = new Map(nodeIds.map((id) => [id, []]))
  const children = new Map(nodeIds.map((id) => [id, []]))

  const canReach = (start, goal) => {
    const stack = [start]
    const seen = new Set()
    while (stack.length > 0) {
      const cur = stack.pop()
      if (cur === goal) return true
      if (seen.has(cur)) continue
      seen.add(cur)
      for (const nxt of children.get(cur) || []) stack.push(nxt)
    }
    return false
  }

  for (const cid of ordered) {
    const candParents = [...(rawParents.get(cid) || [])].sort((a, b) => (rank.get(a) || 0) - (rank.get(b) || 0))
    for (const pid of candParents) {
      if (!canReach(cid, pid)) {
        parents.get(cid).push(pid)
        children.get(pid).push(cid)
      }
    }
  }

  // Compute transitive reduction on accepted acyclic edges so Argument Web is a true Hasse diagram
  // (removing shortcut edge `u -> v` whenever `v` is reachable from `u` via any path of length >= 2).
  const canReachViaOther = (start, goal) => {
    const stack = []
    const seen = new Set()
    for (const mid of children.get(start) || []) {
      if (mid !== goal && !seen.has(mid)) {
        seen.add(mid)
        stack.push(mid)
      }
    }
    while (stack.length > 0) {
      const cur = stack.pop()
      if (cur === goal) return true
      for (const nxt of children.get(cur) || []) {
        if (!seen.has(nxt)) {
          seen.add(nxt)
          stack.push(nxt)
        }
      }
    }
    return false
  }

  const reducedParents = new Map(nodeIds.map((id) => [id, []]))
  const reducedChildren = new Map(nodeIds.map((id) => [id, []]))
  const reducedPairs = new Set()
  let redundantEdgeCount = 0

  for (const cid of ordered) {
    for (const pid of parents.get(cid) || []) {
      if (canReachViaOther(pid, cid)) {
        redundantEdgeCount += 1
      } else {
        reducedParents.get(cid).push(pid)
        reducedChildren.get(pid).push(cid)
        reducedPairs.add(`${pid}->${cid}`)
      }
    }
  }

  // Compute longest-path Hasse depth from axiomatic roots (`reducedParents.length === 0`).
  const depth = new Map()
  const computeDepth = (id, visiting = new Set()) => {
    if (depth.has(id)) return depth.get(id)
    if (visiting.has(id)) return 0
    visiting.add(id)
    const ps = reducedParents.get(id) || []
    const d = ps.length === 0 ? 0 : Math.max(...ps.map((p) => computeDepth(p, visiting))) + 1
    visiting.delete(id)
    depth.set(id, d)
    return d
  }
  for (const id of nodeIds) computeDepth(id)

  // Filter directed edges to transitively-reduced acyclic edges.
  const keptEdges = []
  const seenDirected = new Set()
  for (const e of directedEdges) {
    const pairKey = `${e.parentId}->${e.childId}`
    if (!reducedPairs.has(pairKey)) continue
    const key = `${pairKey}:${e.relation}`
    if (seenDirected.has(key)) continue
    seenDirected.add(key)
    keptEdges.push(e)
  }
  for (const e of lateralEdges) keptEdges.push(e)

  return { parents: reducedParents, children: reducedChildren, depth, edges: keptEdges, redundantEdgeCount }
}

/**
 * Deduplicate essay list returned by `get_meme_web` (by doc_id or normalized title+date).
 */
function normalizeEssays(rawEssays) {
  if (!Array.isArray(rawEssays)) return []
  const byKey = new Map()
  for (const e of rawEssays) {
    if (!e || typeof e.title !== 'string') continue
    const key = `${e.title.trim().toLowerCase()}::${e.date_iso || ''}`
    const existing = byKey.get(key)
    if (!existing || (Number(e.meme_count) || 0) > (Number(existing.meme_count) || 0)) {
      byKey.set(key, {
        docId: e.doc_id || key,
        title: e.title.trim(),
        dateIso: e.date_iso || '',
        memeCount: Number(e.meme_count) || 0,
        thesisMemeIds: Array.isArray(e.thesis_meme_ids) ? e.thesis_meme_ids : [],
        traced: Boolean(e.traced),
      })
    }
  }
  return [...byKey.values()].sort((a, b) => String(b.dateIso).localeCompare(String(a.dateIso)) || a.title.localeCompare(b.title))
}

/**
 * Build a unified, normalized Radial Hasse Memome graph model from:
 * - `memeWeb` (`get_meme_web` RPC),
 * - `strandsReport` (`get_memome_strands` RPC),
 * - optional `fieldState` fallback (when bounded RPCs are unavailable),
 * enriched with `flags` (`list_memome_flags`), `inbox` (`get_subconscious_inbox`),
 * and `chronology` (`get_chronology_findings` or `memeWeb.chronology_findings`).
 */
export function buildRadialHasseModel({
  memeWeb = null,
  strandsReport = null,
  fieldState = null,
  flags = [],
  inbox = null,
  chronology = null,
  lens = 'argument', // 'argument' | 'strands'
  essayFilter = 'all',
  strandId = null,
  includeMotifs = false,
  focusNodeId = null,
  maxNodes = 48,
  searchQuery = '',
} = {}) {
  const flagsByTarget = indexFlagsByTarget(flags)
  const inboxByAnchor = indexInboxByAnchor(inbox)
  const inboxItems = Array.isArray(inbox?.items) ? inbox.items : (Array.isArray(inbox) ? inbox : [])
  const rawChronology = Array.isArray(chronology?.findings)
    ? chronology.findings
    : (Array.isArray(memeWeb?.chronology_findings) ? memeWeb.chronology_findings : [])

  const essays = normalizeEssays(memeWeb?.essays)
  const strands = Array.isArray(strandsReport?.strands) ? strandsReport.strands : []

  // Index meme metadata from `memeWeb` so even Strand mode gets quotes & definitions when available!
  const memeMetaById = new Map()
  for (const m of Array.isArray(memeWeb?.memes) ? memeWeb.memes : []) {
    if (!m || typeof m.id !== 'string') continue
    memeMetaById.set(m.id, m)
  }

  let rawNodes = []
  let rawEdges = []
  let precomputedDepth = null
  let activeStrand = null
  let sourceKind = 'empty'

  const effectiveLens = lens === 'strands' && strands.length > 0 ? 'strands' : 'argument'

  if (effectiveLens === 'strands') {
    sourceKind = 'strands'
    activeStrand = strands.find((s) => s.strand_id === strandId) || strands[0] || null
    if (activeStrand) {
      const sEdges = Array.isArray(activeStrand.hasse_edges) ? activeStrand.hasse_edges : []
      const filteredEdges = includeMotifs
        ? sEdges
        : sEdges.filter((e) => e.relation !== 'member_of')
      const connectedIds = new Set()
      for (const e of filteredEdges) {
        connectedIds.add(e.source_id)
        connectedIds.add(e.target_id)
      }
      precomputedDepth = new Map()
      for (const n of Array.isArray(activeStrand.nodes) ? activeStrand.nodes : []) {
        if (!includeMotifs && n.kind === 'motif') continue
        if (!includeMotifs && filteredEdges.length > 0 && !connectedIds.has(n.id)) continue
        const rich = memeMetaById.get(n.id)
        if (Number.isFinite(Number(n.depth_layer))) precomputedDepth.set(n.id, Number(n.depth_layer))
        rawNodes.push({
          id: n.id,
          kind: n.kind || 'meme',
          label: n.label || rich?.label || n.id.slice(0, 12),
          definition: rich?.definition || '',
          formula: rich?.formula || '',
          grounding: rich?.grounding || '',
          essays: Array.isArray(rich?.essays) ? rich.essays : [],
          thesisOfEssays: Array.isArray(rich?.thesis_of_essays) ? rich.thesis_of_essays : [],
          quotes: Array.isArray(rich?.quotes) ? rich.quotes : [],
          rawInDegree: Number(n.in_degree) || 0,
          rawOutDegree: Number(n.out_degree) || 0,
        })
      }
      const keptSet = new Set(rawNodes.map((n) => n.id))
      rawEdges = filteredEdges
        .filter((e) => keptSet.has(e.source_id) && keptSet.has(e.target_id))
        .map((e, idx) => ({
          id: e.arrow_id || `hasse_${idx}_${e.source_id.slice(0, 8)}_${e.target_id.slice(0, 8)}`,
          sourceId: e.source_id,
          targetId: e.target_id,
          relation: e.relation || 'stet:entails',
          rationale: e.rationale || '',
          essays: [],
        }))
    }
  } else if (memeWeb && Array.isArray(memeWeb.memes) && memeWeb.memes.length > 0) {
    sourceKind = 'meme_web'
    const selectedEssayTitle = essayFilter && essayFilter !== 'all' ? essayFilter : null
    const allMemes = memeWeb.memes.filter((m) => m && typeof m.id === 'string')
    const filteredMemes = selectedEssayTitle
      ? allMemes.filter((m) => Array.isArray(m.essays) && m.essays.includes(selectedEssayTitle))
      : allMemes

    const memeSet = new Set(filteredMemes.map((m) => m.id))
    const allWebEdges = Array.isArray(memeWeb.edges) ? memeWeb.edges : []

    // Also include endpoints of edges belonging to the selected essay if present in `memeMetaById`
    for (const e of allWebEdges) {
      if (selectedEssayTitle && Array.isArray(e.essays) && e.essays.length > 0 && !e.essays.includes(selectedEssayTitle)) {
        continue
      }
      if (!selectedEssayTitle || (memeSet.has(e.source_id) && memeSet.has(e.target_id))) {
        if (memeMetaById.has(e.source_id)) memeSet.add(e.source_id)
        if (memeMetaById.has(e.target_id)) memeSet.add(e.target_id)
      }
    }

    for (const id of memeSet) {
      const m = memeMetaById.get(id)
      if (!m) continue
      rawNodes.push({
        id: m.id,
        kind: 'meme',
        label: m.label || m.id.slice(0, 12),
        definition: m.definition || '',
        formula: m.formula || '',
        grounding: m.grounding || '',
        essays: Array.isArray(m.essays) ? m.essays : [],
        thesisOfEssays: Array.isArray(m.thesis_of_essays) ? m.thesis_of_essays : [],
        quotes: Array.isArray(m.quotes) ? m.quotes : [],
        rawInDegree: 0,
        rawOutDegree: 0,
      })
    }

    for (const e of allWebEdges) {
      if (!memeSet.has(e.source_id) || !memeSet.has(e.target_id)) continue
      rawEdges.push({
        id: e.id || `mw_${e.source_id.slice(0, 8)}_${e.target_id.slice(0, 8)}_${e.relation}`,
        sourceId: e.source_id,
        targetId: e.target_id,
        relation: e.relation || 'stet:entails',
        rationale: e.rationale || '',
        essays: Array.isArray(e.essays) ? e.essays : [],
      })
    }

    // Add chronology shift edges (`contradicts` / `supersedes` / `refinement`) when both memes are in view
    const existingEdgeKeys = new Set(rawEdges.map((e) => `${e.sourceId}:${e.targetId}:${e.relation}`))
    for (const ch of rawChronology) {
      if (!ch || !memeSet.has(ch.newer_meme_id) || !memeSet.has(ch.older_meme_id)) continue
      if (ch.newer_meme_id === ch.older_meme_id) continue
      const rel = ch.relation || (ch.kind === 'contradiction' ? 'contradicts' : 'supersedes')
      const key = `${ch.newer_meme_id}:${ch.older_meme_id}:${rel}`
      if (existingEdgeKeys.has(key)) continue
      existingEdgeKeys.add(key)
      rawEdges.push({
        id: ch.arrow_id || `chron_${ch.newer_meme_id.slice(0, 8)}_${ch.older_meme_id.slice(0, 8)}`,
        sourceId: ch.newer_meme_id,
        targetId: ch.older_meme_id,
        relation: rel,
        rationale: ch.rationale || `${ch.older_essay || ''} → ${ch.newer_essay || ''}`.trim(),
        essays: [ch.older_essay, ch.newer_essay].filter(Boolean),
        isChronology: true,
      })
    }
  } else if (fieldState && Array.isArray(fieldState.nodes) && fieldState.nodes.length > 0) {
    // Graceful fallback when running against a host/mock without `get_meme_web` / `get_memome_strands`
    sourceKind = 'field_fallback'
    const candidateNodes = fieldState.nodes.filter((n) => {
      if (!n || typeof n.id !== 'string') return false
      if (isDshTurnNode(n) || isBurstSnapshotNode(n)) return false
      if (parseLocalMeta(n).ui_state === 'pruned') return false
      return true
    })
    const memeNodes = candidateNodes.filter((n) => n.kind === 'meme' || (includeMotifs && n.kind === 'motif'))
    const chosenNodes = memeNodes.length >= 2 ? memeNodes : candidateNodes.slice(0, 80)
    const keptSet = new Set(chosenNodes.map((n) => n.id))
    rawNodes = chosenNodes.map((n) => {
      const meta = parseNodeMeta(n)
      const local = parseLocalMeta(n)
      return {
        id: n.id,
        kind: n.kind || 'block',
        label: n.kind === 'meme' ? String(n.content || '').trim() : nodeTitle(n, 48),
        definition: typeof meta.definition === 'string' ? meta.definition : '',
        formula: typeof meta.formula === 'string' ? meta.formula : '',
        grounding: meta.trace?.schema === 'stet.trace.v1' ? 'human_traced' : (n.author_sig ? 'human_voiced' : ''),
        essays: local.title ? [local.title] : [],
        thesisOfEssays: [],
        quotes: n.kind !== 'meme' && n.content ? [{ text: n.content.slice(0, 220), essay: local.title || '' }] : [],
        rawInDegree: 0,
        rawOutDegree: 0,
      }
    })
    rawEdges = (Array.isArray(fieldState.arrows) ? fieldState.arrows : [])
      .filter((a) => a && a.status !== 'pruned' && keptSet.has(a.source_id) && keptSet.has(a.target_id))
      .filter((a) => ARGUMENT_EDGE_RELATIONS.has(a.type) || a.role === 'associative' || a.role === 'causal')
      .filter((a) => includeMotifs || a.type !== 'member_of')
      .map((a) => ({
        id: a.id,
        sourceId: a.source_id,
        targetId: a.target_id,
        relation: a.type || 'relates_to',
        rationale: parseArrowMeta(a).rationale || a.rationale || '',
        essays: [],
      }))
  }

  const totalAvailableNodes = rawNodes.length
  const totalAvailableEdges = rawEdges.length

  // Full hierarchy before optional Focus Cone / Density Cap so salience and ancestor/descendant cones are exact
  const fullNodeMap = new Map(rawNodes.map((n) => [n.id, n]))
  const fullHierarchy = computeHasseHierarchy(rawNodes.map((n) => n.id), rawEdges, precomputedDepth)

  const degreeOf = (id) => {
    const p = (fullHierarchy.parents.get(id) || []).length
    const c = (fullHierarchy.children.get(id) || []).length
    let lateral = 0
    for (const e of fullHierarchy.edges) {
      if (e.parentId === undefined && (e.sourceId === id || e.targetId === id)) lateral += 1
    }
    return p + c + lateral
  }

  // Optional Focus Cone: isolate selected node + all ancestors + all descendants + direct lateral tensions
  let activeIds = rawNodes.map((n) => n.id)
  if (focusNodeId && fullNodeMap.has(focusNodeId)) {
    const cone = new Set([focusNodeId])
    const up = [focusNodeId]
    while (up.length > 0) {
      const cur = up.pop()
      for (const p of fullHierarchy.parents.get(cur) || []) {
        if (!cone.has(p)) { cone.add(p); up.push(p) }
      }
    }
    const down = [focusNodeId]
    while (down.length > 0) {
      const cur = down.pop()
      for (const ch of fullHierarchy.children.get(cur) || []) {
        if (!cone.has(ch)) { cone.add(ch); down.push(ch) }
      }
    }
    for (const e of fullHierarchy.edges) {
      if (e.sourceId === focusNodeId) cone.add(e.targetId)
      if (e.targetId === focusNodeId) cone.add(e.sourceId)
    }
    activeIds = activeIds.filter((id) => cone.has(id))
  }

  // Optional Search narrowing boost (keeps matches + 1-hop neighbors above density cutoff)
  const needle = String(searchQuery || '').trim().toLowerCase()
  const searchMatches = new Set()
  if (needle) {
    for (const id of activeIds) {
      const n = fullNodeMap.get(id)
      const hay = `${n?.label || ''} ${n?.definition || ''} ${n?.formula || ''} ${(n?.essays || []).join(' ')}`.toLowerCase()
      if (hay.includes(needle)) searchMatches.add(id)
    }
  }

  // Density cap so large vaults render as an airy, legible Radial Hasse Astrolabe instead of a hairball.
  // Greedily pull in direct Hasse parents of chosen nodes while budget remains so chains stay intact
  // instead of turning derived claims into fake D0 orphans.
  const cap = Number.isFinite(Number(maxNodes)) && Number(maxNodes) > 0 ? Number(maxNodes) : activeIds.length
  const activeIdSetBeforeCap = new Set(activeIds)
  const wasDensityCapped = activeIds.length > cap
  if (wasDensityCapped) {
    const scoreNode = (id) => {
      const n = fullNodeMap.get(id)
      let s = degreeOf(id) * 4
      if (n?.thesisOfEssays?.length > 0) s += 14
      if (flagsByTarget.has(id)) s += 10
      if (inboxByAnchor.has(id)) s += 12
      if (searchMatches.has(id)) s += 50
      if (id === focusNodeId) s += 100
      // Prefer nodes participating in directed entailment over isolated singletons when capping
      const dirDeg = (fullHierarchy.parents.get(id) || []).length + (fullHierarchy.children.get(id) || []).length
      if (dirDeg === 0) s -= 12
      if (degreeOf(id) === 0) s -= 6
      return s
    }
    const ranked = [...activeIds].sort((a, b) => scoreNode(b) - scoreNode(a) || a.localeCompare(b))
    const chosen = new Set()
    for (const id of ranked) {
      if (chosen.size >= cap) break
      chosen.add(id)
      // Preserve immediate Hasse ancestors while budget allows
      for (const pid of fullHierarchy.parents.get(id) || []) {
        if (chosen.size >= cap) break
        if (activeIdSetBeforeCap.has(pid)) chosen.add(pid)
      }
    }
    activeIds = activeIds.filter((id) => chosen.has(id))
  }

  const activeSet = new Set(activeIds)
  const scopedEdges = rawEdges.filter((e) => activeSet.has(e.sourceId) && activeSet.has(e.targetId))
  const scopedHierarchy = computeHasseHierarchy(activeIds, scopedEdges, fullHierarchy.depth)

  // Map chronology findings touching each node
  const chronologyByNode = new Map()
  for (const ch of rawChronology) {
    if (!ch) continue
    for (const nid of [ch.older_meme_id, ch.newer_meme_id]) {
      if (!nid) continue
      const list = chronologyByNode.get(nid) || []
      list.push(ch)
      chronologyByNode.set(nid, list)
    }
  }

  const lateralNeighborIds = new Map()
  for (const e of scopedHierarchy.edges) {
    if (e.parentId === undefined) {
      const l1 = lateralNeighborIds.get(e.sourceId) || []
      l1.push(e.targetId)
      lateralNeighborIds.set(e.sourceId, l1)
      const l2 = lateralNeighborIds.get(e.targetId) || []
      l2.push(e.sourceId)
      lateralNeighborIds.set(e.targetId, l2)
    }
  }
  const hasAnyDirectedEdges = scopedHierarchy.edges.some((e) => e.parentId !== undefined)

  const nodes = activeIds.map((id) => {
    const base = fullNodeMap.get(id)
    const ps = scopedHierarchy.parents.get(id) || []
    const chs = scopedHierarchy.children.get(id) || []
    const fullPs = fullHierarchy.parents.get(id) || []
    const truncatedParentCount = fullPs.filter((pid) => !activeSet.has(pid)).length
    // Preserve full-graph Hasse depth whenever density capping trimmed upstream ancestors so
    // derived claims keep their true ring depth instead of collapsing toward D0 Axioms.
    const scopedD = scopedHierarchy.depth.get(id) || 0
    const fullD = fullHierarchy.depth.get(id) || 0
    const d = (wasDensityCapped || truncatedParentCount > 0) ? Math.max(scopedD, fullD) : scopedD
    const hasLateral = (lateralNeighborIds.get(id) || []).length > 0
    const isUnlinked = hasAnyDirectedEdges && ps.length === 0 && chs.length === 0 && truncatedParentCount === 0
    const isAxiom = !isUnlinked && ps.length === 0 && truncatedParentCount === 0 && d === 0
    const nodeFlags = flagsByTarget.get(id) || []
    const nodeInbox = inboxByAnchor.get(id) || []
    return {
      ...base,
      depth: d,
      parents: ps,
      children: chs,
      truncatedParentCount,
      lateralNeighbors: lateralNeighborIds.get(id) || [],
      isUnlinked,
      isLateralOnly: isUnlinked && hasLateral,
      isAxiom,
      isDiamond: ps.length >= 2,
      isFrontier: chs.length === 0 && (ps.length > 0 || truncatedParentCount > 0),
      isThesis: (base.thesisOfEssays?.length || 0) > 0,
      flags: nodeFlags,
      flagState: summarizeNodeFlag(nodeFlags),
      inboxItems: nodeInbox,
      chronology: chronologyByNode.get(id) || [],
      searchMatch: needle ? searchMatches.has(id) : false,
    }
  })

  const edges = scopedHierarchy.edges.map((e) => ({
    ...e,
    kind: classifyEdgeKind(e.relation),
  }))

  const maxDepth = nodes.reduce((acc, n) => (n.isUnlinked ? acc : Math.max(acc, n.depth)), 0)
  const unlinkedCount = nodes.filter((n) => n.isUnlinked).length
  const totalRedundantEdges = Math.max(
    Number(activeStrand?.redundant_edge_count) || 0,
    scopedHierarchy.redundantEdgeCount || 0,
  )

  return {
    lens: effectiveLens,
    sourceKind,
    essays,
    strands,
    activeStrand,
    nodes,
    edges,
    maxDepth,
    unlinkedCount,
    totalAvailableNodes,
    totalAvailableEdges,
    redundantEdgeCount: totalRedundantEdges,
    inboxItems,
    chronologyFindings: rawChronology,
    searchActive: Boolean(needle),
    searchMatchCount: searchMatches.size,
  }
}

/**
 * Select a sparse structural backbone of pre-fixed anchor nodes (never the whole graph!):
 * prioritizes top foundational `D0` axioms (up to 4) plus epigenetically `promoted` nodes,
 * strictly capped at `min(6, max(1, floor(nodes.length * 0.25)))` and always `< nodes.length`
 * when there are 2+ nodes so the majority of the graph floats freely under force physics.
 */
export function choosePrefixedAnchors(nodes, subtreeSizeFn = null) {
  const list = Array.isArray(nodes) ? nodes : []
  if (list.length === 0) return new Set()
  if (list.length === 1) return new Set([list[0].id])

  const cap = Math.min(6, Math.max(1, Math.floor(list.length * 0.25)))
  const anchors = new Set()
  const byId = new Map(list.map((n) => [n.id, n]))
  const localSubtreeSize = (id, seen = new Set()) => {
    if (seen.has(id)) return 0
    seen.add(id)
    const node = byId.get(id)
    let total = 1
    for (const cid of node?.children || []) {
      if (byId.has(cid)) total += localSubtreeSize(cid, seen)
    }
    return total
  }
  const weightOf = (n) => {
    const sub = typeof subtreeSizeFn === 'function' ? subtreeSizeFn(n.id) : localSubtreeSize(n.id)
    const deg = (n.parents?.length || 0) + (n.children?.length || 0) + (n.lateralNeighbors?.length || 0)
    return sub * 3 + deg * 2 + (n.flagState === 'promoted' ? 8 : 0) + (n.isThesis ? 5 : 0)
  }

  // 1. Primary foundational D0 axioms with outgoing entailments (up to 4)
  const axiomCap = Math.min(4, cap)
  const axioms = list
    .filter((n) => n.isAxiom && (n.children?.length || 0) > 0)
    .sort((a, b) => weightOf(b) - weightOf(a) || a.label.localeCompare(b.label))
  for (const a of axioms.slice(0, axiomCap)) {
    anchors.add(a.id)
  }

  // 2. Epigenetically promoted chromatin anchors (up to remaining cap)
  if (anchors.size < cap) {
    const promoted = list
      .filter((n) => !anchors.has(n.id) && n.flagState === 'promoted')
      .sort((a, b) => weightOf(b) - weightOf(a) || a.label.localeCompare(b.label))
    for (const p of promoted) {
      if (anchors.size >= cap) break
      anchors.add(p.id)
    }
  }

  // 3. Fallback single hub anchor when graph has no directed D0 axioms yet
  if (anchors.size === 0) {
    const top = list.slice().sort((a, b) => weightOf(b) - weightOf(a) || a.label.localeCompare(b.label))[0]
    if (top) anchors.add(top.id)
  }

  return anchors
}

/**
 * Route curved SVG Bezier paths between live node coordinates, trimmed strictly to source and
 * destination node boundaries so arrowheads always sit visibly outside the target node rim.
 */
export function buildLayoutEdges(nodesById, rawEdges, { cx = 460, cy = 390, minDim = 780 } = {}) {
  const layoutEdges = []
  const pairCounts = new Map()
  for (const e of rawEdges) {
    const fromId = e.parentId || e.sourceId
    const toId = e.childId || e.targetId
    const key = fromId < toId ? `${fromId}::${toId}` : `${toId}::${fromId}`
    pairCounts.set(key, (pairCounts.get(key) || 0) + 1)
  }
  const pairSeen = new Map()

  for (const e of rawEdges) {
    const fromId = e.parentId || e.sourceId
    const toId = e.childId || e.targetId
    const src = nodesById.get(fromId)
    const dst = nodesById.get(toId)
    if (!src || !dst) continue

    const dxAll = dst.x - src.x
    const dyAll = dst.y - src.y
    const dist = Math.hypot(dxAll, dyAll)
    if (dist < 1) continue

    const mx = (src.x + dst.x) / 2
    const my = (src.y + dst.y) / 2
    const pairKey = fromId < toId ? `${fromId}::${toId}` : `${toId}::${fromId}`
    const multiCount = pairCounts.get(pairKey) || 1
    const seenIdx = pairSeen.get(pairKey) || 0
    pairSeen.set(pairKey, seenIdx + 1)

    let ctrlX
    let ctrlY
    if (e.kind === 'tension') {
      // Gentle inward/perpendicular arc so contradiction chords read distinctly from entailments
      const pull = dist > minDim * 0.28 ? 0.18 : 0.08
      const nx = -dyAll / dist
      const ny = dxAll / dist
      const bow = Math.min(22, dist * 0.12) * (seenIdx % 2 === 0 ? 1 : -1)
      ctrlX = mx * (1 - pull) + cx * pull + nx * bow
      ctrlY = my * (1 - pull) + cy * pull + ny * bow
    } else {
      const nx = -dyAll / dist
      const ny = dxAll / dist
      const baseBow = multiCount > 1
        ? (seenIdx - (multiCount - 1) / 2) * 20
        : Math.min(12, dist * 0.06) * (fromId < toId ? 1 : -1)
      ctrlX = mx + nx * baseBow
      ctrlY = my + ny * baseBow
    }

    const srcHitR = (src.data.isDiamond ? src.r * 1.15 : src.r) + 2
    const dstHitR = (dst.data.isDiamond ? dst.r * 1.15 : dst.r) + 4.5
    const startPad = Math.min(dist * 0.35, srcHitR)
    const endPad = Math.min(dist * 0.45, dstHitR)

    let tsX = ctrlX - src.x
    let tsY = ctrlY - src.y
    let tsLen = Math.hypot(tsX, tsY)
    if (tsLen < 1e-3) { tsX = dxAll; tsY = dyAll; tsLen = dist }

    let teX = dst.x - ctrlX
    let teY = dst.y - ctrlY
    let teLen = Math.hypot(teX, teY)
    if (teLen < 1e-3) { teX = dxAll; teY = dyAll; teLen = dist }

    const sx = Math.round((src.x + (tsX / tsLen) * startPad) * 10) / 10
    const sy = Math.round((src.y + (tsY / tsLen) * startPad) * 10) / 10
    const ex = Math.round((dst.x - (teX / teLen) * endPad) * 10) / 10
    const ey = Math.round((dst.y - (teY / teLen) * endPad) * 10) / 10
    const qx = Math.round(ctrlX * 10) / 10
    const qy = Math.round(ctrlY * 10) / 10

    const pathD = `M ${sx} ${sy} Q ${qx} ${qy}, ${ex} ${ey}`
    layoutEdges.push({
      ...e,
      fromId,
      toId,
      startX: sx,
      startY: sy,
      endX: ex,
      endY: ey,
      pathD,
      style: EDGE_STYLE[e.kind] || EDGE_STYLE.premise,
    })
  }
  return layoutEdges
}

/**
 * Advance one damped Velocity-Verlet tick of the Radial-Guided Force Simulation in place:
 * - Many-body Coulomb repulsion keeps nodes airy and prevents clustering collapse.
 * - Pairwise collision separation keeps node discs + arrowheads clear of each other.
 * - Link springs pull connected premises/claims & tension pairs into natural local neighborhoods.
 * - Optional soft radial depth gravity (`radialGravity`) gently preserves Hasse `D0 → D_max` order
 *   without locking free nodes onto rigid circles.
 * - Fixed nodes (`node.fixed === true`) remain locked at `(x, y)` while still exerting forces on
 *   connected free neighbors (so dragging a node physically pulls its cluster along).
 */
export function stepRadialForceLayout(simNodes, rawEdges, {
  width = 920,
  height = 780,
  cx = width / 2,
  cy = height / 2,
  alpha = 0.5,
  radialGravity = true,
  damping = 0.78,
} = {}) {
  const count = simNodes.length
  if (count === 0) return { alpha: 0, maxMove: 0 }

  const byId = new Map(simNodes.map((n) => [n.id, n]))
  const fx = new Float64Array(count)
  const fy = new Float64Array(count)
  const idxById = new Map(simNodes.map((n, i) => [n.id, i]))

  const charge = Math.min(2600, 950 + count * 42)
  const radialK = radialGravity ? 0.095 : 0.0
  const marginX = Math.min(84, width * 0.11)
  const marginY = Math.min(46, height * 0.075)

  // 1. Pairwise Coulomb repulsion + collision separation
  for (let i = 0; i < count; i += 1) {
    const a = simNodes[i]
    for (let j = i + 1; j < count; j += 1) {
      const b = simNodes[j]
      let dx = b.x - a.x
      let dy = b.y - a.y
      let distSq = dx * dx + dy * dy
      if (distSq < 1) {
        // Deterministic micro-jitter when two nodes coincide
        const angle = ((i * 37 + j * 17) % 360) * D2R
        dx = Math.cos(angle)
        dy = Math.sin(angle)
        distSq = 1
      }
      const dist = Math.sqrt(distSq)
      const ux = dx / dist
      const uy = dy / dist

      // Softened inverse-square repulsion
      const rep = Math.min(18, (charge / Math.max(distSq, 625)) * alpha)
      fx[i] -= ux * rep
      fy[i] -= uy * rep
      fx[j] += ux * rep
      fy[j] += uy * rep

      // Minimum spacing collision push (keeps nodes & labels legible)
      const minSep = a.r + b.r + 28
      if (dist < minSep) {
        const push = (minSep - dist) * 0.22
        fx[i] -= ux * push
        fy[i] -= uy * push
        fx[j] += ux * push
        fy[j] += uy * push
      }
    }
  }

  // 2. Link springs (directed Hasse edges + gentler lateral tension edges)
  for (const e of rawEdges) {
    const fromId = e.parentId || e.sourceId
    const toId = e.childId || e.targetId
    const i = idxById.get(fromId)
    const j = idxById.get(toId)
    if (i === undefined || j === undefined || i === j) continue
    const a = simNodes[i]
    const b = simNodes[j]
    const dx = b.x - a.x
    const dy = b.y - a.y
    const dist = Math.hypot(dx, dy) || 1
    const ux = dx / dist
    const uy = dy / dist

    const isTension = e.kind === 'tension'
    const radialGap = Math.abs((b.targetRadius || 0) - (a.targetRadius || 0))
    const idealLen = isTension
      ? 86
      : (radialGravity ? Math.max(68, radialGap * 1.05) : 96)
    const stiffness = (isTension ? 0.036 : 0.058) * Math.max(0.25, alpha)
    const pull = (dist - idealLen) * stiffness

    fx[i] += ux * pull
    fy[i] += uy * pull
    fx[j] -= ux * pull
    fy[j] -= uy * pull
  }

  // 3. Soft radial Hasse depth gravity + free-graph centering drift
  let fixedCount = 0
  let sumX = 0
  let sumY = 0
  for (let i = 0; i < count; i += 1) {
    const n = simNodes[i]
    if (n.fixed) fixedCount += 1
    sumX += n.x
    sumY += n.y
  }
  const avgX = sumX / count
  const avgY = sumY / count
  const centerDriftK = fixedCount === 0 ? 0.025 * Math.max(0.2, alpha) : 0

  let maxMove = 0
  for (let i = 0; i < count; i += 1) {
    const n = simNodes[i]
    if (n.fixed) {
      n.vx = 0
      n.vy = 0
      continue
    }

    if (radialK > 0 && Number.isFinite(n.targetRadius)) {
      const rx = n.x - cx
      const ry = n.y - cy
      const curR = Math.hypot(rx, ry)
      if (curR > 1) {
        const dr = (n.targetRadius - curR) * radialK * Math.max(0.3, alpha)
        fx[i] += (rx / curR) * dr
        fy[i] += (ry / curR) * dr
      } else {
        const ang = (n.theta || 0) * D2R
        fx[i] += Math.cos(ang) * n.targetRadius * radialK * 0.25
        fy[i] += Math.sin(ang) * n.targetRadius * radialK * 0.25
      }
    }

    if (centerDriftK > 0) {
      fx[i] += (cx - avgX) * centerDriftK
      fy[i] += (cy - avgY) * centerDriftK
    }

    n.vx = (n.vx + fx[i]) * damping
    n.vy = (n.vy + fy[i]) * damping

    // Clamp max displacement per tick for numerical stability
    const speed = Math.hypot(n.vx, n.vy)
    const maxStep = 18
    if (speed > maxStep) {
      n.vx = (n.vx / speed) * maxStep
      n.vy = (n.vy / speed) * maxStep
    }

    const prevX = n.x
    const prevY = n.y
    n.x = Math.round(Math.min(width - marginX, Math.max(marginX, n.x + n.vx)) * 10) / 10
    n.y = Math.round(Math.min(height - marginY, Math.max(marginY, n.y + n.vy)) * 10) / 10
    n.radius = Math.round(Math.hypot(n.x - cx, n.y - cy) * 10) / 10
    n.theta = normDeg(Math.atan2(n.y - cy, n.x - cx) * R2D)
    maxMove = Math.max(maxMove, Math.hypot(n.x - prevX, n.y - prevY))
  }

  void byId
  return { alpha: alpha * 0.96, maxMove }
}

/**
 * Deterministic 2D Radial-Guided Force Hasse layout:
 * - Seeds positions cleanly from Hasse depth rings (`D0..D5+`) and root sectors so initial
 *   topological crossings are minimal and deterministic.
 * - Pre-fixes only a sparse structural backbone of core anchors (`choosePrefixedAnchors`),
 *   leaving the rest of the graph free to relax organically under repulsion, link springs,
 *   collision avoidance, and soft radial Hasse depth gravity (`stepRadialForceLayout`).
 * - Supports optional `userPins` (`Map<id, { x, y }>`) and `releasedAutoPins` (`Set<id>`) so
 *   interactive dragging/clicking preserves pinned locations across view updates.
 */
export function computeRadialHasseLayout(model, options = {}) {
  const width = Number(options.width) || Number(options.size) || 920
  const height = Number(options.height) || Number(options.size) || 780
  const minDim = Math.min(width, height)
  const cx = width / 2
  const cy = height / 2
  const radialGravity = options.radialGravity !== false
  const warmupTicks = Number.isFinite(Number(options.warmupTicks)) ? Math.max(0, Number(options.warmupTicks)) : 95
  const userPins = options.userPins instanceof Map ? options.userPins : null
  const releasedAutoPins = options.releasedAutoPins instanceof Set ? options.releasedAutoPins : null
  const preFixAnchors = options.preFixAnchors !== false

  const nodes = Array.isArray(model?.nodes) ? model.nodes : []
  const edges = Array.isArray(model?.edges) ? model.edges : []
  const nodesById = new Map(nodes.map((n) => [n.id, n]))

  if (nodes.length === 0) {
    return {
      width,
      height,
      cx,
      cy,
      rings: [],
      haloRadius: null,
      nodes: [],
      nodesById: new Map(),
      edges: [],
      prefixedIds: new Set(),
    }
  }

  const hasHaloNodes = nodes.some((n) => n.isUnlinked)
  const hasseNodes = nodes.filter((n) => !n.isUnlinked)
  const haloNodes = nodes.filter((n) => n.isUnlinked)
  const axiomCount = hasseNodes.filter((n) => n.depth === 0).length

  // Leave generous left/right horizontal label margins while reserving outer orbit if halo exists
  const outerBound = minDim * (hasHaloNodes ? 0.355 : 0.39)
  const maxR = Math.round(outerBound)
  const minR = Math.round(Math.min(maxR * 0.44, Math.max(minDim * 0.125, 64 + axiomCount * 3.5)))
  const haloRadius = hasHaloNodes ? Math.round(maxR + Math.min(44, minDim * 0.056)) : null

  // Group deep graphs into at most 6 concentric visual rings (0, 1, 2, 3, 4, 5+)
  const rawMaxDepth = Math.max(0, Number(model.maxDepth) || 0)
  const ringCount = Math.min(6, Math.max(2, rawMaxDepth + 1))
  const depthToRing = (d) => {
    if (rawMaxDepth <= 5) return Math.min(ringCount - 1, d)
    if (d === 0) return 0
    return Math.min(ringCount - 1, 1 + Math.round(((d - 1) / Math.max(1, rawMaxDepth - 1)) * (ringCount - 2)))
  }

  const ringRadii = []
  for (let rIdx = 0; rIdx < ringCount; rIdx += 1) {
    const t = ringCount === 1 ? 0.5 : rIdx / (ringCount - 1)
    const radius = Math.round(minR + t * (maxR - minR))
    const label = rIdx === 0
      ? 'D0 · AXIOMS'
      : (rIdx === ringCount - 1 && rawMaxDepth > ringCount - 1
        ? `D${rIdx}+ · FRONTIER`
        : `D${rIdx}`)
    ringRadii.push({ ring: rIdx, radius, label })
  }

  // 1. Subtree weight for sector allocation among Hasse roots (`parents.length === 0`, non-unlinked)
  const subtreeSize = (id, seen = new Set()) => {
    if (seen.has(id)) return 0
    seen.add(id)
    const n = nodesById.get(id)
    let total = 1
    for (const cid of n?.children || []) {
      if (nodesById.has(cid)) total += subtreeSize(cid, seen)
    }
    return total
  }

  const roots = hasseNodes
    .filter((n) => n.parents.length === 0)
    .sort((a, b) => subtreeSize(b.id) - subtreeSize(a.id) || a.label.localeCompare(b.label))

  const thetaMap = new Map()
  const rootWeights = roots.map((r) => Math.max(1, Math.sqrt(subtreeSize(r.id))))
  const totalWeight = rootWeights.reduce((a, b) => a + b, 0) || 1
  let cursor = -90 // Start at 12 o'clock

  roots.forEach((root, idx) => {
    const slice = (rootWeights[idx] / totalWeight) * 360
    const rootTheta = normDeg(cursor + slice * 0.5)
    thetaMap.set(root.id, rootTheta)

    // BFS fan-out of single-parent descendants inside the root's angular sector
    const queue = [{ id: root.id, span: Math.min(100, slice * 0.85) }]
    while (queue.length > 0) {
      const { id: pid, span } = queue.shift()
      const pTheta = thetaMap.get(pid)
      const pNode = nodesById.get(pid)
      const kids = (pNode?.children || [])
        .map((cid) => nodesById.get(cid))
        .filter((k) => k && !k.isUnlinked && !thetaMap.has(k.id) && k.parents.length === 1)
      kids.forEach((kid, kIdx) => {
        const offset = kids.length === 1
          ? 0
          : ((kIdx / (kids.length - 1)) - 0.5) * span
        thetaMap.set(kid.id, normDeg(pTheta + offset))
        queue.push({ id: kid.id, span: Math.max(22, span * 0.62) })
      })
    }
    cursor += slice
  })

  // 2. Seed reconvergence diamonds (and any unplaced Hasse nodes) at circular barycenter of parents
  const remainingHasse = hasseNodes
    .filter((n) => !thetaMap.has(n.id))
    .sort((a, b) => a.depth - b.depth || a.id.localeCompare(b.id))

  remainingHasse.forEach((n, idx) => {
    const parentThetas = n.parents
      .map((pid) => thetaMap.get(pid))
      .filter((t) => typeof t === 'number')
    if (parentThetas.length > 0) {
      let sx = 0
      let sy = 0
      for (const pt of parentThetas) {
        sx += Math.cos(pt * D2R)
        sy += Math.sin(pt * D2R)
      }
      if (Math.hypot(sx, sy) < 0.08 && parentThetas.length >= 2) {
        thetaMap.set(n.id, normDeg(parentThetas[0] + shortestDiffDeg(parentThetas[0], parentThetas[1]) * 0.5))
      } else {
        thetaMap.set(n.id, normDeg(Math.atan2(sy, sx) * R2D))
      }
    } else {
      thetaMap.set(n.id, normDeg(-90 + (idx / Math.max(1, remainingHasse.length)) * 360))
    }
  })

  // 2b. Seed lateral-only / unlinked halo nodes near their tension partner's angle (or evenly)
  haloNodes
    .slice()
    .sort((a, b) => Number(b.isLateralOnly) - Number(a.isLateralOnly) || a.label.localeCompare(b.label))
    .forEach((n, idx) => {
      const partnerThetas = (n.lateralNeighbors || [])
        .map((pid) => thetaMap.get(pid))
        .filter((t) => typeof t === 'number')
      if (partnerThetas.length > 0) {
        let sx = 0
        let sy = 0
        for (const pt of partnerThetas) {
          sx += Math.cos(pt * D2R)
          sy += Math.sin(pt * D2R)
        }
        const base = Math.hypot(sx, sy) < 0.08 ? partnerThetas[0] : normDeg(Math.atan2(sy, sx) * R2D)
        thetaMap.set(n.id, normDeg(base + (idx % 2 === 0 ? 12 : -12)))
      } else {
        thetaMap.set(n.id, normDeg(-90 + ((idx + 0.5) / Math.max(1, haloNodes.length)) * 360))
      }
    })

  // 3. Initial angular spread so the force simulation starts from a low-crossing seed
  const relaxBucket = (bucket) => {
    if (bucket.length <= 1) return
    const minSep = Math.min(28, 332 / bucket.length)
    for (let iter = 0; iter < 6; iter += 1) {
      bucket.sort((a, b) => (thetaMap.get(a.id) || 0) - (thetaMap.get(b.id) || 0) || a.id.localeCompare(b.id))
      const deltas = new Array(bucket.length).fill(0)
      for (let i = 0; i < bucket.length; i += 1) {
        const cur = bucket[i]
        const nxt = bucket[(i + 1) % bucket.length]
        const t1 = thetaMap.get(cur.id)
        const t2 = thetaMap.get(nxt.id)
        let gap = normDeg(t2 - t1)
        if (gap === 0) gap = 0.01
        if (gap < minSep) {
          const push = Math.min((minSep - gap) * 0.42, minSep * 0.45)
          deltas[i] -= push
          deltas[(i + 1) % bucket.length] += push
        }
      }
      for (let i = 0; i < bucket.length; i += 1) {
        if (deltas[i] !== 0) {
          thetaMap.set(bucket[i].id, normDeg((thetaMap.get(bucket[i].id) || 0) + deltas[i]))
        }
      }
    }
  }

  const byRing = new Map()
  for (const n of hasseNodes) {
    const ring = depthToRing(n.depth)
    const bucket = byRing.get(ring) || []
    bucket.push(n)
    byRing.set(ring, bucket)
  }
  for (const bucket of byRing.values()) relaxBucket(bucket)
  if (haloNodes.length > 1) relaxBucket(haloNodes)

  // 4. Select sparse pre-fixed anchors and create initial simulation nodes
  const prefixedIds = preFixAnchors ? choosePrefixedAnchors(nodes, subtreeSize) : new Set()
  const simNodes = []
  const positioned = new Map()
  for (const n of nodes) {
    const ring = n.isUnlinked ? -1 : depthToRing(n.depth)
    const targetRadius = Math.max(24, n.isUnlinked ? haloRadius : (ringRadii[ring]?.radius ?? minR))
    const theta = thetaMap.get(n.id) ?? 0
    const rad = theta * D2R
    const userPin = userPins?.get(n.id) || null
    const isAutoFixed = !userPin && prefixedIds.has(n.id) && !(releasedAutoPins && releasedAutoPins.has(n.id))
    const fixed = Boolean(userPin || isAutoFixed)
    const pinOrigin = userPin ? 'user' : (isAutoFixed ? 'auto' : null)
    const x = userPin ? userPin.x : Math.round((cx + Math.cos(rad) * targetRadius) * 10) / 10
    const y = userPin ? userPin.y : Math.round((cy + Math.sin(rad) * targetRadius) * 10) / 10
    const deg = n.parents.length + n.children.length + (n.lateralNeighbors?.length || 0)
    const r = Math.min(13.5, Math.max(6.5, 6.5 + Math.log2(deg + 1) * 2.0 + (n.isThesis ? 2.0 : 0)))
    const entry = {
      id: n.id,
      x,
      y,
      vx: 0,
      vy: 0,
      r: Math.round(r * 10) / 10,
      ring,
      targetRadius,
      radius: Math.round(Math.hypot(x - cx, y - cy) * 10) / 10,
      theta: normDeg(Math.atan2(y - cy, x - cx) * R2D),
      fixed,
      pinOrigin,
      shortTitle: shortLabel(n.label, nodes.length > 36 ? 19 : 24),
      data: n,
    }
    simNodes.push(entry)
    positioned.set(n.id, entry)
  }

  // 5. Synchronous warm-up force relaxation so the graph opens settled & deterministic
  let alpha = 1.0
  for (let tick = 0; tick < warmupTicks; tick += 1) {
    const res = stepRadialForceLayout(simNodes, edges, {
      width,
      height,
      cx,
      cy,
      alpha,
      radialGravity,
    })
    alpha = res.alpha
    if (tick > 20 && res.maxMove < 0.08) break
  }

  // 6. Route rim-trimmed edges using settled coordinates
  const layoutEdges = buildLayoutEdges(positioned, edges, { cx, cy, minDim })

  return {
    width,
    height,
    cx,
    cy,
    rings: ringRadii,
    haloRadius,
    nodes: simNodes,
    nodesById: positioned,
    edges: layoutEdges,
    prefixedIds,
  }
}

/**
 * Greedy 2D bounding-box label placement for Radial Hasse nodes:
 * prioritizes pinned/hovered/search-matching/thesis/high-degree nodes, nudges vertically if needed,
 * clamps inside the SVG viewBox so text never clips off edges, and hides colliding lower-priority
 * labels until hovered or selected.
 */
export function placeRadialLabels(layoutNodes, {
  width = 920,
  height = 780,
  pinnedId = null,
  hoveredId = null,
  coneIds = null,
  searchActive = false,
} = {}) {
  const placed = []
  const result = new Map()
  const padX = 8
  const padY = 12

  const priorityOf = (n) => {
    const d = n.data
    let p = (d.parents.length + d.children.length) * 3
    if (n.id === hoveredId) p += 1000
    if (n.id === pinnedId) p += 900
    if (searchActive && d.searchMatch) p += 400
    if (coneIds && coneIds.has(n.id)) p += 200
    if (d.isThesis) p += 45
    if (d.isDiamond) p += 25
    if (d.isAxiom) p += 15
    if (d.inboxItems.length > 0) p += 20
    return p
  }

  const ordered = [...layoutNodes].sort((a, b) => priorityOf(b) - priorityOf(a) || a.id.localeCompare(b.id))
  const overlaps = (box) => placed.some((b) =>
    box.x1 < b.x2 && box.x2 > b.x1 && box.y1 < b.y2 && box.y2 > b.y1)

  for (const n of ordered) {
    const mustShow = n.id === hoveredId || n.id === pinnedId || (searchActive && n.data.searchMatch)
    const fontSize = n.id === pinnedId || n.id === hoveredId ? 10.8 : 9.8
    const charW = fontSize * 0.56
    const estW = Math.min(180, Math.max(28, n.shortTitle.length * charW + 8))
    const boxH = fontSize + 4
    const onRight = Math.cos(n.theta * D2R) >= 0

    // Prefer outward side; if it would clip past viewBox edge, flip to the opposite side.
    const trySide = (rightSide) => {
      const anchor = rightSide ? 'start' : 'end'
      const rawX = rightSide ? n.x + n.r + 6 : n.x - (n.r + 6)
      const x1 = rightSide ? rawX : rawX - estW
      const x2 = rightSide ? rawX + estW : rawX
      return { anchor, rawX, x1, x2, fitsX: x1 >= padX && x2 <= width - padX }
    }

    let side = trySide(onRight)
    if (!side.fitsX) {
      const alt = trySide(!onRight)
      if (alt.fitsX) side = alt
    }
    // Clamp horizontally into viewBox so outer labels never clip off the SVG border
    let clampedX = side.rawX
    if (side.anchor === 'start' && clampedX + estW > width - padX) {
      clampedX = Math.max(padX, width - padX - estW)
    } else if (side.anchor === 'end' && clampedX - estW < padX) {
      clampedX = Math.min(width - padX, padX + estW)
    }
    const bx1 = side.anchor === 'start' ? clampedX : clampedX - estW
    const bx2 = side.anchor === 'start' ? clampedX + estW : clampedX

    let chosen = null
    const offsets = [0, -13, 13, -24, 24]
    for (const dy of offsets) {
      const baselineY = Math.min(height - padY, Math.max(padY + boxH * 0.5, n.y + 3.5 + dy))
      const box = { x1: bx1 - 2, x2: bx2 + 2, y1: baselineY - boxH * 0.85, y2: baselineY + boxH * 0.25 }
      if (!overlaps(box)) {
        chosen = { x: Math.round((clampedX - n.x) * 10) / 10, y: Math.round((baselineY - n.y) * 10) / 10, anchor: side.anchor, box }
        break
      }
    }
    if (!chosen && mustShow) {
      const baselineY = Math.min(height - padY, Math.max(padY + boxH * 0.5, n.y + 3.5))
      const box = { x1: bx1 - 2, x2: bx2 + 2, y1: baselineY - boxH * 0.85, y2: baselineY + boxH * 0.25 }
      chosen = { x: Math.round((clampedX - n.x) * 10) / 10, y: Math.round((baselineY - n.y) * 10) / 10, anchor: side.anchor, box }
    }
    if (chosen) {
      placed.push(chosen.box)
      result.set(n.id, chosen)
    }
  }
  return result
}

const MEMOME_MAP_CSS = `
.stet-hasse { display: flex; flex-direction: column; gap: 12px; color: var(--dsw-alias-label-primary, rgb(249, 250, 251)); }
.stet-hasse-bar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
}
.stet-hasse-seg {
  display: inline-flex;
  gap: 2px;
  padding: 2px;
  border-radius: var(--dsw-radius-sm, 8px);
  background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.06));
}
.stet-hasse-segBtn {
  border: 0;
  background: transparent;
  border-radius: 6px;
  padding: 4px 10px;
  cursor: pointer;
  color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
  font: inherit;
  font-size: 12px;
  font-weight: 500;
}
.stet-hasse-segBtn[aria-pressed="true"] {
  background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14));
}
.stet-hasse-search {
  flex: 1 1 170px;
  max-width: 240px;
  min-width: 120px;
  padding: 5px 9px;
  border: 0;
  border-radius: 6px;
  background: var(--dsw-specific-input-major, rgb(35, 35, 36));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  font: inherit;
  font-size: 12px;
}
.stet-hasse-legend {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px 14px;
  font-size: 11px;
  color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184));
}
.stet-hasse-dot {
  display: inline-block;
  width: 8px;
  height: 8px;
  border-radius: 999px;
  margin-right: 4px;
  vertical-align: middle;
}
.stet-hasse-diamond {
  display: inline-block;
  width: 7px;
  height: 7px;
  transform: rotate(45deg);
  margin-right: 5px;
  vertical-align: middle;
}
.stet-hasse-grid {
  display: grid;
  grid-template-columns: minmax(0, 1.45fr) minmax(270px, 0.95fr);
  gap: 14px;
  align-items: start;
}
@media (max-width: 860px) {
  .stet-hasse-grid { grid-template-columns: 1fr; }
}
.stet-hasse-stage {
  position: relative;
  width: 100%;
  overflow: auto;
  border-radius: var(--dsw-radius-md, 12px);
  background:
    radial-gradient(circle at 50% 50%, color-mix(in srgb, var(--dsw-alias-state-business-primary, rgb(212, 175, 55)) 7%, transparent) 0%, transparent 62%),
    var(--dsw-alias-bg-layer-1, rgb(18, 18, 20));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  min-height: 440px;
  max-height: 680px;
  display: flex;
}
.stet-hasse-svg { display: block; margin: auto; user-select: none; max-width: none; flex-shrink: 0; touch-action: none; }
.stet-hasse-label {
  paint-order: stroke;
  stroke: rgba(18, 18, 20, 0.92);
  stroke-width: 3.6px;
  stroke-linejoin: round;
  pointer-events: none;
}
.stet-hasse-node { cursor: grab; transition: opacity 120ms ease; }
.stet-hasse-node--dragging { cursor: grabbing; }
.stet-hasse-node:hover { opacity: 1 !important; }
.stet-hasse-panel {
  padding: 14px 15px;
  border-radius: var(--dsw-radius-md, 12px);
  background: var(--dsw-alias-bg-layer-1, rgb(28, 28, 30));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.12));
  display: flex;
  flex-direction: column;
  gap: 10px;
  font-size: 12.5px;
  max-height: 640px;
  overflow-y: auto;
}
.stet-hasse-title { font-size: 15px; font-weight: 600; line-height: 1.35; margin: 0; }
.stet-hasse-chips { display: flex; flex-wrap: wrap; gap: 5px; align-items: center; }
.stet-hasse-chip {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  background: rgba(255, 255, 255, 0.05);
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l2, rgba(255, 255, 255, 0.14));
  color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
}
.stet-hasse-chipBtn {
  border: 0;
  cursor: pointer;
  font: inherit;
  font-size: 11px;
  transition: background 120ms ease;
}
.stet-hasse-chipBtn:hover {
  background: var(--dsw-alias-interactive-bg-hover, rgba(255, 255, 255, 0.12));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
}
.stet-hasse-quote {
  margin: 0;
  padding: 7px 10px;
  border-left: 2px solid var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
  background: rgba(255, 255, 255, 0.03);
  border-radius: 0 6px 6px 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--dsw-alias-label-secondary, rgb(207, 211, 214));
}
.stet-hasse-subLabel {
  font-size: 10.5px;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-transform: uppercase;
  color: var(--dsw-alias-label-tertiary, rgb(173, 178, 184));
  margin-bottom: 4px;
}
.stet-hasse-signals {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px 14px;
  border-radius: var(--dsw-radius-md, 12px);
  background: var(--dsw-alias-bg-layer-1, rgb(28, 28, 30));
  box-shadow: inset 0 0 0 0.5px var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
}
.stet-hasse-signalCard {
  padding: 9px 11px;
  border-radius: 8px;
  background: var(--dsw-alias-bg-layer-2, rgb(38, 38, 41));
  border: 0.5px solid var(--dsw-alias-border-l1, rgba(255, 255, 255, 0.08));
  font-size: 12.5px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.stet-hasse-inboxToolbar {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}
.stet-hasse-pill[aria-pressed="true"] {
  background: var(--dsw-alias-bg-layer-2, rgb(44, 44, 46));
  color: var(--dsw-alias-label-primary, rgb(249, 250, 251));
  box-shadow: inset 0 0 0 1px var(--dsw-alias-state-business-primary, rgb(212, 175, 55));
}
.stet-hasse-pillPaused {
  color: rgb(251, 191, 36);
  background: rgba(245, 158, 11, 0.12);
  box-shadow: inset 0 0 0 0.5px rgba(245, 158, 11, 0.45);
}
.stet-hasse-pillPaused[aria-pressed="true"] {
  background: rgba(245, 158, 11, 0.22);
  color: rgb(254, 243, 199);
  box-shadow: inset 0 0 0 1px rgb(245, 158, 11);
}
.stet-hasse-batchAck {
  margin-left: auto;
}
.stet-hasse-showMoreRow {
  display: flex;
  justify-content: center;
  padding-top: 2px;
}
`

/**
 * Create the React `<RadialHasseMemome />` component.
 */
export function createV8MemomeMap(React) {
  const h = React.createElement
  const { useCallback, useEffect, useMemo, useRef, useState } = React

  return function RadialHasseMemome({
    callV8,
    fieldState = null,
    refreshNonce = 0,
    onEnsureFieldState,
    onChanged,
    onNotice,
    onError,
  } = {}) {
    const [loading, setLoading] = useState(true)
    const [memeWeb, setMemeWeb] = useState(null)
    const [scopedMemeWeb, setScopedMemeWeb] = useState(null)
    const [strandsReport, setStrandsReport] = useState(null)
    const [flags, setFlags] = useState([])
    const [inbox, setInbox] = useState(null)
    const [chronology, setChronology] = useState(null)

    const [lens, setLens] = useState('argument') // 'argument' | 'strands'
    const [essayFilter, setEssayFilter] = useState('all')
    const [strandId, setStrandId] = useState(null)
    const [includeMotifs, setIncludeMotifs] = useState(false)
    const [maxNodes, setMaxNodes] = useState(48)
    const [searchQuery, setSearchQuery] = useState('')
    const [selectedNodeId, setSelectedNodeId] = useState(null)
    const [hoveredNodeId, setHoveredNodeId] = useState(null)
    const [draggingNodeId, setDraggingNodeId] = useState(null)
    const [focusConeId, setFocusConeId] = useState(null)
    const [radialGravity, setRadialGravity] = useState(true)
    const [layoutResetNonce, setLayoutResetNonce] = useState(0)
    const [zoom, setZoom] = useState(1.0)
    const [signalTab, setSignalTab] = useState('inbox') // 'inbox' | 'shifts'
    const [inboxSpeciesFilter, setInboxSpeciesFilter] = useState('all')
    const [inboxVisibleCount, setInboxVisibleCount] = useState(INBOX_PAGE_SIZE)
    const [batchAckProgress, setBatchAckProgress] = useState(null)
    const [busyAction, setBusyAction] = useState(null)

    const mountedRef = useRef(true)
    const busyRef = useRef(false)
    const reqSeqRef = useRef(0)
    const fieldStateRef = useRef(fieldState)
    fieldStateRef.current = fieldState
    const svgRef = useRef(null)
    const stageRef = useRef(null)
    const zoomAnchorRef = useRef(null)
    const panCleanupRef = useRef(null)
    const panSuppressClickRef = useRef(false)
    const userPinsRef = useRef(new Map()) // nodeId -> { x, y }
    const releasedAutoPinsRef = useRef(new Set()) // auto-anchored nodeIds explicitly unpinned
    const simRef = useRef(null)
    const rafRef = useRef(null)
    const dragRef = useRef(null)
    const dragCleanupRef = useRef(null)
    const dragSuppressClickRef = useRef(false)
    const radialGravityRef = useRef(radialGravity)
    radialGravityRef.current = radialGravity

    useEffect(() => {
      mountedRef.current = true
      return () => { mountedRef.current = false }
    }, [])

    const loadMemome = useCallback(async () => {
      if (!mountedRef.current) return
      if (typeof callV8 !== 'function') {
        setLoading(false)
        return
      }
      const seq = ++reqSeqRef.current
      setLoading(true)

      const safeCall = async (method, params) => {
        try {
          return { ok: true, value: await callV8(method, params) }
        } catch (err) {
          return { ok: false, code: err?.code, message: err?.message }
        }
      }

      const [webRes, strandsRes, flagsRes, inboxRes, chronRes] = await Promise.all([
        safeCall('get_meme_web', { limit: 200 }),
        safeCall('get_memome_strands', { limit_strands: 25, include_singletons: false }),
        safeCall('list_memome_flags', { limit: 200 }),
        safeCall('get_subconscious_inbox', { limit: 150 }),
        safeCall('get_chronology_findings', { limit: 80 }),
      ])

      if (!mountedRef.current || seq !== reqSeqRef.current) return

      if (webRes.ok && webRes.value) setMemeWeb(webRes.value)
      if (strandsRes.ok && strandsRes.value) setStrandsReport(strandsRes.value)
      if (flagsRes.ok) {
        const list = Array.isArray(flagsRes.value) ? flagsRes.value : (flagsRes.value?.flags || [])
        setFlags(list)
      }
      if (inboxRes.ok && inboxRes.value) setInbox(inboxRes.value)
      if (chronRes.ok && chronRes.value) setChronology(chronRes.value)

      // If bounded Memome RPCs aren't live on this host (e.g. older dsh process or mock test),
      // request `field_state` so the Radial Hasse still renders cleanly from nodes + arrows.
      const hasBounded = Boolean(
        (webRes.ok && Array.isArray(webRes.value?.memes) && webRes.value.memes.length > 0)
        || (strandsRes.ok && Array.isArray(strandsRes.value?.strands) && strandsRes.value.strands.length > 0),
      )
      if (!hasBounded && !fieldStateRef.current && typeof onEnsureFieldState === 'function') {
        void onEnsureFieldState()
      }

      setLoading(false)
    }, [callV8, onEnsureFieldState])

    useEffect(() => {
      void loadMemome()
    }, [loadMemome, refreshNonce])

    // When filtering Argument Web to a single essay, fetch that essay's complete `#meme` subgraph
    // via `essay_filters` so none of its concepts/edges are truncated by the global limit.
    useEffect(() => {
      if (lens !== 'argument' || !essayFilter || essayFilter === 'all' || typeof callV8 !== 'function') {
        setScopedMemeWeb(null)
        return undefined
      }
      let cancelled = false
      void (async () => {
        try {
          const res = await callV8('get_meme_web', { essay_filters: [essayFilter], limit: 200 })
          if (!cancelled && mountedRef.current && res && Array.isArray(res.memes)) {
            setScopedMemeWeb(res)
          }
        } catch {
          if (!cancelled && mountedRef.current) setScopedMemeWeb(null)
        }
      })()
      return () => { cancelled = true }
    }, [lens, essayFilter, callV8, refreshNonce])

    const effectiveMemeWeb = useMemo(() => {
      if (essayFilter !== 'all' && scopedMemeWeb) {
        // Preserve the full essay catalog from the global `memeWeb` so the essay picker stays populated.
        return {
          ...scopedMemeWeb,
          essays: Array.isArray(memeWeb?.essays) && memeWeb.essays.length > 0 ? memeWeb.essays : scopedMemeWeb.essays,
        }
      }
      return memeWeb
    }, [essayFilter, scopedMemeWeb, memeWeb])

    const model = useMemo(
      () => buildRadialHasseModel({
        memeWeb: effectiveMemeWeb,
        strandsReport,
        fieldState,
        flags,
        inbox,
        chronology,
        lens,
        essayFilter,
        strandId,
        includeMotifs,
        focusNodeId: focusConeId,
        maxNodes: essayFilter !== 'all' || focusConeId ? 200 : maxNodes,
        searchQuery,
      }),
      [effectiveMemeWeb, strandsReport, fieldState, flags, inbox, chronology, lens, essayFilter, strandId, includeMotifs, focusConeId, maxNodes, searchQuery],
    )

    const baseLayout = useMemo(
      () => computeRadialHasseLayout(model, {
        width: 920,
        height: 780,
        radialGravity,
        userPins: userPinsRef.current,
        releasedAutoPins: releasedAutoPinsRef.current,
      }),
      // eslint-disable-next-line react-hooks/exhaustive-deps
      [model, radialGravity, layoutResetNonce],
    )

    const [simTick, setSimTick] = useState(0)

    // Synchronize mutable live simulation buffer whenever `baseLayout` rebuilds.
    const lastBaseLayoutRef = useRef(null)
    if (lastBaseLayoutRef.current !== baseLayout) {
      lastBaseLayoutRef.current = baseLayout
      simRef.current = {
        ...baseLayout,
        rawEdges: model.edges,
        alpha: 0,
      }
    }

    const stopSimLoop = useCallback(() => {
      if (rafRef.current !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafRef.current)
      }
      rafRef.current = null
    }, [])

    const commitSimFrame = useCallback(() => {
      const sim = simRef.current
      if (!sim) return
      const minDim = Math.min(sim.width, sim.height)
      sim.edges = buildLayoutEdges(sim.nodesById, sim.rawEdges, { cx: sim.cx, cy: sim.cy, minDim })
      if (mountedRef.current) setSimTick((t) => t + 1)
    }, [])

    const reheatSim = useCallback((targetAlpha = 0.55) => {
      const sim = simRef.current
      if (!sim || sim.nodes.length === 0) return
      sim.alpha = Math.max(sim.alpha || 0, targetAlpha)
      if (typeof requestAnimationFrame !== 'function') {
        // Headless/JSDOM fallback: advance a short synchronous burst so pin release visibly relaxes
        for (let i = 0; i < 24; i += 1) {
          const step = stepRadialForceLayout(sim.nodes, sim.rawEdges, {
            width: sim.width,
            height: sim.height,
            cx: sim.cx,
            cy: sim.cy,
            alpha: sim.alpha,
            radialGravity: radialGravityRef.current,
          })
          sim.alpha = step.alpha
          if (step.maxMove < 0.08) break
        }
        commitSimFrame()
        return
      }
      if (rafRef.current !== null) return
      const loop = () => {
        rafRef.current = null
        if (!mountedRef.current || !simRef.current) return
        const cur = simRef.current
        const step = stepRadialForceLayout(cur.nodes, cur.rawEdges, {
          width: cur.width,
          height: cur.height,
          cx: cur.cx,
          cy: cur.cy,
          alpha: cur.alpha,
          radialGravity: radialGravityRef.current,
        })
        cur.alpha = dragRef.current ? Math.max(step.alpha, 0.25) : step.alpha
        commitSimFrame()
        if (dragRef.current || (cur.alpha > 0.012 && step.maxMove > 0.06)) {
          rafRef.current = requestAnimationFrame(loop)
        }
      }
      rafRef.current = requestAnimationFrame(loop)
    }, [commitSimFrame])

    useEffect(() => () => {
      stopSimLoop()
      dragCleanupRef.current?.()
      panCleanupRef.current?.()
    }, [stopSimLoop])

    const clampZoom = useCallback((z) => Math.max(0.45, Math.min(3.0, Math.round(z * 1000) / 1000)), [])

    const hasStage = model.nodes.length > 0

    // Non-passive wheel listener on the graph stage so scrollwheel (and trackpad pinch) zooms
    // smoothly around the cursor without scrolling the outer console container.
    useEffect(() => {
      if (!hasStage) return undefined
      const stage = stageRef.current
      if (!stage || typeof stage.addEventListener !== 'function') return undefined
      const onWheel = (ev) => {
        if (!ev || ev.deltaY === 0) return
        ev.preventDefault()
        const unit = ev.deltaMode === 1 ? 16 : (ev.deltaMode === 2 ? 240 : 1)
        const rawDelta = Number(ev.deltaY) * unit
        if (!Number.isFinite(rawDelta) || rawDelta === 0) return
        const clampedDelta = Math.max(-160, Math.min(160, rawDelta))
        const sensitivity = ev.ctrlKey ? 0.008 : 0.0025
        const factor = Math.exp(-clampedDelta * sensitivity)
        const svg = svgRef.current
        if (svg && typeof svg.getBoundingClientRect === 'function' && typeof stage.getBoundingClientRect === 'function') {
          const svgRect = svg.getBoundingClientRect()
          const stageRect = stage.getBoundingClientRect()
          if (svgRect.width > 0 && svgRect.height > 0) {
            zoomAnchorRef.current = {
              relX: (ev.clientX - svgRect.left) / svgRect.width,
              relY: (ev.clientY - svgRect.top) / svgRect.height,
              cursorX: ev.clientX - stageRect.left,
              cursorY: ev.clientY - stageRect.top,
            }
          }
        }
        setZoom((prev) => clampZoom(prev * factor))
      }
      stage.addEventListener('wheel', onWheel, { passive: false })
      return () => { stage.removeEventListener('wheel', onWheel) }
    }, [hasStage, clampZoom])

    // Keep the graph point under the cursor anchored as zoom updates.
    useEffect(() => {
      const anchor = zoomAnchorRef.current
      if (!anchor) return
      zoomAnchorRef.current = null
      const stage = stageRef.current
      const svg = svgRef.current
      if (!stage || !svg || typeof svg.getBoundingClientRect !== 'function' || typeof stage.getBoundingClientRect !== 'function') return
      const svgRect = svg.getBoundingClientRect()
      const stageRect = stage.getBoundingClientRect()
      if (svgRect.width <= 0 || svgRect.height <= 0) return
      const svgOffsetLeft = (svgRect.left - stageRect.left) + stage.scrollLeft
      const svgOffsetTop = (svgRect.top - stageRect.top) + stage.scrollTop
      const targetLeft = svgOffsetLeft + anchor.relX * svgRect.width - anchor.cursorX
      const targetTop = svgOffsetTop + anchor.relY * svgRect.height - anchor.cursorY
      if (Number.isFinite(targetLeft)) stage.scrollLeft = Math.max(0, targetLeft)
      if (Number.isFinite(targetTop)) stage.scrollTop = Math.max(0, targetTop)
    }, [zoom])

    const startStagePan = useCallback((ev) => {
      if (ev.button !== undefined && ev.button !== 0) return
      const stage = stageRef.current
      if (!stage) return
      const startX = Number(ev.clientX) || 0
      const startY = Number(ev.clientY) || 0
      const startScrollLeft = stage.scrollLeft || 0
      const startScrollTop = stage.scrollTop || 0
      let moved = false
      panSuppressClickRef.current = false

      const onMove = (moveEv) => {
        const dx = (Number(moveEv.clientX) || 0) - startX
        const dy = (Number(moveEv.clientY) || 0) - startY
        if (!moved && Math.hypot(dx, dy) < 4) return
        moved = true
        panSuppressClickRef.current = true
        stage.scrollLeft = startScrollLeft - dx
        stage.scrollTop = startScrollTop - dy
      }
      const finish = () => {
        if (typeof window !== 'undefined') {
          window.removeEventListener('pointermove', onMove)
          window.removeEventListener('pointerup', finish)
          window.removeEventListener('pointercancel', finish)
        }
        panCleanupRef.current = null
      }
      panCleanupRef.current = finish
      if (typeof window !== 'undefined') {
        window.addEventListener('pointermove', onMove)
        window.addEventListener('pointerup', finish)
        window.addEventListener('pointercancel', finish)
      }
    }, [])

    const clientToSvgCoords = useCallback((clientX, clientY) => {
      const svg = svgRef.current
      const sim = simRef.current
      if (!svg || !sim) return null
      try {
        if (typeof svg.getScreenCTM === 'function') {
          const ctm = svg.getScreenCTM()
          if (ctm && typeof ctm.inverse === 'function') {
            const pt = typeof svg.createSVGPoint === 'function'
              ? svg.createSVGPoint()
              : (typeof DOMPoint === 'function' ? new DOMPoint() : null)
            if (pt) {
              pt.x = clientX
              pt.y = clientY
              const transformed = pt.matrixTransform(ctm.inverse())
              if (Number.isFinite(transformed.x) && Number.isFinite(transformed.y)) {
                return { x: transformed.x, y: transformed.y }
              }
            }
          }
        }
      } catch { /* fallback below */ }
      if (typeof svg.getBoundingClientRect === 'function') {
        const rect = svg.getBoundingClientRect()
        if (rect && rect.width > 0 && rect.height > 0) {
          return {
            x: ((clientX - rect.left) / rect.width) * sim.width,
            y: ((clientY - rect.top) / rect.height) * sim.height,
          }
        }
      }
      return { x: clientX, y: clientY }
    }, [])

    const pinNodeAt = useCallback((nodeId, coords = null) => {
      const sim = simRef.current
      const entry = sim?.nodesById?.get(nodeId)
      if (!entry) return
      const marginX = 28
      const marginY = 24
      if (coords && Number.isFinite(coords.x) && Number.isFinite(coords.y)) {
        entry.x = Math.round(Math.min(sim.width - marginX, Math.max(marginX, coords.x)) * 10) / 10
        entry.y = Math.round(Math.min(sim.height - marginY, Math.max(marginY, coords.y)) * 10) / 10
        entry.radius = Math.round(Math.hypot(entry.x - sim.cx, entry.y - sim.cy) * 10) / 10
        entry.theta = normDeg(Math.atan2(entry.y - sim.cy, entry.x - sim.cx) * R2D)
      }
      entry.vx = 0
      entry.vy = 0
      entry.fixed = true
      entry.pinOrigin = 'user'
      releasedAutoPinsRef.current.delete(nodeId)
      userPinsRef.current.set(nodeId, { x: entry.x, y: entry.y })
      commitSimFrame()
    }, [commitSimFrame])

    const unpinNode = useCallback((nodeId) => {
      const sim = simRef.current
      const entry = sim?.nodesById?.get(nodeId)
      if (!entry) return
      entry.fixed = false
      entry.pinOrigin = null
      userPinsRef.current.delete(nodeId)
      if (sim.prefixedIds?.has(nodeId)) {
        releasedAutoPinsRef.current.add(nodeId)
      }
      reheatSim(0.55)
    }, [reheatSim])

    const releaseAllPins = useCallback(() => {
      const sim = simRef.current
      if (!sim) return
      userPinsRef.current.clear()
      for (const n of sim.nodes) {
        n.fixed = false
        n.pinOrigin = null
        if (sim.prefixedIds?.has(n.id)) releasedAutoPinsRef.current.add(n.id)
      }
      reheatSim(0.7)
    }, [reheatSim])

    const resetForceLayout = useCallback(() => {
      stopSimLoop()
      userPinsRef.current.clear()
      releasedAutoPinsRef.current.clear()
      setLayoutResetNonce((n) => n + 1)
    }, [stopSimLoop])

    const startNodeDrag = useCallback((nodeId, ev) => {
      if (ev.button !== undefined && ev.button !== 0) return
      ev.stopPropagation()
      const startX = Number(ev.clientX) || 0
      const startY = Number(ev.clientY) || 0
      dragRef.current = { nodeId, startClientX: startX, startClientY: startY, moved: false }
      dragSuppressClickRef.current = false

      const onMove = (moveEv) => {
        const drag = dragRef.current
        if (!drag || drag.nodeId !== nodeId) return
        const mx = Number(moveEv.clientX) || 0
        const my = Number(moveEv.clientY) || 0
        if (!drag.moved && Math.hypot(mx - drag.startClientX, my - drag.startClientY) < 4) return
        if (!drag.moved) {
          drag.moved = true
          dragSuppressClickRef.current = true
          if (mountedRef.current) setDraggingNodeId(nodeId)
        }
        const pt = clientToSvgCoords(mx, my)
        if (pt) {
          pinNodeAt(nodeId, pt)
          reheatSim(0.4)
        }
      }

      const finish = () => {
        if (typeof window !== 'undefined') {
          window.removeEventListener('pointermove', onMove)
          window.removeEventListener('pointerup', finish)
          window.removeEventListener('pointercancel', finish)
        }
        dragCleanupRef.current = null
        const drag = dragRef.current
        dragRef.current = null
        if (mountedRef.current) setDraggingNodeId(null)
        if (drag?.moved) {
          setSelectedNodeId(nodeId)
          reheatSim(0.28)
        }
      }

      dragCleanupRef.current = () => {
        if (typeof window !== 'undefined') {
          window.removeEventListener('pointermove', onMove)
          window.removeEventListener('pointerup', finish)
          window.removeEventListener('pointercancel', finish)
        }
        dragRef.current = null
      }

      if (typeof window !== 'undefined') {
        window.addEventListener('pointermove', onMove)
        window.addEventListener('pointerup', finish)
        window.addEventListener('pointercancel', finish)
      }
    }, [clientToSvgCoords, pinNodeAt, reheatSim])

    const layout = simRef.current || baseLayout
    const fixedCounts = useMemo(() => {
      let total = 0
      let user = 0
      let auto = 0
      for (const n of layout.nodes) {
        if (n.fixed) {
          total += 1
          if (n.pinOrigin === 'user') user += 1
          else auto += 1
        }
      }
      return { total, user, auto }
    }, [layout, simTick])

    // Explicit pinned selection (click / focus cone) vs passive inspector preview.
    // On initial load nothing is pinned, so the full Radial Hasse renders at 100% contrast
    // instead of ghosting 80% of the graph around an auto-picked node.
    const pinnedId = useMemo(() => {
      if (selectedNodeId && layout.nodesById.has(selectedNodeId)) return selectedNodeId
      if (focusConeId && layout.nodesById.has(focusConeId)) return focusConeId
      return null
    }, [selectedNodeId, focusConeId, layout, simTick])

    const activeHoverId = hoveredNodeId && layout.nodesById.has(hoveredNodeId) ? hoveredNodeId : null
    const highlightNodeId = activeHoverId || pinnedId

    // Inspector preview: explicit click if pinned, else first search match, else most-connected node
    const selectedEntry = useMemo(() => {
      if (pinnedId && layout.nodesById.has(pinnedId)) {
        return layout.nodesById.get(pinnedId)
      }
      if (model.searchActive) {
        const hit = layout.nodes.find((n) => n.data.searchMatch)
        if (hit) return hit
      }
      return layout.nodes
        .slice()
        .sort((a, b) =>
          ((b.data.parents.length + b.data.children.length) - (a.data.parents.length + a.data.children.length))
          || (Number(b.data.isThesis) - Number(a.data.isThesis)))[0] || null
    }, [pinnedId, layout, model.searchActive, simTick])

    // Compute ancestor + descendant cone ONLY when a node is actively hovered or explicitly selected.
    const coneIds = useMemo(() => {
      if (!highlightNodeId || !layout.nodesById.has(highlightNodeId)) return null
      const set = new Set([highlightNodeId])
      const up = [highlightNodeId]
      while (up.length > 0) {
        const cur = up.pop()
        const entry = layout.nodesById.get(cur)
        for (const p of entry?.data?.parents || []) {
          if (layout.nodesById.has(p) && !set.has(p)) { set.add(p); up.push(p) }
        }
      }
      const down = [highlightNodeId]
      while (down.length > 0) {
        const cur = down.pop()
        const entry = layout.nodesById.get(cur)
        for (const c of entry?.data?.children || []) {
          if (layout.nodesById.has(c) && !set.has(c)) { set.add(c); down.push(c) }
        }
      }
      for (const e of layout.edges) {
        if (e.fromId === highlightNodeId) set.add(e.toId)
        if (e.toId === highlightNodeId) set.add(e.fromId)
      }
      return set
    }, [highlightNodeId, layout, simTick])

    const labelPlacements = useMemo(
      () => placeRadialLabels(layout.nodes, {
        width: layout.width,
        height: layout.height,
        pinnedId,
        hoveredId: activeHoverId,
        coneIds,
        searchActive: model.searchActive,
      }),
      [layout, pinnedId, activeHoverId, coneIds, model.searchActive, simTick],
    )

    const applyFlag = async (targetId, kind) => {
      if (busyRef.current || typeof callV8 !== 'function') return
      busyRef.current = true
      setBusyAction(`flag:${kind}`)
      try {
        let notice = 'Promoted node for background crawlers.'
        if (kind === 'clear') {
          await callV8('clear_memome_flag', { target_id: targetId })
          notice = 'Cleared epigenetic flag on node.'
        } else if (kind === 'insulate') {
          await callV8('set_memome_flag', {
            target_id: targetId,
            species: '*',
            mark_kind: 'insulator',
            polarity: 'inhibit',
            strength: 3.0,
            reason: 'Insulated from Stet Radial Hasse UI',
          })
          notice = 'Marked node as insulator boundary.'
        } else if (kind === 'inhibit') {
          await callV8('set_memome_flag', {
            target_id: targetId,
            species: '*',
            mark_kind: 'affinity',
            polarity: 'inhibit',
            strength: 5.0,
            reason: 'Inhibited from Stet Radial Hasse UI',
          })
          notice = 'Inhibited node for background crawlers.'
        } else {
          await callV8('set_memome_flag', {
            target_id: targetId,
            species: '*',
            mark_kind: 'affinity',
            polarity: 'promote',
            strength: 2.5,
            reason: 'Promoted from Stet Radial Hasse UI',
          })
        }
        if (!mountedRef.current) return
        onNotice?.(notice)
        await loadMemome()
      } catch (err) {
        if (mountedRef.current) onError?.(err?.message || String(err))
      } finally {
        busyRef.current = false
        if (mountedRef.current) setBusyAction(null)
      }
    }

    const resolveInbox = async (item, action) => {
      if (busyRef.current || typeof callV8 !== 'function') return
      if (!item?.arrow_id && !item?.finding_node_id) return
      busyRef.current = true
      setBusyAction(`inbox:${item.arrow_id || item.finding_node_id}`)
      try {
        await callV8('resolve_inbox_item', {
          arrow_id: item.arrow_id,
          finding_node_id: item.finding_node_id,
          action,
        })
        if (!mountedRef.current) return
        onNotice?.(
          action === 'promote'
            ? 'Promoted crawler finding.'
            : action === 'acknowledge'
              ? 'Acknowledged crawler finding.'
              : 'Dismissed crawler finding.',
        )
        await loadMemome()
        if (!mountedRef.current) return
        onChanged?.()
      } catch (err) {
        if (mountedRef.current) onError?.(err?.message || String(err))
      } finally {
        busyRef.current = false
        if (mountedRef.current) setBusyAction(null)
      }
    }

    const knownMapIds = useMemo(() => {
      const ids = new Set()
      for (const m of Array.isArray(memeWeb?.memes) ? memeWeb.memes : []) if (m?.id) ids.add(m.id)
      for (const s of Array.isArray(strandsReport?.strands) ? strandsReport.strands : []) {
        for (const n of Array.isArray(s?.nodes) ? s.nodes : []) if (n?.id) ids.add(n.id)
      }
      for (const n of layout.nodes) ids.add(n.id)
      return ids
    }, [memeWeb, strandsReport, layout.nodes])

    const focusOnNode = (id) => {
      if (!id) return
      setSelectedNodeId(id)
      if (!layout.nodesById.has(id)) {
        setEssayFilter('all')
        setFocusConeId(id)
      }
    }

    const unreadInbox = useMemo(
      () => model.inboxItems.filter((it) => it && (it.inbox_state === 'unread' || it.inbox_state === 'surfaced' || !it.inbox_state)),
      [model.inboxItems],
    )

    const inboxSpeciesStats = useMemo(() => {
      const bySpecies = new Map()
      for (const item of unreadInbox) {
        const sp = String(item.species || 'crawler').trim() || 'crawler'
        let entry = bySpecies.get(sp)
        if (!entry) {
          entry = { species: sp, findingKeys: new Set(), itemCount: 0 }
          bySpecies.set(sp, entry)
        }
        entry.itemCount += 1
        const fk = item.finding_node_id || item.arrow_id
        if (fk) entry.findingKeys.add(fk)
      }
      return [...bySpecies.values()]
        .map((entry) => {
          const count = entry.findingKeys.size || entry.itemCount
          return {
            species: entry.species,
            count,
            itemCount: entry.itemCount,
            paused: count >= MAX_UNREAD_PER_SPECIES,
          }
        })
        .sort((a, b) => (Number(b.paused) - Number(a.paused)) || (b.count - a.count) || a.species.localeCompare(b.species))
    }, [unreadInbox])

    const activeSpeciesFilter = inboxSpeciesFilter === 'all'
      || inboxSpeciesStats.some((s) => s.species === inboxSpeciesFilter)
      ? inboxSpeciesFilter
      : 'all'

    useEffect(() => {
      setInboxVisibleCount(INBOX_PAGE_SIZE)
    }, [inboxSpeciesFilter])

    useEffect(() => {
      if (inboxSpeciesFilter !== 'all' && !inboxSpeciesStats.some((s) => s.species === inboxSpeciesFilter)) {
        setInboxSpeciesFilter('all')
        setInboxVisibleCount(INBOX_PAGE_SIZE)
      }
    }, [inboxSpeciesFilter, inboxSpeciesStats])

    const filteredInbox = useMemo(() => {
      if (activeSpeciesFilter === 'all') return unreadInbox
      return unreadInbox.filter((item) => (String(item.species || 'crawler').trim() || 'crawler') === activeSpeciesFilter)
    }, [unreadInbox, activeSpeciesFilter])

    const batchAckTargets = useMemo(() => {
      const seen = new Set()
      const targets = []
      for (const item of filteredInbox) {
        const key = item.finding_node_id || item.arrow_id
        if (!key || seen.has(key)) continue
        seen.add(key)
        targets.push(item)
        if (targets.length >= INBOX_BATCH_ACK_CAP) break
      }
      return targets
    }, [filteredInbox])

    const batchAckInbox = async () => {
      if (busyRef.current || typeof callV8 !== 'function' || batchAckTargets.length === 0) return
      busyRef.current = true
      const targets = batchAckTargets.slice()
      const total = targets.length
      setBusyAction('inbox:batch_ack')
      setBatchAckProgress({ done: 0, total })
      let succeeded = 0
      let failed = 0
      let lastError = null
      try {
        for (let i = 0; i < total; i += 1) {
          if (!mountedRef.current) break
          const item = targets[i]
          if (mountedRef.current) setBatchAckProgress({ done: i + 1, total })
          try {
            await callV8('resolve_inbox_item', {
              arrow_id: item.arrow_id,
              finding_node_id: item.finding_node_id,
              action: 'acknowledge',
            })
            succeeded += 1
          } catch (err) {
            failed += 1
            lastError = err
          }
        }
        if (!mountedRef.current) return
        if (failed > 0 && succeeded === 0) {
          onError?.(lastError?.message || `Failed to acknowledge ${failed} crawler finding(s).`)
        } else if (failed > 0) {
          onNotice?.(`Acknowledged ${succeeded}/${total} crawler findings (${failed} failed).`)
        } else {
          onNotice?.(`Acknowledged ${succeeded} crawler finding${succeeded === 1 ? '' : 's'}.`)
        }
        await loadMemome()
        if (!mountedRef.current) return
        onChanged?.()
      } catch (err) {
        if (mountedRef.current) onError?.(err?.message || String(err))
      } finally {
        busyRef.current = false
        if (mountedRef.current) {
          setBatchAckProgress(null)
          setBusyAction(null)
        }
      }
    }

    const visibleInbox = filteredInbox.slice(0, inboxVisibleCount)
    const remainingInboxCount = Math.max(0, filteredInbox.length - inboxVisibleCount)

    return h('section', {
      className: 'stet-hasse',
      'aria-label': 'Radial Hasse Memome Visualizer',
      'data-stet-v8-memome-map': '',
      'data-stet-memome-lens': model.lens,
      'data-stet-memome-nodes': String(model.nodes.length),
      'data-stet-memome-edges': String(model.edges.length),
    },
    h('style', null, MEMOME_MAP_CSS),

    // Top Controls Bar
    h('div', { className: 'stet-hasse-bar' },
      h('div', { className: 'stet-hasse-seg', role: 'group', 'aria-label': 'Memome lens' },
        h('button', {
          type: 'button',
          className: 'stet-hasse-segBtn',
          'aria-pressed': model.lens === 'argument' ? 'true' : 'false',
          'data-stet-memome-lens-btn': 'argument',
          onClick: () => { setLens('argument'); setFocusConeId(null) },
        }, 'Argument Web'),
        model.strands.length > 0 ? h('button', {
          type: 'button',
          className: 'stet-hasse-segBtn',
          'aria-pressed': model.lens === 'strands' ? 'true' : 'false',
          'data-stet-memome-lens-btn': 'strands',
          onClick: () => { setLens('strands'); setFocusConeId(null) },
        }, `Hasse Strands (${model.strands.length})`) : null),

      model.lens === 'argument' && model.essays.length > 0
        ? h('select', {
          className: 'stet-v8-select',
          'aria-label': 'Filter Radial Hasse by essay',
          'data-stet-memome-essay-select': '',
          value: essayFilter,
          onChange: (ev) => {
            setEssayFilter(ev.target.value)
            setFocusConeId(null)
            setSelectedNodeId(null)
          },
        },
        h('option', { value: 'all' }, `All essays (${model.essays.length})`),
        model.essays.map((e) => h('option', { key: e.docId, value: e.title },
          `${shortLabel(e.title, 36)} (${e.memeCount})`)))
        : null,

      model.lens === 'strands' && model.strands.length > 0
        ? h('select', {
          className: 'stet-v8-select',
          'aria-label': 'Select memosome strand',
          'data-stet-memome-strand-select': '',
          value: model.activeStrand?.strand_id || '',
          onChange: (ev) => {
            setStrandId(ev.target.value)
            setFocusConeId(null)
            setSelectedNodeId(null)
          },
        },
        model.strands.map((s, idx) => h('option', { key: s.strand_id, value: s.strand_id },
          `Strand ${idx + 1} · ${s.size} nodes · depth ${s.depth}`)))
        : null,

      model.lens === 'strands'
        ? h('label', { style: { display: 'inline-flex', alignItems: 'center', gap: '5px', fontSize: '11.5px', cursor: 'pointer' } },
          h('input', {
            type: 'checkbox',
            checked: includeMotifs,
            'data-stet-memome-toggle-motifs': '',
            onChange: (ev) => setIncludeMotifs(ev.target.checked),
          }),
          'Include #a×#b motifs')
        : null,

      essayFilter === 'all' && !focusConeId && model.totalAvailableNodes > 48
        ? h('select', {
          className: 'stet-v8-select',
          'aria-label': 'Node density',
          'data-stet-memome-density': '',
          value: String(maxNodes),
          onChange: (ev) => setMaxNodes(Number(ev.target.value)),
        },
        h('option', { value: '48' }, 'Core 48'),
        h('option', { value: '96' }, 'Extended 96'),
        h('option', { value: '300' }, `All (${model.totalAvailableNodes})`))
        : null,

      h('input', {
        type: 'search',
        className: 'stet-hasse-search',
        'aria-label': 'Search concepts in Memome',
        'data-stet-memome-search': '',
        placeholder: 'Find #meme or concept…',
        value: searchQuery,
        onChange: (ev) => setSearchQuery(ev.target.value),
      }),

      h('button', {
        type: 'button',
        className: 'stet-v8-btn stet-v8-btnSm' + (radialGravity ? ' stet-v8-btnPrimary' : ''),
        'aria-pressed': radialGravity ? 'true' : 'false',
        'data-stet-memome-toggle-gravity': '',
        title: 'Soft radial depth gravity keeps D0 axioms inward and derived claims outward while letting force springs cluster connected concepts',
        onClick: () => setRadialGravity((v) => !v),
      }, radialGravity ? 'Ring gravity: ON' : 'Free force'),

      fixedCounts.total > 0 ? h('button', {
        type: 'button',
        className: 'stet-v8-btn stet-v8-btnSm',
        'data-stet-memome-release-pins': '',
        title: `Release all ${fixedCounts.total} fixed node(s) (${fixedCounts.auto} pre-fixed anchor(s), ${fixedCounts.user} user pin(s))`,
        onClick: releaseAllPins,
      }, `Release pins (${fixedCounts.total})`) : null,

      (fixedCounts.user > 0 || releasedAutoPinsRef.current.size > 0) ? h('button', {
        type: 'button',
        className: 'stet-v8-btn stet-v8-btnSm',
        'data-stet-memome-reset-layout': '',
        title: 'Restore default pre-fixed anchors and re-settle force layout',
        onClick: resetForceLayout,
      }, 'Reset layout') : null,

      pinnedId && !focusConeId ? h('button', {
        type: 'button',
        className: 'stet-v8-btn stet-v8-btnSm',
        'data-stet-memome-clear-selection': '',
        onClick: () => setSelectedNodeId(null),
      }, 'Show all') : null,

      focusConeId ? h('button', {
        type: 'button',
        className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
        'data-stet-memome-exit-cone': '',
        onClick: () => setFocusConeId(null),
      }, 'Exit Focus Cone') : null,

      h('div', { style: { display: 'inline-flex', gap: '4px', marginLeft: 'auto', alignItems: 'center' } },
        h('span', { style: { fontSize: '11.5px', opacity: 0.72, marginRight: '4px' } },
          `${model.nodes.length}/${model.totalAvailableNodes} nodes · ${model.edges.length} edges`
          + (model.redundantEdgeCount > 0 ? ` · ${model.redundantEdgeCount} shortcuts elided` : '')),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Zoom out (or scroll down on map)',
          'data-stet-memome-zoom-out': '',
          onClick: () => setZoom((z) => clampZoom(z - 0.15)),
        }, '−'),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Reset zoom to 100%',
          'data-stet-memome-zoom-reset': '',
          onClick: () => setZoom(1.0),
        }, `${Math.round(zoom * 100)}%`),
        h('button', {
          type: 'button',
          className: 'stet-v8-btn stet-v8-btnSm',
          title: 'Zoom in (or scroll up on map)',
          'data-stet-memome-zoom-in': '',
          onClick: () => setZoom((z) => clampZoom(z + 0.15)),
        }, '+')),
    ),

    // Plain-English Legend (matches every node shape/color, pin mark, and edge arrow style)
    h('div', { className: 'stet-hasse-legend' },
      h('span', null, radialGravity
        ? ('Radial Force: D0 Axioms (center) → Derived Claims' + (layout.haloRadius ? ' · Outer Halo: Lateral/Unlinked' : ''))
        : 'Free Force Layout (ring gravity off)'),
      h('span', null,
        h('span', { className: 'stet-hasse-dot', style: { background: 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))' } }),
        'Axiom (D0)'),
      h('span', null,
        h('span', { className: 'stet-hasse-dot', style: { background: 'rgb(122, 170, 255)' } }),
        'Derived (D1+)'),
      h('span', null,
        h('span', { className: 'stet-hasse-diamond', style: { background: 'rgb(52, 211, 153)' } }),
        'Reconvergence (2+ premises)'),
      layout.haloRadius ? h('span', null,
        h('span', { className: 'stet-hasse-dot', style: { background: 'rgb(148, 163, 184)' } }),
        'Lateral / Unlinked') : null,
      h('span', null, 'Scroll to zoom · Drag or click node to fix · Double-click to unpin · Core axioms pre-fixed'),
      h('span', null, '→ Gold: Entails · Blue: Premise · Emerald: Synthesizes · - - Crimson: Tension · ··· Violet: Supersedes')),

    // Main Split: Radial Hasse SVG Astrolabe + Node Inspector
    loading && model.nodes.length === 0
      ? h('div', { className: 'stet-hasse-panel', 'data-stet-memome-loading': '' }, 'Loading Radial Hasse Memome…')
      : model.nodes.length === 0
        ? h('div', { className: 'stet-hasse-panel', 'data-stet-memome-empty': '' },
          'No concepts or Hasse entailment edges in this view yet. Analyze essays (`stet analyze`) or compile `#meme` arrows to populate your Radial Hasse Memome.')
        : h('div', { className: 'stet-hasse-grid' },
          // Left: Radial Hasse SVG Stage
          h('div', {
            ref: stageRef,
            className: 'stet-hasse-stage',
            'data-stet-hasse-stage': '',
          },
            h('svg', {
              ref: svgRef,
              className: 'stet-hasse-svg',
              style: { width: `${(zoom * 100).toFixed(1)}%`, height: 'auto' },
              viewBox: `0 0 ${layout.width} ${layout.height}`,
              role: 'img',
              'aria-label': 'Radial Hasse Memome Diagram',
              'data-stet-hasse-svg': '',
              onPointerDown: (ev) => {
                if (ev.target === ev.currentTarget || ev.target?.getAttribute?.('data-stet-hasse-bg') === 'true') {
                  startStagePan(ev)
                }
              },
              onClick: (ev) => {
                if (panSuppressClickRef.current) {
                  panSuppressClickRef.current = false
                  return
                }
                if (ev.target === ev.currentTarget || ev.target?.getAttribute?.('data-stet-hasse-bg') === 'true') {
                  setSelectedNodeId(null)
                }
              },
            },
            h('defs', null,
              Object.entries(EDGE_STYLE).map(([kind, st]) => h('marker', {
                key: kind,
                id: `stet-hasse-arrow-${kind}`,
                viewBox: '0 0 10 10',
                refX: '8',
                refY: '5',
                markerWidth: '6.5',
                markerHeight: '6.5',
                orient: 'auto',
              }, h('path', { d: 'M 0 1.2 L 9.2 5 L 0 8.8 L 2.2 5 z', fill: st.stroke })))),

            h('rect', {
              x: 0,
              y: 0,
              width: layout.width,
              height: layout.height,
              fill: 'transparent',
              'data-stet-hasse-bg': 'true',
            }),

            // Concentric Astrolabe Guide Rings (visible under Ring gravity; faint crosshair when free)
            h('g', { 'data-stet-hasse-rings': '', opacity: radialGravity ? 1 : 0.28 },
              h('line', { x1: layout.cx, y1: 24, x2: layout.cx, y2: layout.height - 24, stroke: 'rgba(255, 255, 255, 0.04)', strokeWidth: 1, 'data-stet-hasse-bg': 'true' }),
              h('line', { x1: 24, y1: layout.cy, x2: layout.width - 24, y2: layout.cy, stroke: 'rgba(255, 255, 255, 0.04)', strokeWidth: 1, 'data-stet-hasse-bg': 'true' }),
              layout.rings.map((ring) => h('g', { key: ring.ring },
                h('circle', {
                  cx: layout.cx,
                  cy: layout.cy,
                  r: ring.radius,
                  fill: 'none',
                  stroke: ring.ring === 0 ? 'rgba(212, 175, 55, 0.24)' : 'rgba(255, 255, 255, 0.085)',
                  strokeWidth: ring.ring === 0 ? 1.15 : 0.85,
                  strokeDasharray: ring.ring === 0 ? undefined : '4 5',
                  pointerEvents: 'none',
                }),
                h('text', {
                  x: layout.cx + 6,
                  y: layout.cy - ring.radius + 11,
                  fill: 'rgba(180, 174, 160, 0.62)',
                  fontSize: '9',
                  fontWeight: '600',
                  letterSpacing: '0.06em',
                  pointerEvents: 'none',
                }, ring.label))),
              layout.haloRadius ? h('g', { 'data-stet-hasse-halo': '' },
                h('circle', {
                  cx: layout.cx,
                  cy: layout.cy,
                  r: layout.haloRadius,
                  fill: 'none',
                  stroke: 'rgba(148, 163, 184, 0.16)',
                  strokeWidth: 0.9,
                  strokeDasharray: '2 6',
                  pointerEvents: 'none',
                }),
                h('text', {
                  x: layout.cx + 6,
                  y: layout.cy - layout.haloRadius + 11,
                  fill: 'rgba(148, 163, 184, 0.56)',
                  fontSize: '8.5',
                  fontWeight: '600',
                  letterSpacing: '0.06em',
                  pointerEvents: 'none',
                }, 'LATERAL · UNLINKED')) : null),

            // Directed & Lateral Curved Splines (trimmed cleanly to node rims with color-matched arrowheads)
            h('g', { 'data-stet-hasse-edges': '' },
              layout.edges.map((edge) => {
                const inCone = !coneIds || (coneIds.has(edge.fromId) && coneIds.has(edge.toId))
                const touchesActive = highlightNodeId && (edge.fromId === highlightNodeId || edge.toId === highlightNodeId)
                return h('path', {
                  key: edge.id,
                  d: edge.pathD,
                  fill: 'none',
                  stroke: edge.style.stroke,
                  strokeWidth: touchesActive ? edge.style.width + 0.75 : edge.style.width,
                  strokeDasharray: edge.style.dash || undefined,
                  opacity: touchesActive ? 0.98 : (coneIds ? (inCone ? 0.74 : 0.12) : 0.72),
                  markerEnd: `url(#stet-hasse-arrow-${edge.kind || 'premise'})`,
                  'data-stet-hasse-edge': edge.relation,
                })
              })),

            // Force-Directed Radial Hasse Nodes (drag or click to fix; double-click to release)
            h('g', { 'data-stet-hasse-nodes': '' },
              layout.nodes.map((n) => {
                const d = n.data
                const isPinned = pinnedId === n.id
                const isHovered = activeHoverId === n.id
                const isDragging = draggingNodeId === n.id
                const isActive = isPinned || isHovered || isDragging
                const inCone = !coneIds || coneIds.has(n.id)
                const dimmed = (coneIds && !inCone) || (model.searchActive && !d.searchMatch && !isActive)
                const opacity = dimmed ? 0.24 : 1.0
                const stroke = d.flagState === 'promoted'
                  ? 'rgb(250, 204, 21)'
                  : d.flagState === 'inhibited' || d.flagState === 'insulated'
                    ? 'rgb(148, 163, 184)'
                    : d.isUnlinked
                      ? 'rgb(148, 163, 184)'
                      : d.isDiamond
                        ? 'rgb(52, 211, 153)'
                        : d.isAxiom
                          ? 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))'
                          : 'rgb(122, 170, 255)'
                const fill = d.isUnlinked
                  ? 'rgba(148, 163, 184, 0.18)'
                  : d.isDiamond
                    ? 'rgba(16, 185, 129, 0.24)'
                    : d.isAxiom
                      ? 'rgba(212, 175, 55, 0.24)'
                      : 'rgba(59, 130, 246, 0.22)'
                const labelPlacement = labelPlacements.get(n.id) || null
                const roleSummary = d.isUnlinked
                  ? (d.isLateralOnly ? 'Lateral tension concept' : 'Unlinked concept')
                  : (d.isAxiom ? 'Axiom (D0)' : `Derived (D${d.depth})`)
                const pinHint = n.fixed
                  ? (n.pinOrigin === 'user' ? 'pinned (double-click to unpin)' : 'pre-fixed anchor (drag or double-click to unpin)')
                  : 'floating (click or drag to fix)'

                return h('g', {
                  key: n.id,
                  className: 'stet-hasse-node' + (isDragging ? ' stet-hasse-node--dragging' : ''),
                  transform: `translate(${n.x}, ${n.y})`,
                  opacity,
                  'data-stet-hasse-node': n.id,
                  'data-stet-hasse-depth': String(d.depth),
                  'data-stet-hasse-diamond': d.isDiamond ? 'true' : 'false',
                  'data-stet-hasse-unlinked': d.isUnlinked ? 'true' : 'false',
                  'data-stet-hasse-fixed': n.fixed ? 'true' : 'false',
                  'data-stet-hasse-pin-origin': n.pinOrigin || 'none',
                  onPointerDown: (ev) => startNodeDrag(n.id, ev),
                  onClick: (ev) => {
                    ev.stopPropagation()
                    if (dragSuppressClickRef.current) {
                      dragSuppressClickRef.current = false
                      return
                    }
                    if (selectedNodeId === n.id) {
                      setSelectedNodeId(null)
                    } else {
                      pinNodeAt(n.id)
                      setSelectedNodeId(n.id)
                    }
                  },
                  onDoubleClick: (ev) => {
                    ev.stopPropagation()
                    if (n.fixed) unpinNode(n.id)
                    else pinNodeAt(n.id)
                  },
                  onMouseEnter: () => setHoveredNodeId(n.id),
                  onMouseLeave: () => setHoveredNodeId((cur) => (cur === n.id ? null : cur)),
                },
                h('title', null, `${d.kind === 'meme' ? `#${d.label}` : d.label} — ${roleSummary} · ${pinHint}`),
                isActive ? h('circle', {
                  r: n.r + 5.5,
                  fill: 'none',
                  stroke: 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))',
                  strokeWidth: isPinned || isDragging ? 1.6 : 1.2,
                  strokeDasharray: '3 2',
                }) : null,
                d.isDiamond
                  ? h('polygon', {
                    points: `0,${-n.r * 1.15} ${n.r * 1.15},0 0,${n.r * 1.15} ${-n.r * 1.15},0`,
                    fill,
                    stroke,
                    strokeWidth: isActive ? 2.4 : 1.6,
                    strokeDasharray: d.flagState === 'inhibited' || d.flagState === 'insulated' ? '3 2' : undefined,
                  })
                  : h('circle', {
                    r: n.r,
                    fill,
                    stroke,
                    strokeWidth: isActive ? 2.4 : (d.isThesis ? 2.0 : 1.5),
                    strokeDasharray: d.flagState === 'inhibited' || d.flagState === 'insulated' ? '3 2' : undefined,
                  }),
                // Subtle center pin pip distinguishes fixed nodes (solid white-gold = user pin; muted gold = pre-fixed anchor)
                n.fixed ? h('circle', {
                  r: n.pinOrigin === 'user' ? 2.6 : 2.1,
                  fill: n.pinOrigin === 'user' ? 'rgb(255, 251, 235)' : 'rgba(212, 175, 55, 0.9)',
                  stroke: 'rgb(18, 18, 20)',
                  strokeWidth: 0.9,
                  pointerEvents: 'none',
                }) : null,
                d.inboxItems.length > 0 ? h('circle', {
                  cx: n.r * 0.72,
                  cy: -n.r * 0.72,
                  r: 3.4,
                  fill: 'rgb(244, 63, 94)',
                  stroke: 'rgb(18, 18, 20)',
                  strokeWidth: 1,
                }) : null,
                labelPlacement ? h('text', {
                  className: 'stet-hasse-label',
                  x: labelPlacement.x,
                  y: labelPlacement.y,
                  textAnchor: labelPlacement.anchor,
                  fill: isActive ? 'rgb(255, 255, 255)' : 'rgba(241, 245, 249, 0.90)',
                  fontSize: isActive ? '10.8' : '9.8',
                  fontWeight: isActive || d.isThesis ? '600' : '400',
                }, n.shortTitle) : null)
              }))),
          ),

          // Right: Selected Node Inspector
          selectedEntry ? (() => {
            const d = selectedEntry.data
            const parents = d.parents.map((pid) => layout.nodesById.get(pid)?.data).filter(Boolean)
            const children = d.children.map((cid) => layout.nodesById.get(cid)?.data).filter(Boolean)
            const touchingTensions = layout.edges.filter(
              (e) => (e.kind === 'tension' || e.kind === 'evolution') && (e.fromId === d.id || e.toId === d.id),
            )
            const layerLabel = d.isUnlinked
              ? (d.isLateralOnly ? 'Lateral · Tension' : 'Unlinked concept')
              : (d.isAxiom ? 'Axiom · D0' : `Layer D${d.depth}`)

            return h('aside', {
              className: 'stet-hasse-panel',
              'aria-label': 'Selected Memome node details',
              'data-stet-hasse-inspector': d.id,
            },
            !pinnedId ? h('div', { style: { fontSize: '11px', opacity: 0.65 } },
              'Overview preview · click or drag any node to fix it & highlight its lineage') : null,
            h('div', { style: { display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: '8px' } },
              h('h3', { className: 'stet-hasse-title' }, d.kind === 'meme' ? `#${d.label}` : d.label),
              h('div', { style: { display: 'inline-flex', gap: '4px', flexShrink: 0, flexWrap: 'wrap', justifyContent: 'flex-end' } },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (selectedEntry.fixed ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-memome-toggle-pin': d.id,
                  onClick: () => (selectedEntry.fixed ? unpinNode(d.id) : pinNodeAt(d.id)),
                }, selectedEntry.fixed ? 'Unpin pos' : 'Fix pos'),
                pinnedId && !focusConeId ? h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  onClick: () => setSelectedNodeId(null),
                }, 'Unfocus') : null,
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (focusConeId === d.id ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-memome-focus-cone': d.id,
                  onClick: () => setFocusConeId((cur) => (cur === d.id ? null : d.id)),
                }, focusConeId === d.id ? 'Full map' : 'Focus cone'))),

            h('div', { className: 'stet-hasse-chips' },
              h('span', { className: 'stet-hasse-chip' }, layerLabel),
              h('span', { className: 'stet-hasse-chip', 'data-stet-hasse-inspector-pin': selectedEntry.pinOrigin || 'free' },
                selectedEntry.fixed
                  ? (selectedEntry.pinOrigin === 'user' ? 'Pinned · fixed' : 'Anchor · pre-fixed')
                  : 'Floating'),
              d.truncatedParentCount > 0 ? h('span', { className: 'stet-hasse-chip', title: 'One or more parent concepts are outside the current node density cap' }, `+${d.truncatedParentCount} trimmed parent${d.truncatedParentCount === 1 ? '' : 's'}`) : null,
              d.isDiamond ? h('span', { className: 'stet-hasse-chip', style: { color: 'rgb(52, 211, 153)' } }, '◆ Reconvergence') : null,
              d.isThesis ? h('span', { className: 'stet-hasse-chip', style: { color: 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))' } }, 'Essay thesis') : null,
              d.grounding ? h('span', { className: 'stet-hasse-chip' }, d.grounding.replace(/_/g, ' ')) : null,
              d.flagState ? h('span', { className: 'stet-hasse-chip', 'data-stet-hasse-flag-state': d.flagState }, `flag: ${d.flagState}`) : null),

            d.formula ? h('div', { style: { fontFamily: 'var(--ds-font-family-code, ui-monospace, monospace)', fontSize: '11.5px', opacity: 0.9 } }, renderCjk(React, d.formula)) : null,
            d.definition ? h('div', { style: { lineHeight: 1.5, opacity: 0.9 } }, renderCjk(React, d.definition)) : null,

            // Essays containing this concept (click to filter Radial Hasse to that essay)
            d.essays.length > 0 ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, 'Appears in'),
              h('div', { className: 'stet-hasse-chips' },
                d.essays.map((title) => h('button', {
                  key: title,
                  type: 'button',
                  className: 'stet-hasse-chip stet-hasse-chipBtn',
                  title: 'Filter Radial Hasse to this essay',
                  onClick: () => {
                    setLens('argument')
                    setEssayFilter(title)
                    setFocusConeId(null)
                  },
                }, shortLabel(title, 34))))) : null,

            // Hasse Parents (what this claim rests on)
            parents.length > 0 ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, `Rests on (${parents.length})`),
              h('div', { className: 'stet-hasse-chips' },
                parents.map((p) => h('button', {
                  key: p.id,
                  type: 'button',
                  className: 'stet-hasse-chip stet-hasse-chipBtn',
                  onClick: () => setSelectedNodeId(p.id),
                }, `↑ ${shortLabel(p.label, 30)}`)))) : null,

            // Hasse Children (what this claim entails)
            children.length > 0 ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, `Entails (${children.length})`),
              h('div', { className: 'stet-hasse-chips' },
                children.map((ch) => h('button', {
                  key: ch.id,
                  type: 'button',
                  className: 'stet-hasse-chip stet-hasse-chipBtn',
                  onClick: () => setSelectedNodeId(ch.id),
                }, `↓ ${shortLabel(ch.label, 30)}`)))) : null,

            // Lateral Tensions & Supersessions
            touchingTensions.length > 0 ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, `Tensions & Shifts (${touchingTensions.length})`),
              h('div', { className: 'stet-hasse-chips' },
                touchingTensions.map((edge) => {
                  const otherId = edge.fromId === d.id ? edge.toId : edge.fromId
                  const other = layout.nodesById.get(otherId)?.data
                  if (!other) return null
                  return h('button', {
                    key: edge.id,
                    type: 'button',
                    className: 'stet-hasse-chip stet-hasse-chipBtn',
                    style: { color: edge.kind === 'tension' ? 'rgb(251, 113, 133)' : 'rgb(192, 132, 252)' },
                    title: edge.rationale || undefined,
                    onClick: () => setSelectedNodeId(other.id),
                  }, `${humanRelation(edge.relation)}: ${shortLabel(other.label, 28)}`)
                }))) : null,

            // Grounded Verbatim Quotes
            d.quotes.length > 0 ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, `Grounded Quotes (${d.quotes.length})`),
              h('div', { style: { display: 'flex', flexDirection: 'column', gap: '6px' } },
                d.quotes.slice(0, 3).map((q, idx) => h('blockquote', { key: idx, className: 'stet-hasse-quote' },
                  renderCjk(React, typeof q === 'string' ? q : (q.quote || q.text || '')),
                  q && typeof q === 'object' && q.essay
                    ? h('div', { style: { fontSize: '10.5px', opacity: 0.7, marginTop: '3px' } }, renderCjk(React, `— ${q.essay}`))
                    : null)))) : null,

            // Epigenetic Flag Controls (Promote / Inhibit / Insulate / Clear)
            typeof callV8 === 'function' ? h('div', null,
              h('div', { className: 'stet-hasse-subLabel' }, 'Epigenetic Attention'),
              h('div', { className: 'stet-v8-actions', style: { margin: 0 } },
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (d.flagState === 'promoted' ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-memome-flag-promote': d.id,
                  disabled: Boolean(busyAction),
                  onClick: () => { void applyFlag(d.id, 'promote') },
                }, 'Promote'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (d.flagState === 'inhibited' ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-memome-flag-inhibit': d.id,
                  disabled: Boolean(busyAction),
                  onClick: () => { void applyFlag(d.id, 'inhibit') },
                }, 'Inhibit'),
                h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm' + (d.flagState === 'insulated' ? ' stet-v8-btnPrimary' : ''),
                  'data-stet-memome-flag-insulate': d.id,
                  disabled: Boolean(busyAction),
                  onClick: () => { void applyFlag(d.id, 'insulate') },
                }, 'Insulate'),
                d.flagState ? h('button', {
                  type: 'button',
                  className: 'stet-v8-btn stet-v8-btnSm',
                  'data-stet-memome-flag-clear': d.id,
                  disabled: Boolean(busyAction),
                  onClick: () => { void applyFlag(d.id, 'clear') },
                }, 'Clear') : null)) : null,
            )
          })() : null,
        ),

    // Bottom Signals Strip: Subconscious Crawler Inbox & Chronology Shifts
    (unreadInbox.length > 0 || model.chronologyFindings.length > 0) ? h('div', {
      className: 'stet-hasse-signals',
      'data-stet-memome-signals': '',
    },
    h('div', { className: 'stet-hasse-bar' },
      h('div', { className: 'stet-hasse-seg', role: 'group', 'aria-label': 'Memome signals' },
        h('button', {
          type: 'button',
          className: 'stet-hasse-segBtn',
          'aria-pressed': signalTab === 'inbox' ? 'true' : 'false',
          'data-stet-memome-signal-tab': 'inbox',
          onClick: () => setSignalTab('inbox'),
        }, `Subconscious Inbox (${unreadInbox.length})`),
        h('button', {
          type: 'button',
          className: 'stet-hasse-segBtn',
          'aria-pressed': signalTab === 'shifts' ? 'true' : 'false',
          'data-stet-memome-signal-tab': 'shifts',
          onClick: () => setSignalTab('shifts'),
        }, `Chronology Shifts (${model.chronologyFindings.length})`))),

    signalTab === 'inbox'
      ? (unreadInbox.length === 0
        ? h('div', { style: { fontSize: '12px', opacity: 0.7 } }, 'Inbox clear — no unread crawler findings.')
        : h(React.Fragment, null,
          h('div', {
            className: 'stet-hasse-inboxToolbar',
            'data-stet-inbox-toolbar': '',
          },
          h('div', {
            className: 'stet-hasse-chips',
            role: 'group',
            'aria-label': 'Filter inbox by crawler species',
          },
          h('button', {
            type: 'button',
            className: 'stet-hasse-chip stet-hasse-chipBtn stet-hasse-pill',
            'data-stet-inbox-species-filter': 'all',
            'aria-pressed': activeSpeciesFilter === 'all' ? 'true' : 'false',
            onClick: () => {
              setInboxSpeciesFilter('all')
              setInboxVisibleCount(INBOX_PAGE_SIZE)
            },
          }, `All (${unreadInbox.length})`),
          inboxSpeciesStats.map((sp) => h('button', {
            key: sp.species,
            type: 'button',
            className: 'stet-hasse-chip stet-hasse-chipBtn stet-hasse-pill' + (sp.paused ? ' stet-hasse-pillPaused' : ''),
            'data-stet-inbox-species-filter': sp.species,
            'data-stet-inbox-species-paused': sp.paused ? sp.species : undefined,
            'aria-pressed': activeSpeciesFilter === sp.species ? 'true' : 'false',
            title: sp.paused
              ? `Paused at ${sp.count}/${MAX_UNREAD_PER_SPECIES} unread findings — acknowledge, promote, or dismiss items to resume ${sp.species}`
              : `${sp.count}/${MAX_UNREAD_PER_SPECIES} unread findings`,
            onClick: () => {
              setInboxSpeciesFilter(sp.species)
              setInboxVisibleCount(INBOX_PAGE_SIZE)
            },
          }, sp.paused
            ? `${sp.species} (${sp.count}/${MAX_UNREAD_PER_SPECIES} · PAUSED)`
            : `${sp.species} (${sp.count})`))),

          (batchAckTargets.length > 1 || Boolean(batchAckProgress)) && typeof callV8 === 'function' ? h('button', {
            type: 'button',
            className: 'stet-v8-btn stet-v8-btnSm stet-hasse-batchAck',
            'data-stet-inbox-batch-ack': '',
            disabled: Boolean(busyAction) || batchAckTargets.length === 0,
            title: `Mark up to ${INBOX_BATCH_ACK_CAP} unique findings read and free crawler inbox slots without canonizing or silencing`,
            onClick: () => { void batchAckInbox() },
          }, batchAckProgress
            ? `Acking ${batchAckProgress.done}/${batchAckProgress.total}…`
            : `Ack ${batchAckTargets.length} ${activeSpeciesFilter === 'all' ? 'shown' : activeSpeciesFilter}`) : null),

          visibleInbox.map((item, idx) => {
            const itemKey = item.arrow_id || item.finding_node_id || String(idx)
            const hasResolveId = Boolean(item.arrow_id || item.finding_node_id)
            return h('div', {
              key: item.arrow_id || `${item.finding_node_id || 'item'}_${idx}`,
              className: 'stet-hasse-signalCard',
              'data-stet-memome-inbox-item': itemKey,
            },
            h('div', { className: 'stet-hasse-chips' },
              h('span', { className: 'stet-hasse-chip', style: { color: 'var(--dsw-alias-state-business-primary, rgb(212, 175, 55))' } }, item.species || 'crawler'),
              h('span', { className: 'stet-hasse-chip' }, String(item.finding_kind || 'finding').replace(/_/g, ' ')),
              item.anchor_excerpt ? h('span', { style: { fontSize: '11.5px', opacity: 0.78 } }, renderCjk(React, `on “${shortLabel(item.anchor_excerpt, 48)}”`)) : null),
            h('div', { style: { whiteSpace: 'pre-wrap', lineHeight: 1.5 } }, renderCjk(React, item.summary || '')),
            h('div', { className: 'stet-v8-actions', style: { margin: 0 } },
              item.anchor_id && knownMapIds.has(item.anchor_id) ? h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                onClick: () => focusOnNode(item.anchor_id),
              }, 'Locate on Hasse') : null,
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnPrimary stet-v8-btnSm',
                'data-stet-inbox-promote': itemKey,
                disabled: !hasResolveId || Boolean(busyAction),
                onClick: () => { void resolveInbox(item, 'promote') },
              }, 'Promote'),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                title: 'Mark finding read and free its crawler inbox slot without canonizing or silencing',
                'data-stet-inbox-ack': itemKey,
                disabled: !hasResolveId || Boolean(busyAction),
                onClick: () => { void resolveInbox(item, 'acknowledge') },
              }, 'Ack'),
              h('button', {
                type: 'button',
                className: 'stet-v8-btn stet-v8-btnSm',
                'data-stet-inbox-dismiss': itemKey,
                disabled: !hasResolveId || Boolean(busyAction),
                onClick: () => { void resolveInbox(item, 'dismiss') },
              }, 'Dismiss')))
          }),

          remainingInboxCount > 0 ? h('div', { className: 'stet-hasse-showMoreRow' },
            h('button', {
              type: 'button',
              className: 'stet-v8-btn stet-v8-btnSm',
              'data-stet-inbox-show-more': '',
              onClick: () => setInboxVisibleCount((n) => n + INBOX_PAGE_SIZE),
            }, `Show more (${remainingInboxCount} remaining)`)) : null))
      : (model.chronologyFindings.length === 0
        ? h('div', { style: { fontSize: '12px', opacity: 0.7 } }, 'No cross-essay chronological shifts recorded yet.')
        : model.chronologyFindings.slice(0, 12).map((ch, idx) => h('div', {
          key: ch.arrow_id || idx,
          className: 'stet-hasse-signalCard',
          'data-stet-memome-shift-item': ch.arrow_id || String(idx),
        },
        h('div', { className: 'stet-hasse-chips' },
          h('span', {
            className: 'stet-hasse-chip',
            style: { color: ch.kind === 'contradiction' ? 'rgb(251, 113, 133)' : (ch.kind === 'supersession' ? 'rgb(192, 132, 252)' : 'rgb(122, 170, 255)') },
          }, ch.kind || ch.relation || 'shift'),
          h('button', {
            type: 'button',
            className: 'stet-hasse-chip stet-hasse-chipBtn',
            onClick: () => focusOnNode(ch.older_meme_id),
          }, shortLabel(ch.older_meme_label || ch.older_essay, 34)),
          h('span', { style: { opacity: 0.65 } }, '→'),
          h('button', {
            type: 'button',
            className: 'stet-hasse-chip stet-hasse-chipBtn',
            onClick: () => focusOnNode(ch.newer_meme_id),
          }, shortLabel(ch.newer_meme_label || ch.newer_essay, 34))),
        ch.rationale ? h('div', { style: { fontSize: '12px', opacity: 0.85, lineHeight: 1.45 } }, renderCjk(React, ch.rationale)) : null))),
    ) : null,
    )
  }
}
