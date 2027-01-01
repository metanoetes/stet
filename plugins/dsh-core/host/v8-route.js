// v8 Field route (`/api/stet-v8`) — the local human/UI boundary to the shared stet-vaultd.
//
// This is the only vault route registered when the plugin runs in its v8 mode (`v8Field: true`):
// the legacy `/api/stet` v7 sidecar is not started, so one SQLCipher file has exactly one
// writer. The browser receives only JSON through the DSH-authenticated route; it never sees
// SQLCipher, the vault key, or an arbitrary daemon method. The daemon, not this Node module,
// enforces visibility.

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createConnection } from 'node:net'
import { dirname, join, resolve } from 'node:path'

import { daemonCommandCandidates, resolveDaemonCommand } from './binary-resolver.js'
import { createStetHandler, DEFAULT_MAX_BODY_BYTES } from './http-utils.js'
import { resolveVaultSettings } from './vault.js'

export const STET_V8_API_PATH = '/api/stet-v8'

// Local human UI methods, a closed allowlist. `field_state` is deliberately absent from the MCP
// allowlist because the local UI may see its own vault_only rows; agent-facing reads don't call
// this route at all. The four `*_document` / `*_live_projection` writes are the v8 composer's
// path (document → live draft → settle); minting canon content stays a local human action, so
// they are never offered to stet-mcp either. `export_recovery_phrase`, `shutdown` and every §10.2
// tool stay off this list on purpose.
export const STET_V8_METHODS = Object.freeze([
  'health',
  'field_state',
  'burst_graph',
  'search_field',
  'walk_arrows',
  'get_node_subgraph',
  'get_nodes_by_ids',
  'get_session_turns',
  'get_topic_brief',
  'propose_arrow',
  'preview_settle_edition',
  'approve_public_promotion',
  'compile_ontology',
  'active_embedding_space',
  'create_document',
  'upsert_live_projection',
  'settle_live_projections',
  'delete_live_projection',
  'save_essay_draft',
  'load_essay_automerge',
  'cite_external_source',
  'settle_edition',
  'mint_quote_span',
  'stage_prompt_trace',
  'ingest_trace',
  'ingest_v8_pulse',
  'set_visibility',
  'update_local_meta',
  'create_arrow',
  'attest_arrow',
  'vote_arrow',
  'resolve_margin_card',
  'export_jsonl',
  'import_jsonl',
  'import_peer_jsonl',
  'list_peer_slices',
  'ensure_meme',
  'set_active_composition',
  'composition_sync',
  'active_profile',
  'set_active_profile',
  'get_model_posture_policies',
  'set_model_posture_policy',
  'delete_model_posture_policy',
  'get_model_routing',
  'set_model_routing',
  'list_available_models',
  'compile_meme_graph',
  'reanalyze_taste',
  'add_taste_rule',
  'set_taste_rule_active',
  'get_taste_profile',
  'get_cognitive_profile',
  'compute_superposition',
  'replay_node_lineage',
  'get_recent_friction_events',
  'set_memome_flag',
  'clear_memome_flag',
  'list_memome_flags',
  'get_subconscious_inbox',
  'resolve_inbox_item',
  'get_memome_strands',
  'get_meme_web',
  'get_chronology_findings',
  'promote_motifs',
  'align_memes',
  'set_off_the_record',
  'shred_scratchpad',
])

const HOST_METHOD_ALIASES = Object.freeze({
  importDshTurn: 'import_dsh_turn',
})

const READ_ONLY_V8_METHODS = new Set([
  'ping',
  'health',
  'field_state',
  'burst_graph',
  'search_field',
  'walk_arrows',
  'get_node_subgraph',
  'get_nodes_by_ids',
  'get_session_turns',
  'get_topic_brief',
  'composition_sync',
  'active_profile',
  'activeProfile',
  'get_model_posture_policies',
  'getModelPosturePolicies',
  'get_model_routing',
  'getModelRouting',
  'list_available_models',
  'get_taste_profile',
  'get_cognitive_profile',
  'compute_superposition',
  'list_peer_slices',
  'list_memome_flags',
  'get_subconscious_inbox',
  'get_meme_web',
  'get_chronology_findings',
  'get_memome_strands',
  'list_top_memes',
  'list_compositions_summary',
  'replay_node_lineage',
  'get_recent_friction_events',
  'load_essay_automerge',
  'export_jsonl',
  'list_unembedded_nodes',
  'preview_settle_edition',
  'active_embedding_space',
])

function parseJsonObjectSafe(raw) {
  if (raw && typeof raw === 'object' && !Array.isArray(raw)) return raw
  if (typeof raw !== 'string' || !raw) return {}
  try {
    const parsed = JSON.parse(raw)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {}
  } catch {
    return {}
  }
}

function isPaletteEssayRoot(node) {
  if (!node || typeof node !== 'object' || typeof node.id !== 'string' || node.parent_id) return false
  if (node.kind === 'motif') return true
  const local = parseJsonObjectSafe(node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta)
  if (local.essay === true) return true
  if (local.essay === false) return false
  const meta = parseJsonObjectSafe(node.meta_json)
  return meta.essay === true
}

