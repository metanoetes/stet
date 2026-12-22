// Pure v8 Field, Authorship Provenance, Standing, and Genesis Census view model for the DSH head.
//
// v8 stores immutable content nodes, weighted arrows and a mutable live-projection scratchpad.
// This module turns daemon payloads (`field_state`, `census_state`, `diff_census`) into pure,
// cycle-safe structures for the UI: child branches, multi-parent merge pills, pruned stubs,
// associative backlink flairs, `stet.trace.v1` provenance badges, review-by-exception arrow
// buckets, and Genesis Census tier progress. It has no DOM, network or React dependency.

export const ARROW_ROLES = Object.freeze([
  'causal', 'structural', 'compilation', 'associative', 'preference',
])

export const CAUSAL_PARENT_TYPES = Object.freeze(['replies_to', 'forks_from', 'merges'])

export const ASSOCIATIVE_FLAIR_TYPES = Object.freeze([
  'tagged_with', 'aliases', 'supports', 'contradicts', 'synthesizes', 'abstracts',
  'supersedes', 'prefers', 'rejects',
])

export const NODE_VISIBILITIES = Object.freeze(['vault_only', 'staged', 'public'])

export const CENSUS_TIERS = Object.freeze([
  Object.freeze({
    tier: 1,
    label: 'Tier 1: Calibration & Taste',
    shortLabel: 'Tier 1',
    defaultVisibility: 'staged',
  }),
  Object.freeze({
    tier: 2,
    label: 'Tier 2: Foundations & Tensions',
    shortLabel: 'Tier 2',
    defaultVisibility: 'staged',
  }),
  Object.freeze({
    tier: 3,
    label: 'Tier 3: Inner Chamber [vault_only]',
    shortLabel: 'Tier 3 · vault_only',
    defaultVisibility: 'vault_only',
  }),
])

function parseJsonRecord(raw, fallbackObj) {
  if (typeof raw === 'string' && raw.length > 0) {
    try {
      const value = JSON.parse(raw)
      return value && typeof value === 'object' && !Array.isArray(value) ? value : {}
    } catch {
      return {}
    }
  }
  if (fallbackObj && typeof fallbackObj === 'object' && !Array.isArray(fallbackObj)) {
    return fallbackObj
  }
  return {}
}

export function parseNodeMeta(node) {
  if (!node || typeof node !== 'object') return {}
  return parseJsonRecord(node.meta_json, node.meta)
}

export function parseLocalNodeMeta(node) {
  if (!node || typeof node !== 'object') return {}
  return parseJsonRecord(node.local_meta_json, node.local_meta)
}

export function parseArrowMeta(arrow) {
  if (!arrow || typeof arrow !== 'object') return {}
  return parseJsonRecord(arrow.meta_json, arrow.meta)
}

/**
 * Extract authorship provenance tier (`signed` vs `traced` under `stet.trace.v1`) from a node.
 */
export function parseTraceProvenance(node) {
  const meta = parseNodeMeta(node)
  const trace = meta && typeof meta.trace === 'object' && meta.trace !== null && !Array.isArray(meta.trace)
    ? meta.trace
    : null
  if (!trace || trace.schema !== 'stet.trace.v1') {
    return { tier: 'signed' }
  }
  const toFinite = (value, fallback = 0) => {
    const num = Number(value)
    return Number.isFinite(num) ? num : fallback
  }
  const rawHash = trace.trace_root_hash ?? trace.traceRootHash
  return {
    tier: 'traced',
    editSpanMs: Math.max(0, toFinite(trace.edit_span_ms ?? trace.editSpanMs, 0)),
    burstCount: Math.max(0, Math.trunc(toFinite(trace.burst_count ?? trace.burstCount, 0))),
    revisionCount: Math.max(0, Math.trunc(toFinite(trace.revision_count ?? trace.revisionCount, 0))),
    pasteRatio: Math.min(1, Math.max(0, toFinite(trace.paste_ratio ?? trace.pasteRatio, 0))),
    traceRootHash: typeof rawHash === 'string' ? rawHash : '',
  }
}

/**
 * Partition arrows by standing (`canon`, `proposed`, `pruned`) for review-by-exception.
 */
