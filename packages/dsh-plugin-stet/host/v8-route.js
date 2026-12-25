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
import { createStetHandler, DEFAULT_MAX_BODY_BYTES } from './route.js'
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
  'reanalyze_taste',
  'add_taste_rule',
  'set_taste_rule_active',
  'get_taste_profile',
  'get_cognitive_profile',
  'compute_superposition',
  'replay_node_lineage',
  'get_recent_friction_events',
  'promote_motifs',
  'align_memes',
  'set_off_the_record',
  'shred_scratchpad',
])

const HOST_METHOD_ALIASES = Object.freeze({
  importDshTurn: 'import_dsh_turn',
})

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
    this.buffer = ''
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
        socket.setEncoding('utf8')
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
    this.buffer += chunk
    let at
    while ((at = this.buffer.indexOf('\n')) !== -1) {
      const line = this.buffer.slice(0, at)
      this.buffer = this.buffer.slice(at + 1)
      if (!line.trim()) continue
      let message
      try { message = JSON.parse(line) } catch (error) {
        this.logger?.warn?.('[stet-v8] invalid JSON from daemon:', error.message)
        continue
      }
      const pending = this.pending.get(message.id)
      if (pending === undefined) continue
      this.pending.delete(message.id)
      clearTimeout(pending.timer)
      if (message.ok === true) pending.resolve(message.value)
      else pending.reject(Object.assign(
        new Error(message.error?.message || 'stet-vaultd refused the request'),
        { code: message.error?.code || 'internal' },
      ))
    }
  }

  #onClose() {
    this.socket = null
    this.buffer = ''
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
    this.buffer = ''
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
  ontologyCompiler = null,
  activeOrchestrator = null,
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
  let baseRequest = request
  if (typeof baseRequest !== 'function') {
    client = new V8SocketClient({ socketPath, spawnDaemon, logger })
    baseRequest = (method, params) => client.request(method, params)
  }
  const performRequest = async (method, params) => {
    if (method === 'composition_sync') {
      return compositionBridge
        ? compositionBridge.syncSnapshot()
        : { active_doc_id: null, pinned_chat_doc_id: null, agent_revision: 0 }
    }
    if (method === 'set_active_composition') {
      const docId = typeof params?.doc_id === 'string' ? params.doc_id.trim() : ''
      if (docId) {
        compositionBridge?.setActiveFromBrowser(docId)
        if (typeof params?.pin_chat === 'boolean') {
          compositionBridge?.setPinnedChatFromBrowser?.(docId, params.pin_chat)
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
        compositionBridge?.setPinnedChatFromBrowser?.(null, false)
      }
      return compositionBridge
        ? compositionBridge.syncSnapshot()
        : { active_doc_id: docId || null, pinned_chat_doc_id: null, agent_revision: 0 }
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
    if (compositionBridge) {
      if (method === 'save_essay_draft' || method === 'settle_edition') {
        compositionBridge.notifyBrowserWrite(params?.doc_id)
      } else if (method === 'create_document' && result && typeof result.id === 'string') {
        compositionBridge.notifyBrowserWrite(result.id)
      } else if (method === 'resolve_margin_card' || method === 'update_local_meta') {
        compositionBridge.notifyBrowserWrite(params?.node_id)
      }
    }
    if (ontologyCompiler) {
      if (method === 'settle_edition' && params?.doc_id) {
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
          if (mintedBurstIds.length > 0 && typeof ontologyCompiler.enqueueMintedBursts === 'function') {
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