function isVaultOnlyOrPrivateNode(node) {
  if (!node || typeof node !== 'object') return false
  if (node.visibility === 'vault_only') return true
  const local = parseJsonObjectSafe(node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta)
  if (local.off_the_record === true || local.shredded === true) return true
  const meta = parseJsonObjectSafe(node.meta_json)
  return meta.off_the_record === true || meta.shredded === true
}

/**
 * Host-side fallback projection for `field_state({ scope: 'palette', active_doc_id })` when
 * talking to an older `stet-vaultd` binary that ignores `params.scope` and returns the full
 * vault graph. Preserves every essay root, live projection doc, `#meme` hub, active essay child
 * node, fail-closed `vault_only` closure touching kept essays, and all connecting arrows.
 */
export function projectPaletteFieldState(raw, activeDocId = null) {
  if (!isRecord(raw) || !Array.isArray(raw.nodes) || raw.scoped === 'palette') {
    return raw
  }
  const nodes = raw.nodes
  const arrows = Array.isArray(raw.arrows) ? raw.arrows : []
  const liveProjections = Array.isArray(raw.live_projections) ? raw.live_projections : []
  const marginCards = Array.isArray(raw.margin_cards) ? raw.margin_cards : []
  const normalizedActiveId = typeof activeDocId === 'string' && activeDocId.trim()
    ? activeDocId.trim()
    : null

  const nodesById = new Map()
  const seedIds = new Set()
  const essayIds = new Set()
  for (const node of nodes) {
    if (!node || typeof node.id !== 'string') continue
    nodesById.set(node.id, node)
    if (isPaletteEssayRoot(node)) {
      essayIds.add(node.id)
      seedIds.add(node.id)
    } else if (node.kind === 'meme') {
      seedIds.add(node.id)
    }
  }
  for (const lp of liveProjections) {
    if (lp && typeof lp.doc_id === 'string' && nodesById.has(lp.doc_id)) {
      seedIds.add(lp.doc_id)
    }
  }
  for (const card of marginCards) {
    if (card && typeof card.node_id === 'string' && nodesById.has(card.node_id)) {
      seedIds.add(card.node_id)
    }
  }
  if (normalizedActiveId && nodesById.has(normalizedActiveId)) {
    seedIds.add(normalizedActiveId)
  }

  // Include child nodes of the active essay (or snapshots/glosses of essays when no active doc is pinned).
  for (const node of nodes) {
    if (!node || typeof node.id !== 'string' || !node.parent_id) continue
    if (normalizedActiveId && node.parent_id === normalizedActiveId) {
      seedIds.add(node.id)
    } else if (
      !normalizedActiveId
      && essayIds.has(node.parent_id)
      && (node.kind === 'snapshot' || node.kind === 'trace_gloss')
    ) {
      seedIds.add(node.id)
    }
  }

  // Preserve fail-closed `vault_only` / `off_the_record` / `shredded` causal+structural closure
  // for any kept node so `buildVaultOnlyIdSet` on the projected state matches full `field_state`.
  const causalAdj = new Map()
  const addLink = (u, v) => {
    let list = causalAdj.get(u)
    if (!list) { list = []; causalAdj.set(u, list) }
    list.push(v)
  }
  for (const node of nodes) {
    if (node && typeof node.id === 'string' && typeof node.parent_id === 'string' && node.parent_id) {
      addLink(node.parent_id, node.id)
      addLink(node.id, node.parent_id)
    }
  }
  for (const arrow of arrows) {
    if (!arrow || (arrow.role !== 'causal' && arrow.role !== 'structural')) continue
    if (typeof arrow.source_id === 'string' && typeof arrow.target_id === 'string') {
      addLink(arrow.source_id, arrow.target_id)
      addLink(arrow.target_id, arrow.source_id)
    }
  }
  const privQueue = []
  const privVisited = new Set()
  for (const node of nodes) {
    if (node && typeof node.id === 'string' && isVaultOnlyOrPrivateNode(node)) {
      privVisited.add(node.id)
      privQueue.push(node.id)
    }
  }
  for (let i = 0; i < privQueue.length; i += 1) {
    const cur = privQueue[i]
    const neighbors = causalAdj.get(cur)
    if (!neighbors) continue
    for (const next of neighbors) {
      if (!privVisited.has(next)) {
        privVisited.add(next)
        privQueue.push(next)
      }
    }
  }
  for (const id of privVisited) {
    if (nodesById.has(id)) seedIds.add(id)
  }

  const keptNodes = nodes.filter((node) => node && seedIds.has(node.id))
  const keptArrows = arrows.filter(
    (arrow) => arrow && seedIds.has(arrow.source_id) && seedIds.has(arrow.target_id),
  )

  return {
    ...raw,
    nodes: keptNodes,
    arrows: keptArrows,
    attestations: [],
    scoped: 'palette',
  }
}

function isConsoleTurnNode(node) {
  if (!node || typeof node !== 'object') return false
  if (node.kind === 'turn_user' || node.kind === 'turn_assistant') return true
  const local = parseJsonObjectSafe(node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta)
  if (local.board === 'dsh') return true
  const meta = parseJsonObjectSafe(node.meta_json)
  return meta.board === 'dsh'
}