export function groupArrowsByStanding(arrows) {
  const canon = []
  const proposed = []
  const pruned = []
  const list = Array.isArray(arrows) ? arrows : []
  for (const arrow of list) {
    if (!arrow || typeof arrow !== 'object' || Array.isArray(arrow)) continue
    const rawStanding = typeof arrow.standing === 'string' && arrow.standing
      ? arrow.standing
      : (typeof arrow.status === 'string' && arrow.status ? arrow.status : 'canon')
    const standing = rawStanding.toLowerCase()
    if (standing === 'proposed') {
      proposed.push(arrow)
    } else if (standing === 'pruned' || standing === 'revoked') {
      pruned.push(arrow)
    } else {
      canon.push(arrow)
    }
  }
  return { canon, proposed, pruned }
}

function normalizeTierNumber(rawTier, index = 0) {
  if (typeof rawTier === 'number' && Number.isFinite(rawTier)) {
    const clamped = Math.trunc(rawTier)
    if (clamped >= 1 && clamped <= 3) return clamped
  }
  if (typeof rawTier === 'string') {
    const match = /(\d)/.exec(rawTier)
    if (match) {
      const parsed = Number(match[1])
      if (parsed >= 1 && parsed <= 3) return parsed
    }
  }
  if (index < 10) return 1
  if (index < 20) return 2
  return 3
}

/**
 * Normalize `census_state` into a predictable list of prompts, starter options, votes, and answers.
 */
