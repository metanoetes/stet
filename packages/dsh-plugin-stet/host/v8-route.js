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
  'search_field',
  'walk_arrows',
  'get_node_subgraph',
  'propose_arrow',
  'create_document',
  'upsert_live_projection',
  'settle_live_projections',
  'delete_live_projection',
  'save_essay_draft',
  'settle_edition',
  'ingest_v8_pulse',
  'set_visibility',
  'update_local_meta',
  'create_arrow',
  'attest_arrow',
  'vote_arrow',
  'resolve_margin_card',
  'export_jsonl',
  'import_jsonl',
])

const HOST_METHOD_ALIASES = Object.freeze({
  importDshTurn: 'import_dsh_turn',
})

const METHOD_SET = new Set(STET_V8_METHODS)

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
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
      if (!['ENOENT', 'ECONNREFUSED', 'ECONNRESET', 'vault_unavailable'].includes(error.code)) throw error
      if (typeof this.spawnDaemon === 'function') {
        await this.spawnDaemon()
        return this.#requestOnce(method, params)
      }
      throw Object.assign(new Error('stet-vaultd is not running'), { code: 'vault_unavailable' })
    }
  }

  async #requestOnce(method, params) {
    const socket = await this.#connect()
    const id = this.nextId++
    return await new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        rejectPromise(Object.assign(new Error('stet-vaultd request timed out'), { code: 'vault_timeout' }))
      }, this.timeoutMs)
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
    if (this.socket !== null) {
      try { this.socket.end() } catch { /* ignore */ }
      try { this.socket.destroy() } catch { /* ignore */ }
    }
  }
}

export function vaultdCandidates({ config = {}, env = process.env, packageDir } = {}) {
  const out = []
  const add = (value) => { if (typeof value === 'string' && value.length > 0) out.push(resolve(value)) }
  add(config.vaultdPath)
  add(config.daemonPath)
  add(env.STET_VAULTD_BIN)
  if (env.CARGO_TARGET_DIR) {
    add(join(resolve(env.CARGO_TARGET_DIR), 'debug', 'stet-vaultd'))
    add(join(resolve(env.CARGO_TARGET_DIR), 'release', 'stet-vaultd'))
  }
  let directory = resolve(packageDir ?? join(dirname(new URL(import.meta.url).pathname), '..'))
  for (let depth = 0; depth < 6; depth += 1) {
    add(join(directory, 'target', 'debug', 'stet-vaultd'))
    add(join(directory, 'target', 'release', 'stet-vaultd'))
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }
  add(join(process.cwd(), 'target', 'debug', 'stet-vaultd'))
  add(join(process.cwd(), 'target', 'release', 'stet-vaultd'))
  return [...new Set(out)]
}

export function resolveVaultdBinary(options = {}) {
  const candidates = vaultdCandidates(options)
  for (const candidate of candidates) if (existsSync(candidate)) return candidate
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
  maxBodyBytes = DEFAULT_MAX_BODY_BYTES,
} = {}) {
  if (webServer === undefined || webServer === null || typeof webServer.register !== 'function') {
    throw new Error('createStetV8Route requires a DSH webServer service')
  }
  const settings = resolveVaultSettings({ config: config ?? {}, env, profileDir })
  const socketPath = config.ipcSocket ? resolve(String(config.ipcSocket)) : defaultSocketPath(settings, env)
  let spawned = null
  let spawnPromise = null

  const spawnDaemon = async () => {
    if (spawnPromise !== null) return spawnPromise
    const binary = resolveVaultdBinary({ config, env })
    if (binary === null) throw Object.assign(new Error('stet-vaultd binary was not found'), { code: 'vault_unavailable' })
    spawnPromise = (async () => {
      spawned = spawn(binary, [], {
        env: {
          ...env,
          STET_VAULT_DB: settings.vaultPath,
          STET_VAULT_KEY_HEX: settings.keyHex,
          STET_IPC_SOCKET: socketPath,
        },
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
  let performRequest = request
  if (typeof performRequest !== 'function') {
    client = new V8SocketClient({ socketPath, spawnDaemon, logger })
    performRequest = (method, params) => client.request(method, params)
  }
  const call = createV8ApiHandler({ request: performRequest, logger })
  const hostCall = createV8HostCaller({ request: performRequest, logger })
  const handler = createStetHandler({ call, maxBodyBytes, logger })
  const unregister = webServer.register({
    kind: 'exact',
    path: STET_V8_API_PATH,
    auth: 'required',
    handler,
  })

  let disposed = false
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