function isConsoleBurstNode(node) {
  if (!node || typeof node !== 'object' || node.kind !== 'snapshot') return false
  const meta = parseJsonObjectSafe(node.meta_json)
  if (meta.snapshot_role === 'l2_burst' || meta.burst) return true
  const local = parseJsonObjectSafe(node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta)
  return local.board === 'burst'
}

/**
 * Host-side fallback projection for `field_state({ scope: 'console', ... })` when talking to an
 * older `stet-vaultd` binary that ignores `scope: 'console'` and returns the full vault.
 * Strips bulk turns/bursts (unless requested) and bounds nodes/arrows before sending JSON over
 * HTTP to the WebView so opening `Field & Arrows` never freezes or OOMs on large vaults.
 */
export function projectConsoleFieldState(raw, params = {}) {
  if (!isRecord(raw) || !Array.isArray(raw.nodes) || raw.scoped === 'console') {
    return raw
  }
  const includeDshTurns = Boolean(params?.include_dsh_turns)
  const includeBursts = Boolean(params?.include_bursts)
  const rawNodeLimit = Number(params?.node_limit)
  const rawArrowLimit = Number(params?.arrow_limit)
  const nodeLimit = Number.isFinite(rawNodeLimit) && rawNodeLimit > 0
    ? Math.min(2000, Math.max(1, Math.floor(rawNodeLimit)))
    : 400
  const arrowLimit = Number.isFinite(rawArrowLimit) && rawArrowLimit > 0
    ? Math.min(2000, Math.max(1, Math.floor(rawArrowLimit)))
    : 600

  const allNodes = raw.nodes.filter((n) => n && typeof n.id === 'string')
  const allArrows = Array.isArray(raw.arrows)
    ? raw.arrows.filter((a) => a && typeof a.id === 'string' && typeof a.source_id === 'string' && typeof a.target_id === 'string')
    : []
  const liveDocIds = new Set(
    (Array.isArray(raw.live_projections) ? raw.live_projections : [])
      .map((lp) => lp?.doc_id)
      .filter((id) => typeof id === 'string'),
  )
  const cardNodeIds = new Set(
    (Array.isArray(raw.margin_cards) ? raw.margin_cards : [])
      .filter((c) => c && (c.status || 'proposed') === 'proposed')
      .map((c) => c.node_id)
      .filter((id) => typeof id === 'string'),
  )

  let dshTurnCount = 0
  let burstCount = 0
  const allowedNodes = []
  const allowedById = new Map()
  for (const node of allNodes) {
    if (isConsoleTurnNode(node)) {
      dshTurnCount += 1
      if (!includeDshTurns) continue
    } else if (isConsoleBurstNode(node)) {
      burstCount += 1
      if (!includeBursts) continue
    }
    allowedNodes.push(node)
    allowedById.set(node.id, node)
  }

  const totalMatchingNodes = allowedNodes.length
  const nodePriority = (node) => {
    if (liveDocIds.has(node.id) || cardNodeIds.has(node.id)) return 0
    const local = parseJsonObjectSafe(node.local_meta_json !== undefined ? node.local_meta_json : node.local_meta)
    const meta = parseJsonObjectSafe(node.meta_json)
    if (local.census_code || meta.census_code) return 1
    if (!node.parent_id && (node.kind === 'motif' || local.essay === true || meta.essay === true)) return 2
    if (!node.parent_id && node.kind !== 'meme' && node.kind !== 'trace_gloss' && node.kind !== 'tool_run') return 3
    if (node.parent_id && node.kind === 'block') return 4
    if (node.kind === 'meme') return 5
    return 6
  }

  const ranked = allowedNodes.slice().sort((a, b) =>
    nodePriority(a) - nodePriority(b)
    || (Number(b.created_at) || 0) - (Number(a.created_at) || 0)
    || String(b.id).localeCompare(String(a.id)),
  )
  const keptById = new Map()
  for (const node of ranked.slice(0, nodeLimit)) {
    keptById.set(node.id, node)
  }

  // Hydrate missing direct parents (up to +128) so kept children stay connected
  const parentQueue = [...keptById.values()]
    .map((n) => n.parent_id)
    .filter((pid) => typeof pid === 'string' && pid && !keptById.has(pid))
  let extraParents = 0
  while (parentQueue.length > 0 && extraParents < 128) {
    const pid = parentQueue.pop()
    if (keptById.has(pid)) continue
    const parent = allowedById.get(pid)
    if (!parent) continue
    keptById.set(parent.id, parent)
    extraParents += 1
    if (parent.parent_id && !keptById.has(parent.parent_id)) parentQueue.push(parent.parent_id)
  }

  // Hydrate endpoints of top proposed arrows (up to +128)
  const proposedArrows = allArrows
    .filter((a) => a.status === 'proposed' && !a.valid_until && allowedById.has(a.source_id) && allowedById.has(a.target_id))
    .sort((a, b) => (Number(b.created_at) || 0) - (Number(a.created_at) || 0) || String(b.id).localeCompare(String(a.id)))
    .slice(0, Math.min(arrowLimit, 128))
  let extraEndpoints = 0
  for (const arrow of proposedArrows) {
    for (const eid of [arrow.source_id, arrow.target_id]) {
      if (!keptById.has(eid) && extraEndpoints < 128) {
        const ep = allowedById.get(eid)
        if (ep) {
          keptById.set(ep.id, ep)
          extraEndpoints += 1
        }
      }
    }
  }

  const matchingArrows = allArrows.filter((a) => keptById.has(a.source_id) && keptById.has(a.target_id))
  const totalMatchingArrows = matchingArrows.length
  const rankedArrows = matchingArrows.slice().sort((a, b) =>
    Number(b.status === 'proposed') - Number(a.status === 'proposed')
    || (Number(b.created_at) || 0) - (Number(a.created_at) || 0)
    || String(b.id).localeCompare(String(a.id)),
  )
  const truncatedArrows = totalMatchingArrows > arrowLimit
  const keptArrows = (truncatedArrows ? rankedArrows.slice(0, arrowLimit) : rankedArrows)
    .sort((a, b) => (Number(a.created_at) || 0) - (Number(b.created_at) || 0) || String(a.id).localeCompare(String(b.id)))
  const keptNodes = [...keptById.values()]
    .sort((a, b) => (Number(a.created_at) || 0) - (Number(b.created_at) || 0) || String(a.id).localeCompare(String(b.id)))

  return {
    ...raw,
    nodes: keptNodes,
    arrows: keptArrows,
    attestations: [],
    scoped: 'console',
    counts: {
      dsh_turn_count: dshTurnCount,
      burst_count: burstCount,
      total_matching_nodes: totalMatchingNodes,
      total_matching_arrows: totalMatchingArrows,
      truncated_nodes: totalMatchingNodes > keptNodes.length,
      truncated_arrows: truncatedArrows,
    },
  }
}