export function normalizeCensusState(censusState) {
  if (!censusState || typeof censusState !== 'object' || Array.isArray(censusState)) {
    return {
      seeded: false,
      manifestId: null,
      title: 'Genesis Census v1',
      prompts: [],
    }
  }

  const rawPrompts = Array.isArray(censusState.prompts) ? censusState.prompts : []
  const topAnswers = Array.isArray(censusState.answers) ? censusState.answers : []
  const topVotes = Array.isArray(censusState.votes) ? censusState.votes : []
  const answeredIdSet = new Set(
    Array.isArray(censusState.answered_prompt_ids)
      ? censusState.answered_prompt_ids.filter((id) => typeof id === 'string')
      : [],
  )

  const answersByPrompt = new Map()
  for (const ans of topAnswers) {
    if (!ans || typeof ans !== 'object') continue
    const pid = ans.prompt_id ?? ans.target_id ?? ans.parent_id
    if (typeof pid !== 'string' || !pid) continue
    const bucket = answersByPrompt.get(pid)
    if (bucket) bucket.push(ans)
    else answersByPrompt.set(pid, [ans])
  }

  const votesByPrompt = new Map()
  const votesByOption = new Map()
  for (const vote of topVotes) {
    if (!vote || typeof vote !== 'object') continue
    const pid = vote.prompt_id
    const oid = vote.target_option_id ?? vote.option_id ?? vote.target_id
    const pref = vote.preference ?? vote.type ?? null
    if (typeof pid === 'string' && pid) {
      const bucket = votesByPrompt.get(pid)
      if (bucket) bucket.push(vote)
      else votesByPrompt.set(pid, [vote])
    }
    if (typeof oid === 'string' && oid && typeof pref === 'string') {
      votesByOption.set(oid, pref)
    }
  }

  const prompts = rawPrompts
    .map((raw, index) => {
      if (!raw || typeof raw !== 'object') return null
      const nodeObj = raw.node && typeof raw.node === 'object' ? raw.node : raw
      const id = raw.prompt_id ?? raw.id ?? nodeObj.id
      if (typeof id !== 'string' || id.length === 0) return null
      const meta = parseNodeMeta(nodeObj)
      const tier = normalizeTierNumber(raw.tier ?? meta.tier ?? meta.census_tier, index)
      const content = String(raw.content ?? raw.text ?? raw.prompt ?? nodeObj.content ?? '').trim()
      const defaultVisibility = typeof (raw.default_visibility ?? meta.default_visibility) === 'string'
        ? (raw.default_visibility ?? meta.default_visibility)
        : (tier === 3 ? 'vault_only' : 'staged')

      const rawOptions = Array.isArray(raw.options)
        ? raw.options
        : (Array.isArray(raw.starter_options)
          ? raw.starter_options
          : (Array.isArray(raw.choices) ? raw.choices : []))

      const promptVotes = [
        ...(Array.isArray(raw.votes) ? raw.votes : []),
        ...(votesByPrompt.get(id) || []),
      ]
      if (raw.user_vote && typeof raw.user_vote === 'object') {
        promptVotes.push(raw.user_vote)
      }

      const localOptionVotes = new Map(votesByOption)
      for (const vote of promptVotes) {
        if (!vote || typeof vote !== 'object') continue
        const oid = vote.target_option_id ?? vote.option_id ?? vote.target_id
        const pref = vote.preference ?? vote.type
        if (typeof oid === 'string' && typeof pref === 'string') {
          localOptionVotes.set(oid, pref)
        }
      }

      const options = rawOptions
        .map((opt, optIdx) => {
          if (typeof opt === 'string') {
            const optId = `${id}:opt:${optIdx}`
            return { id: optId, content: opt, preference: localOptionVotes.get(optId) || null }
          }
          if (!opt || typeof opt !== 'object') return null
          const optId = opt.option_id ?? opt.target_option_id ?? opt.id ?? opt.node_id
          if (typeof optId !== 'string' || optId.length === 0) return null
          const optContent = String(opt.content ?? opt.text ?? opt.label ?? '').trim()
          const pref = opt.preference ?? opt.vote ?? opt.user_preference ?? localOptionVotes.get(optId) ?? null
          return {
            id: optId,
            content: optContent,
            preference: typeof pref === 'string' ? pref : null,
          }
        })
        .filter(Boolean)

      const rawAnswers = [
        ...(Array.isArray(raw.answers) ? raw.answers : []),
        ...(Array.isArray(raw.responses) ? raw.responses : []),
        ...(answersByPrompt.get(id) || []),
      ]
      if (raw.latest_answer && typeof raw.latest_answer === 'object') rawAnswers.push(raw.latest_answer)
      if (raw.answer && typeof raw.answer === 'object') rawAnswers.push(raw.answer)
      if (typeof raw.answer === 'string' && raw.answer.trim()) {
        rawAnswers.push({ id: `${id}:answer`, mode: 'state', content: raw.answer.trim(), visibility: defaultVisibility })
      }

      const seenAns = new Set()
      const answers = []
      for (const ans of rawAnswers) {
        if (!ans || typeof ans !== 'object') continue
        const ansId = String(ans.id ?? ans.node_id ?? `${id}:ans:${answers.length}`)
        if (seenAns.has(ansId)) continue
        seenAns.add(ansId)
        const ansMeta = parseNodeMeta(ans)
        answers.push({
          id: ansId,
          mode: ans.mode ?? ansMeta.census_mode ?? (ans.arrow_type === 'forks_from' ? 'fork' : 'state'),
          content: String(ans.content ?? ans.text ?? '').trim(),
          visibility: ans.visibility ?? defaultVisibility,
          created_at: Number(ans.created_at) || 0,
        })
      }

      const hasOptionVote = options.some((opt) => opt.preference === 'prefers' || opt.preference === 'rejects')
      const answered = Boolean(
        raw.answered === true
          || answeredIdSet.has(id)
          || answers.length > 0
          || promptVotes.length > 0
          || hasOptionVote,
      )

      return {
        id,
        index: index + 1,
        tier,
        content,
        defaultVisibility,
        options,
        answers,
        votes: promptVotes,
        answered,
      }
    })
    .filter(Boolean)

  const seeded = Boolean(
    censusState.seeded === true
      || (censusState.seeded !== false && (prompts.length > 0 || censusState.manifest_id || censusState.manifest)),
  )
  const manifestObj = censusState.manifest && typeof censusState.manifest === 'object' ? censusState.manifest : null

  return {
    seeded,
    manifestId: typeof censusState.manifest_id === 'string'
      ? censusState.manifest_id
      : (typeof manifestObj?.id === 'string' ? manifestObj.id : null),
    title: typeof censusState.title === 'string'
      ? censusState.title
      : (typeof manifestObj?.title === 'string' ? manifestObj.title : 'Genesis Census v1'),
    prompts,
  }
}

/**
 * Compute per-tier answered counts, overall completion percentage, and tier summaries.
 */