const METHOD_SET = new Set(STET_V8_METHODS)
const VALID_ENV_VAR_RE = /^[A-Z_][A-Z0-9_]*$/
const BLOCKED_STET_ENV_VARS = new Set([
  'STET_VAULT_KEY_HEX',
  'STET_VAULT_KEY_FILE',
  'STET_VAULT_DB',
  'STET_IPC_SOCKET',
])

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function validateModelRoutingParams(params) {
  if (!isRecord(params)) return
  for (const [slotName, slot] of Object.entries(params)) {
    if (!isRecord(slot)) continue
    if (!Object.prototype.hasOwnProperty.call(slot, 'api_key_env')) continue
    const raw = slot.api_key_env
    if (raw === undefined || raw === null) continue
    if (typeof raw !== 'string') {
      throw Object.assign(
        new Error(`${slotName}.api_key_env must be a valid uppercase POSIX environment variable identifier.`),
        { code: 'invalid_params' },
      )
    }
    const trimmed = raw.trim()
    if (trimmed.length === 0) continue
    if (trimmed.length > 128 || !VALID_ENV_VAR_RE.test(trimmed) || BLOCKED_STET_ENV_VARS.has(trimmed)) {
      throw Object.assign(
        new Error(
          `${slotName}.api_key_env must be a valid uppercase POSIX environment variable identifier and cannot reference Stet internal variables.`,
        ),
        { code: 'invalid_params' },
      )
    }
  }
}

function errorEnvelope(code, message) {
  return { ok: false, error: { code, message } }
}

export function createV8ApiHandler({ request, logger = console }) {
  if (typeof request !== 'function') throw new TypeError('createV8ApiHandler requires a request function')
  return async function call(method, params) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A v8 Field method name is required.')
    }
    if (!METHOD_SET.has(method)) {
      return errorEnvelope('unknown_method', `Unknown v8 Field method: ${method}`)
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    try {
      const value = await request(method, normalized)
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (isRecord(error) && typeof error.code === 'string' && typeof error.message === 'string') {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet-v8] request failed:', error)
      return errorEnvelope('internal', 'The v8 Field host could not complete that request.')
    }
  }
}

export function createV8HostCaller({ request, logger = console }) {
  if (typeof request !== 'function') throw new TypeError('createV8HostCaller requires a request function')
  return async function hostCall(method, params) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A v8 Field host method name is required.')
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    const rpcMethod = HOST_METHOD_ALIASES[method] || method
    try {
      const value = await request(rpcMethod, normalized)
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (isRecord(error) && typeof error.code === 'string' && typeof error.message === 'string') {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet-v8] host request failed:', error)
      return errorEnvelope('internal', 'The v8 Field host could not complete that request.')
    }
  }
}

class V8SocketClient {
  constructor({ socketPath, spawnDaemon, logger = console, timeoutMs = 30000 }) {
    this.socketPath = socketPath
    this.spawnDaemon = spawnDaemon
    this.logger = logger
    this.timeoutMs = timeoutMs
    this.socket = null
    this.chunks = []
    this.nextId = 1
    this.pending = new Map()
    this.disposed = false
    this.connecting = null
  }

  #connect() {
    if (this.socket !== null) return Promise.resolve(this.socket)
    if (this.connecting !== null) return this.connecting
    this.connecting = new Promise((resolvePromise, rejectPromise) => {
      const socket = createConnection(this.socketPath)
      let settled = false
      const fail = (error) => {
        if (settled) return
        settled = true
        this.connecting = null
        try { socket.destroy() } catch { /* ignore */ }
        rejectPromise(error instanceof Error ? error : new Error(String(error)))
      }
      socket.once('connect', () => {
        if (settled) return
        settled = true
        this.connecting = null
        if (this.disposed) {
          try { socket.destroy() } catch { /* ignore */ }
          rejectPromise(Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' }))
          return
        }
        this.socket = socket
        socket.on('data', (chunk) => this.#onData(chunk))
        socket.on('close', () => this.#onClose())
        socket.on('error', (error) => this.logger?.warn?.('[stet-v8] daemon socket:', error.message))
        resolvePromise(socket)
      })
      socket.once('error', fail)
    })
    return this.connecting
  }

  #onData(chunk) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    let offset = 0
    while (offset < buf.length) {
      const nl = buf.indexOf(0x0a, offset)
      if (nl === -1) {
        this.chunks.push(offset === 0 ? buf : buf.subarray(offset))
        break
      }
      const tail = buf.subarray(offset, nl)
      let line
      if (this.chunks.length === 0) {
        line = tail.toString('utf8')
      } else {
        if (tail.length > 0) this.chunks.push(tail)
        line = Buffer.concat(this.chunks).toString('utf8')
        this.chunks = []
      }
      offset = nl + 1
      this.#handleLine(line)
    }
  }

  #handleLine(line) {
    if (!line.trim()) return
    let message
    try { message = JSON.parse(line) } catch (error) {
      this.logger?.warn?.('[stet-v8] invalid JSON from daemon:', error.message)
      return
    }
    const pending = this.pending.get(message.id)
    if (pending === undefined) return
    this.pending.delete(message.id)
    clearTimeout(pending.timer)
    if (message.ok === true) pending.resolve(message.value)
    else pending.reject(Object.assign(
      new Error(message.error?.message || 'stet-vaultd refused the request'),
      { code: message.error?.code || 'internal' },
    ))
  }

  #onClose() {
    this.socket = null
    this.chunks = []
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(Object.assign(new Error('stet-vaultd closed the connection'), { code: 'vault_unavailable' }))
    }
    this.pending.clear()
  }

  async request(method, params = {}) {
    if (this.disposed) throw Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' })
    try {
      return await this.#requestOnce(method, params)
    } catch (error) {
      if (this.disposed) throw Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' })
      if (!['ENOENT', 'ECONNREFUSED', 'ECONNRESET', 'vault_unavailable'].includes(error.code)) throw error
      if (typeof this.spawnDaemon === 'function') {
        await this.spawnDaemon()
        if (this.disposed) throw Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' })
        return this.#requestOnce(method, params)
      }
      throw Object.assign(new Error('stet-vaultd is not running'), { code: 'vault_unavailable' })
    }
  }

  async #requestOnce(method, params) {
    if (this.disposed) throw Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' })
    const socket = await this.#connect()
    if (this.disposed) throw Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' })
    const id = this.nextId++
    return await new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        rejectPromise(Object.assign(new Error('stet-vaultd request timed out'), { code: 'vault_timeout' }))
      }, this.timeoutMs)
      if (typeof timer.unref === 'function') timer.unref()
      this.pending.set(id, { resolve: resolvePromise, reject: rejectPromise, timer })
      socket.write(`${JSON.stringify({ id, method, params })}\n`, (error) => {
        if (error) {
          const pending = this.pending.get(id)
          if (pending !== undefined) {
            this.pending.delete(id)
            clearTimeout(pending.timer)
            rejectPromise(Object.assign(new Error(`stet-vaultd write failed: ${error.message}`), { code: 'vault_unavailable' }))
          }
        }
      })
    })
  }

  dispose() {
    this.disposed = true
    this.chunks = []
    for (const pending of this.pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(Object.assign(new Error('The v8 Field client is disposed.'), { code: 'vault_unavailable' }))
    }
    this.pending.clear()
    if (this.socket !== null) {
      const sock = this.socket
      this.socket = null
      try { sock.end() } catch { /* ignore */ }
      try { sock.destroy() } catch { /* ignore */ }
    }
  }
}

export function vaultdCandidates(options = {}) {
  return [
    ...new Set(
      daemonCommandCandidates(options)
        .filter((item) => item.args.length === 0)
        .map((item) => item.command),
    ),
  ]
}

export function resolveVaultdBinary(options = {}) {
  const exists = typeof options.existsSync === 'function' ? options.existsSync : existsSync
  for (const candidate of vaultdCandidates(options)) {
    if (exists(candidate)) return candidate
  }
  return null
}

function defaultSocketPath(settings, env) {
  if (typeof env.STET_IPC_SOCKET === 'string' && env.STET_IPC_SOCKET.length > 0) {
    return resolve(env.STET_IPC_SOCKET)
  }
  return join(dirname(settings.vaultPath), 'vault.sock')
}