export function summarizeCensusProgress(censusState) {
  const normalized = normalizeCensusState(censusState)
  const bucketMap = new Map(
    CENSUS_TIERS.map((spec) => [
      spec.tier,
      {
        tier: spec.tier,
        label: spec.label,
        shortLabel: spec.shortLabel,
        defaultVisibility: spec.defaultVisibility,
        total: 0,
        answered: 0,
        completionPercent: 0,
      },
    ]),
  )

  for (const prompt of normalized.prompts) {
    const bucket = bucketMap.get(prompt.tier) || bucketMap.get(1)
    bucket.total += 1
    if (prompt.answered) bucket.answered += 1
  }

  // Also honor pre-aggregated tier counts if daemon returned summary-only tiers without prompt rows.
  if (normalized.prompts.length === 0 && censusState && typeof censusState === 'object') {
    const rawTiers = censusState.tiers ?? censusState.by_tier
    if (Array.isArray(rawTiers)) {
      for (const entry of rawTiers) {
        if (!entry || typeof entry !== 'object') continue
        const t = normalizeTierNumber(entry.tier, 0)
        const bucket = bucketMap.get(t)
        if (bucket) {
          bucket.total = Math.max(0, Number(entry.total ?? entry.prompt_count) || 0)
          bucket.answered = Math.min(bucket.total, Math.max(0, Number(entry.answered ?? entry.answered_count) || 0))
        }
      }
    }
  }

  let totalPrompts = 0
  let answeredCount = 0
  const byTier = {}
  const tiers = []

  for (const spec of CENSUS_TIERS) {
    const bucket = bucketMap.get(spec.tier)
    bucket.completionPercent = bucket.total > 0 ? Math.round((bucket.answered / bucket.total) * 100) : 0
    totalPrompts += bucket.total
    answeredCount += bucket.answered
    byTier[spec.tier] = bucket
    tiers.push(bucket)
  }

  const completionPercent = totalPrompts > 0 ? Math.round((answeredCount / totalPrompts) * 100) : 0

  return {
    seeded: normalized.seeded,
    totalPrompts,
    answeredCount,
    completionPercent,
    byTier,
    tiers,
  }
}

/**
 * Normalize a `diff_census` response into predictable lists for UI display.
 */
export function normalizeCensusDiff(diff) {
  if (!diff || typeof diff !== 'object' || Array.isArray(diff)) {
    return {
      peerPubkey: null,
      sharedPromptCount: 0,
      sharedPrompts: [],
      agreements: [],
      divergences: [],
      synthesisOpportunities: [],
    }
  }
  const toList = (val) => (Array.isArray(val) ? val : [])
  const sharedPrompts = toList(diff.shared_prompts)
  const sharedPromptCount = typeof diff.shared_prompts === 'number'
    ? diff.shared_prompts
    : (typeof diff.shared_prompt_count === 'number' ? diff.shared_prompt_count : sharedPrompts.length)

  return {
    peerPubkey: typeof (diff.peer_pubkey ?? diff.peer_author) === 'string'
      ? (diff.peer_pubkey ?? diff.peer_author)
      : null,
    sharedPromptCount,
    sharedPrompts,
    agreements: toList(diff.agreements),
    divergences: toList(diff.productive_divergences ?? diff.divergences ?? diff.contradictions),
    synthesisOpportunities: toList(diff.synthesis_opportunities ?? diff.syntheses ?? diff.complementary),
  }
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
  return {
    author_pubkey: typeof value.author_pubkey === 'string' ? value.author_pubkey : null,
    schema_version: Number.isFinite(Number(value.schema_version)) ? Number(value.schema_version) : 8,
    nodes,
    arrows,
    live_projections: live,
  }
}

export function nodeUiState(node) {
  const localMeta = parseLocalNodeMeta(node)
  if (typeof localMeta.ui_state === 'string') return localMeta.ui_state
  const meta = parseNodeMeta(node)
  return typeof meta.ui_state === 'string' ? meta.ui_state : null
}

export function isPrunedNode(node, arrows) {
  if (!node || typeof node.id !== 'string') return false
  if (node.standing === 'pruned') return true
  const localMeta = parseLocalNodeMeta(node)
  if (localMeta.standing === 'pruned') return true
  if (nodeUiState(node) === 'pruned') return true
  return (Array.isArray(arrows) ? arrows : []).some((arrow) =>
    arrow.role === 'causal' && arrow.type === 'replies_to'
      && arrow.source_id === node.id && (arrow.status === 'pruned' || arrow.standing === 'pruned'))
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
    const standing = arrow.standing ?? arrow.status
    if (arrow.role === 'associative' && standing !== 'pruned' && standing !== 'revoked' && (arrow.weight ?? 0) >= 0) {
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