/**
 * Build the authenticated v8 Field route. `request` is a test seam; without it the Host connects
 * to the shared stet-vaultd socket and starts the daemon (with the vault key passed only through
 * the child environment) if this Host is the first process to need it.
 */
export function createStetV8Route({
  webServer,
  config = {},
  env = process.env,
  profileDir,
  logger = console,
  request,
  compositionBridge = null,
  getCompositionBridge = null,
  ontologyCompiler = null,
  activeOrchestrator = null,
  getLlm = null,
  getAgentDefaultModel = null,
  onVaultActivity = null,
  onModelRoutingChanged = null,
  maxBodyBytes = DEFAULT_MAX_BODY_BYTES,
} = {}) {
  if (webServer === undefined || webServer === null || typeof webServer.register !== 'function') {
    throw new Error('createStetV8Route requires a DSH webServer service')
  }
  const settings = resolveVaultSettings({ config: config ?? {}, env, profileDir })
  const socketPath = config.ipcSocket ? resolve(String(config.ipcSocket)) : defaultSocketPath(settings, env)
  let spawned = null
  let spawnPromise = null
  let disposed = false

  const spawnDaemon = async () => {
    if (disposed) throw Object.assign(new Error('The v8 Field route is disposed.'), { code: 'vault_unavailable' })
    if (spawnPromise !== null) return spawnPromise
    const resolved = resolveDaemonCommand({ config, env })
    if (resolved === null) throw Object.assign(new Error('stet-vaultd binary was not found'), { code: 'vault_unavailable' })
    spawnPromise = (async () => {
      if (disposed) throw Object.assign(new Error('The v8 Field route is disposed.'), { code: 'vault_unavailable' })
      const childEnv = {
        ...env,
        STET_VAULT_DB: settings.vaultPath,
        STET_IPC_SOCKET: socketPath,
      }
      if (settings.keyPath) {
        childEnv.STET_VAULT_KEY_FILE = settings.keyPath
        delete childEnv.STET_VAULT_KEY_HEX
      } else {
        delete childEnv.STET_VAULT_KEY_FILE
        if (settings.keyHex) {
          childEnv.STET_VAULT_KEY_HEX = settings.keyHex
        }
      }
      spawned = spawn(resolved.command, resolved.args, {
        env: childEnv,
        stdio: 'ignore',
        detached: false,
      })
      spawned.once('error', (error) => logger?.warn?.('[stet-v8] could not start stet-vaultd:', error.message))
      const started = Date.now()
      while (Date.now() - started < 5000) {
        try {
          await new Promise((resolvePromise, rejectPromise) => {
            const probe = createConnection(socketPath)
            probe.once('connect', () => { probe.end(); resolvePromise() })
            probe.once('error', rejectPromise)
          })
          return
        } catch {
          await new Promise((resolvePromise) => setTimeout(resolvePromise, 50))
        }
      }
      throw Object.assign(new Error('stet-vaultd did not start within 5 seconds'), { code: 'vault_unavailable' })
    })()
    try { await spawnPromise } finally { spawnPromise = null }
  }

  let client = null
  let rawBaseRequest = request
  if (typeof rawBaseRequest !== 'function') {
    client = new V8SocketClient({ socketPath, spawnDaemon, logger })
    rawBaseRequest = (method, params) => client.request(method, params)
  }

  let writeEpoch = 0
  const inFlightFieldState = new Map()

  const baseRequest = async (method, params = {}) => {
    if (method !== 'field_state') {
      const isReadOnly = READ_ONLY_V8_METHODS.has(method)
      if (!isReadOnly) {
        writeEpoch += 1
        inFlightFieldState.clear()
      }
      try {
        return await rawBaseRequest(method, params)
      } finally {
        if (!isReadOnly) {
          writeEpoch += 1
          inFlightFieldState.clear()
        }
      }
    }
    const scope = typeof params?.scope === 'string' && params.scope.trim() ? params.scope.trim() : null
    const activeDocId = typeof params?.active_doc_id === 'string' && params.active_doc_id.trim()
      ? params.active_doc_id.trim()
      : null
    const key = scope === 'console'
      ? `console\0${Boolean(params?.include_dsh_turns)}\0${Boolean(params?.include_bursts)}\0${Number(params?.node_limit) || 400}\0${Number(params?.arrow_limit) || 600}`
      : `${scope || 'full'}\0${activeDocId || ''}`
    const existing = inFlightFieldState.get(key)
    if (existing && existing.epoch === writeEpoch) {
      return existing.promise
    }
    const epochAtStart = writeEpoch
    const promise = Promise.resolve()
      .then(() => rawBaseRequest(method, params))
      .then((res) => {
        if (scope === 'palette') return projectPaletteFieldState(res, activeDocId)
        if (scope === 'console') return projectConsoleFieldState(res, params)
        return res
      })
      .finally(() => {
        const cur = inFlightFieldState.get(key)
        if (cur && cur.promise === promise) inFlightFieldState.delete(key)
      })
    inFlightFieldState.set(key, { epoch: epochAtStart, promise })
    return promise
  }
  const activeBridge = () => (typeof getCompositionBridge === 'function' ? getCompositionBridge() : compositionBridge)
  const performRequest = async (method, params) => {
    const bridge = activeBridge()
    if (method === 'composition_sync') {
      const sessionId = typeof params?.session_id === 'string' && params.session_id.trim()
        ? params.session_id.trim()
        : null
      return bridge
        ? bridge.syncSnapshot(sessionId)
        : { active_doc_id: null, bound_doc_id: null, pinned_chat_doc_id: null, agent_revision: 0, session_bindings: {} }
    }
    if (method === 'set_active_composition') {
      const sessionId = typeof params?.session_id === 'string' && params.session_id.trim()
        ? params.session_id.trim()
        : null
      const docId = typeof params?.doc_id === 'string' ? params.doc_id.trim() : ''
      if (sessionId) {
        if (typeof bridge?.bindSessionDoc === 'function') {
          await bridge.bindSessionDoc(sessionId, docId || null)
        } else {
          bridge?.setActiveFromBrowser(docId || null, sessionId)
        }
      } else if (docId) {
        bridge?.setActiveFromBrowser(docId)
        if (typeof params?.pin_chat === 'boolean') {
          bridge?.setPinnedChatFromBrowser?.(docId, params.pin_chat)
        }
        try {
          await baseRequest('update_local_meta', {
            node_id: docId,
            patch: { last_active_at: Date.now() },
          })
        } catch {
          // Best-effort metadata stamp; active_doc_id is already tracked in memory.
        }
      } else if (typeof params?.pin_chat === 'boolean' && params.pin_chat === false) {
        bridge?.setPinnedChatFromBrowser?.(null, false)
      }
      return bridge
        ? bridge.syncSnapshot(sessionId)
        : { active_doc_id: docId || null, bound_doc_id: docId || null, pinned_chat_doc_id: null, agent_revision: 0, session_bindings: {} }
    }

    if (method === 'list_available_models') {
      const llm = typeof getLlm === 'function' ? getLlm() : null
      const defaultModelSvc = typeof getAgentDefaultModel === 'function' ? getAgentDefaultModel() : null
      const providers = []
      const models = []
      if (llm && typeof llm.listProviders === 'function') {
        let rawProviders = []
        try {
          const list = llm.listProviders()
          if (list && typeof list[Symbol.iterator] === 'function') rawProviders = [...list]
        } catch { /* ignore */ }
        await Promise.all(rawProviders.map(async (entry) => {
          const pid = typeof entry === 'string' ? entry : (entry && typeof entry.id === 'string' ? entry.id : '')
          if (!pid) return
          const pname = (entry && typeof entry === 'object' && typeof entry.name === 'string' && entry.name.trim())
            ? entry.name.trim()
            : pid
          let pModels = []
          if (typeof llm.listModels === 'function') {
            try {
              const rawModels = await llm.listModels(pid)
              if (Array.isArray(rawModels)) {
                pModels = rawModels
                  .map((m) => {
                    const mid = typeof m === 'string' ? m : (m && typeof m.id === 'string' ? m.id : '')
                    if (!mid) return null
                    const mname = (m && typeof m === 'object' && typeof m.name === 'string' && m.name.trim())
                      ? m.name.trim()
                      : mid
                    return { id: mid, name: mname, provider: pid, route: `${pid}/${mid}` }
                  })
                  .filter(Boolean)
              }
            } catch { /* ignore per-provider catalog failure */ }
          }
          providers.push({ id: pid, name: pname, models: pModels })
          for (const m of pModels) models.push(m)
        }))
        providers.sort((a, b) => a.name.localeCompare(b.name))
      }
      let agentDefaultRoute = null
      try {
        const def = typeof defaultModelSvc?.get === 'function'
          ? defaultModelSvc.get()
          : (typeof defaultModelSvc === 'object' ? defaultModelSvc : null)
        if (def && typeof def.provider === 'string' && typeof def.model === 'string' && def.provider && def.model) {
          agentDefaultRoute = `${def.provider}/${def.model}`
        }
      } catch { /* ignore */ }
      let modelRouting = null
      try {
        modelRouting = await baseRequest('get_model_routing', {})
        if (typeof onModelRoutingChanged === 'function' && modelRouting && typeof modelRouting === 'object') {
          try { onModelRoutingChanged(modelRouting) } catch { /* ignore */ }
        }
      } catch { /* ignore */ }
      return {
        providers,
        models,
        agent_default_model: agentDefaultRoute,
        model_routing: modelRouting,
      }
    }

    if (method === 'compile_meme_graph') {
      if (!ontologyCompiler || typeof ontologyCompiler.compileMemeGraphNow !== 'function') {
        return { action: 'NO_OP', reason: 'compiler_unavailable', wrote: 0 }
      }
      const docId = typeof params?.doc_id === 'string' && params.doc_id.trim() ? params.doc_id.trim() : null
      const sessionId = typeof params?.session_id === 'string' && params.session_id.trim() ? params.session_id.trim() : null
      const force = params?.force !== false
      return ontologyCompiler.compileMemeGraphNow({ docId, sessionId, force })
    }

    if (method === 'set_model_routing') {
      validateModelRoutingParams(params)
    }

    const isTraceIngest = method === 'ingest_trace' || method === 'ingest_v8_pulse'
    const result = await baseRequest(method, params)
    if (
      typeof onModelRoutingChanged === 'function' &&
      (method === 'set_model_routing' || method === 'get_model_routing') &&
      result &&
      typeof result === 'object'
    ) {
      try { onModelRoutingChanged(result) } catch { /* ignore */ }
    }
    if (
      typeof onModelRoutingChanged === 'function' &&
      method === 'field_state' &&
      result?.model_routing &&
      typeof result.model_routing === 'object'
    ) {
      try { onModelRoutingChanged(result.model_routing) } catch { /* ignore */ }
    }
    if (
      typeof onVaultActivity === 'function' &&
      (method === 'create_document' ||
        method === 'save_essay_draft' ||
        method === 'settle_edition' ||
        isTraceIngest ||
        method === 'resolve_margin_card')
    ) {
      try { onVaultActivity() } catch { /* ignore */ }
    }
    if (activeOrchestrator) {
      if (isTraceIngest) {
        const pulseDocId = result?.doc_id || params?.batch?.doc_id || params?.doc_id
        const sessId = params?.batch?.session_id || params?.session_id || ''
        const burstIds = Array.isArray(result?.minted_burst_ids) && result.minted_burst_ids.length > 0
          ? result.minted_burst_ids
          : (Array.isArray(result?.burst_ids) ? result.burst_ids : [])
        if (pulseDocId && burstIds.length > 0 && !String(sessId).startsWith('stet_agent')) {
          activeOrchestrator.enqueueBursts(pulseDocId, burstIds)
        }
      } else if (
        (method === 'save_essay_draft' || method === 'upsert_live_projection') &&
        typeof params?.doc_id === 'string' &&
        params.doc_id
      ) {
        activeOrchestrator.cancelPost(params.doc_id, 'user_edited')
      }
    }
    const latestBridge = activeBridge()
    if (latestBridge) {
      if (method === 'save_essay_draft' || method === 'settle_edition') {
        latestBridge.notifyBrowserWrite(params?.doc_id)
      } else if (method === 'create_document' && result && typeof result.id === 'string') {
        latestBridge.notifyBrowserWrite(result.id)
      } else if (method === 'resolve_margin_card' || method === 'update_local_meta') {
        latestBridge.notifyBrowserWrite(params?.node_id)
      } else if (method === 'shred_scratchpad') {
        void latestBridge.refreshFromVault({ force: true })
      }
    }
    if (ontologyCompiler) {
      if (method === 'settle_edition' && params?.doc_id) {
        if (typeof ontologyCompiler.flushDraftEpisode === 'function') {
          void ontologyCompiler.flushDraftEpisode({ docId: params.doc_id, force: false })
        }
        void ontologyCompiler.enqueueCommittedEdition({
          docId: params.doc_id,
          edition: result?.edition ?? 1,
          mintedBlocks: Array.isArray(result?.minted_blocks) ? result.minted_blocks : [],
        })
      } else if (isTraceIngest) {
        const pulseDocId = result?.doc_id || params?.batch?.doc_id || params?.doc_id
        const sessId = params?.batch?.session_id || params?.session_id || ''
        if (pulseDocId && !String(sessId).startsWith('stet_agent')) {
          const mintedBurstIds = Array.isArray(result?.minted_burst_node_ids)
            ? result.minted_burst_node_ids
            : []
          if (mintedBurstIds.length > 0 && typeof ontologyCompiler.scheduleBurstEpisode === 'function') {
            ontologyCompiler.scheduleBurstEpisode({
              docId: pulseDocId,
              burstNodeIds: mintedBurstIds,
            })
          } else if (mintedBurstIds.length > 0 && typeof ontologyCompiler.enqueueMintedBursts === 'function') {
            void ontologyCompiler.enqueueMintedBursts({
              docId: pulseDocId,
              burstNodeIds: mintedBurstIds,
            })
          } else {
            void ontologyCompiler.enqueuePulseFriction({ docId: pulseDocId })
          }
        }
      }
    }
    return result
  }
  const call = createV8ApiHandler({ request: performRequest, logger })
  const hostCall = createV8HostCaller({ request: baseRequest, logger })
  const handler = createStetHandler({ call, maxBodyBytes, logger })
  const unregister = webServer.register({
    kind: 'exact',
    path: STET_V8_API_PATH,
    auth: 'required',
    handler,
  })

  async function dispose() {
    if (disposed) return
    disposed = true
    try { if (typeof unregister === 'function') unregister() } catch (error) {
      logger?.warn?.('[stet-v8] failed to unregister the API route:', error)
    }
    client?.dispose()
    // The daemon is shared with stet-mcp; do not kill it when the GUI Host reloads.
  }
  return {
    settings: { ...settings, keyHex: undefined, ipcSocket: socketPath },
    call,
    hostCall,
    handler,
    path: STET_V8_API_PATH,
    registration: unregister,
    dispose,
    /** PID of the daemon this Host started, or `null` when it only connected to a shared one. */
    get daemonPid() {
      return spawned?.pid ?? null
    },
  }
}
