// Built-in Standalone Local Web Host (`127.0.0.1:<ephemeralPort>`) for `@stet/desktop` (Mode 2).
//
// Serves `desktop-shell.html`, exchanges `?token=<ephemeral>` into an `HttpOnly; SameSite=Strict`
// session cookie, proxies `POST /api/stet-v8` over the Unix socket (`vault.sock`) to `stet daemon`
// / `stet-vaultd` using the exact `{ method, params } -> { ok, value }` envelope of `v8-route.js`,
// and exposes `POST /api/stet-essay` via `native-bridge.mjs`.

import { timingSafeEqual } from 'node:crypto'
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { createConnection } from 'node:net'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  buildPublicExport,
  computeCensusStateFromField,
  diffPeerCredo,
  GENESIS_CENSUS_PROMPTS,
} from './genesis-census.mjs'
import { createNativeBridge, DEFAULT_MAX_ESSAY_BYTES, STET_ESSAY_API_PATH } from './native-bridge.mjs'

export const STET_V8_API_PATH = '/api/stet-v8'
export const STET_DESKTOP_INFO_PATH = '/api/stet-desktop/info'
export const SESSION_COOKIE_NAME = 'stet_desktop_session'
export const DEFAULT_MAX_V8_BODY_BYTES = 4 * 1024 * 1024

// Closed allowlist of local human desktop UI methods.
// Deliberately excludes `export_recovery_phrase`, `shutdown`, and raw seed methods.
export const DESKTOP_V8_METHODS = Object.freeze([
  'ping',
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
  // Track B canonical stet/v1 UI methods (`@stet/dsh-plugin-stet`):
  'set_node_visibility',
  'attest_standing',
  'census_state',
  'seed_census',
  'answer_census',
  'export_jsonl',
  'import_peer_jsonl',
  'render_credo',
  'diff_census',
  // Desktop shell convenience aliases:
  'create_node',
  'create_arrow',
  'set_visibility',
  'attest_arrow',
  'prune_node',
  'census_respond',
  'import_jsonl',
  'credo_diff',
])

const ALLOWED_V8_METHODS = new Set(DESKTOP_V8_METHODS)

const __dirname = dirname(fileURLToPath(import.meta.url))
const DEFAULT_SHELL_HTML_PATH = join(__dirname, 'desktop-shell.html')

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function errorEnvelope(code, message) {
  return { ok: false, error: { code, message } }
}

/**
 * Constant-time token match so local processes probing timing cannot recover the session secret.
 */
export function tokensMatch(expected, candidate) {
  if (typeof expected !== 'string' || typeof candidate !== 'string') return false
  if (expected.length === 0 || expected.length !== candidate.length) return false
  const a = Buffer.from(expected, 'utf8')
  const b = Buffer.from(candidate, 'utf8')
  if (a.byteLength !== b.byteLength) return false
  return timingSafeEqual(a, b)
}

export function parseCookies(cookieHeader) {
  const out = Object.create(null)
  if (typeof cookieHeader !== 'string' || cookieHeader.length === 0) return out
  for (const part of cookieHeader.split(';')) {
    const eq = part.indexOf('=')
    if (eq === -1) continue
    const key = part.slice(0, eq).trim()
    const val = part.slice(eq + 1).trim()
    if (!key) continue
    try {
      out[key] = decodeURIComponent(val)
    } catch {
      out[key] = val
    }
  }
  return out
}

function extractRequestToken(req) {
  const auth = req.headers?.authorization
  if (typeof auth === 'string' && auth.toLowerCase().startsWith('bearer ')) {
    return auth.slice(7).trim()
  }
  const headerToken = req.headers?.['x-stet-token']
  if (typeof headerToken === 'string' && headerToken.trim()) {
    return headerToken.trim()
  }
  const cookies = parseCookies(req.headers?.cookie)
  if (typeof cookies[SESSION_COOKIE_NAME] === 'string' && cookies[SESSION_COOKIE_NAME]) {
    return cookies[SESSION_COOKIE_NAME]
  }
  return null
}

function isSameOrigin(req) {
  const origin = req.headers?.origin
  const host = req.headers?.host
  if (typeof origin !== 'string' || typeof host !== 'string') return true
  try {
    return new URL(origin).host === host
  } catch {
    return false
  }
}

async function readRequestBody(req, maxBytes) {
  const declared = Number(req.headers?.['content-length'])
  if (Number.isFinite(declared) && declared > maxBytes) {
    throw Object.assign(new Error('Request body is too large.'), {
      code: 'body_too_large',
      status: 413,
    })
  }
  const chunks = []
  let total = 0
  for await (const chunk of req) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    total += buf.byteLength
    if (total > maxBytes) {
      throw Object.assign(new Error('Request body is too large.'), {
        code: 'body_too_large',
        status: 413,
      })
    }
    chunks.push(buf)
  }
  return Buffer.concat(chunks).toString('utf8')
}

function sendJson(res, status, payload, extraHeaders = {}) {
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'cache-control': 'no-store',
    'x-content-type-options': 'nosniff',
    ...extraHeaders,
  })
  res.end(JSON.stringify(payload))
}

/**
 * Multiplexed newline-delimited JSON-RPC Unix socket client for `stet daemon` / `stet-vaultd`.
 */
export class DaemonSocketClient {
  constructor({
    socketPath,
    ensureDaemon,
    connectSocket = createConnection,
    timeoutMs = 15000,
    logger = console,
  }) {
    this.socketPath = socketPath
    this.ensureDaemon = ensureDaemon
    this.connectSocket = connectSocket
    this.timeoutMs = timeoutMs
    this.logger = logger
    this.socket = null
    this.connecting = null
    this.buffer = ''
    this.nextId = 1
    this.pending = new Map()
    this.disposed = false
  }

  #connect() {
    if (this.socket !== null) return Promise.resolve(this.socket)
    if (this.connecting !== null) return this.connecting
    this.connecting = new Promise((resolvePromise, rejectPromise) => {
      const socket = this.connectSocket(this.socketPath)
      let settled = false
      const fail = (err) => {
        if (settled) return
        settled = true
        this.connecting = null
        try {
          socket.destroy()
        } catch {
          // Ignore
        }
        const wrapped = err instanceof Error ? err : new Error(String(err))
        rejectPromise(wrapped)
      }
      socket.once('connect', () => {
        if (settled) return
        settled = true
        this.connecting = null
        this.socket = socket
        socket.setEncoding('utf8')
        socket.on('data', (chunk) => this.#onData(chunk))
        socket.on('close', () => this.#onClose())
        socket.on('error', (err) => {
          this.logger?.warn?.('[stet-desktop] daemon socket warning:', err?.message || err)
        })
        resolvePromise(socket)
      })
      socket.once('error', fail)
    })
    return this.connecting
  }

  #onData(chunk) {
    this.buffer += chunk
    let nl
    while ((nl = this.buffer.indexOf('\n')) !== -1) {
      const line = this.buffer.slice(0, nl)
      this.buffer = this.buffer.slice(nl + 1)
      if (!line.trim()) continue
      let message
      try {
        message = JSON.parse(line)
      } catch {
        continue
      }
      const entry = this.pending.get(message.id)
      if (!entry) continue
      this.pending.delete(message.id)
      clearTimeout(entry.timer)
      if (message.ok === true) {
        entry.resolve(message.value)
      } else {
        const err = new Error(message.error?.message || 'Vault daemon refused request.')
        err.code = message.error?.code || 'internal'
        entry.reject(err)
      }
    }
  }

  #onClose() {
    this.socket = null
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer)
      const err = new Error('Vault daemon closed the IPC socket.')
      err.code = 'vault_unavailable'
      entry.reject(err)
    }
    this.pending.clear()
  }

  async #requestOnce(method, params) {
    const socket = await this.#connect()
    const id = this.nextId++
    return new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        const err = new Error(`Vault daemon timed out on ${method}.`)
        err.code = 'vault_timeout'
        rejectPromise(err)
      }, this.timeoutMs)
      this.pending.set(id, { resolve: resolvePromise, reject: rejectPromise, timer })
      socket.write(`${JSON.stringify({ id, method, params })}\n`, (writeErr) => {
        if (writeErr) {
          const entry = this.pending.get(id)
          if (entry) {
            this.pending.delete(id)
            clearTimeout(entry.timer)
            const err = new Error(`Vault daemon socket write failed: ${writeErr.message}`)
            err.code = 'vault_unavailable'
            rejectPromise(err)
          }
        }
      })
    })
  }

  async request(method, params = {}) {
    if (this.disposed) {
      throw Object.assign(new Error('DaemonSocketClient is disposed.'), {
        code: 'vault_unavailable',
      })
    }
    try {
      return await this.#requestOnce(method, params)
    } catch (error) {
      const recoverable = ['ENOENT', 'ECONNREFUSED', 'ECONNRESET', 'EPIPE', 'vault_unavailable']
      if (!recoverable.includes(error?.code)) throw error
      if (typeof this.ensureDaemon === 'function') {
        await this.ensureDaemon()
        return this.#requestOnce(method, params)
      }
      throw Object.assign(new Error('stet daemon is not reachable.'), {
        code: 'vault_unavailable',
      })
    }
  }

  dispose() {
    this.disposed = true
    this.#onClose()
    if (this.socket !== null) {
      try {
        this.socket.end()
      } catch {
        // Ignore
      }
      try {
        this.socket.destroy()
      } catch {
        // Ignore
      }
      this.socket = null
    }
  }
}

/**
 * Persistent local overlay (`<appDataDir>/vault/desktop-overlay.json`, mode `0600`) used only when
 * connected to a Stage 1 `stet-vaultd` binary that does not yet natively persist `set_visibility`,
 * `attest_arrow`, `census_respond` metadata, or `stet.trace.v1` commitments. When `stet daemon`
 * natively supports those RPCs, the daemon's response is authoritative.
 */
function createDesktopOverlayStore(appDataDir) {
  const overlayPath = appDataDir ? join(resolve(appDataDir), 'vault', 'desktop-overlay.json') : null

  function load() {
    const empty = {
      visibilityByNode: {},
      metaByNode: {},
      statusByArrow: {},
      importedSlices: [],
    }
    if (!overlayPath || !existsSync(overlayPath)) return empty
    try {
      const parsed = JSON.parse(readFileSync(overlayPath, 'utf8'))
      return {
        visibilityByNode: isRecord(parsed?.visibilityByNode) ? parsed.visibilityByNode : {},
        metaByNode: isRecord(parsed?.metaByNode) ? parsed.metaByNode : {},
        statusByArrow: isRecord(parsed?.statusByArrow) ? parsed.statusByArrow : {},
        importedSlices: Array.isArray(parsed?.importedSlices) ? parsed.importedSlices : [],
      }
    } catch {
      return empty
    }
  }

  function save(state) {
    if (!overlayPath) return
    mkdirSync(dirname(overlayPath), { recursive: true, mode: 0o700 })
    writeFileSync(overlayPath, `${JSON.stringify(state, null, 2)}\n`, {
      encoding: 'utf8',
      mode: 0o600,
    })
    try {
      chmodSync(overlayPath, 0o600)
    } catch {
      // Best effort
    }
  }

  return { load, save }
}

function enrichFieldStateWithOverlay(fieldState, overlay) {
  if (!isRecord(fieldState)) return fieldState
  const visMap = overlay.visibilityByNode || {}
  const metaMap = overlay.metaByNode || {}
  const statusMap = overlay.statusByArrow || {}

  const nodes = Array.isArray(fieldState.nodes)
    ? fieldState.nodes.map((node) => {
        if (!isRecord(node) || typeof node.id !== 'string') return node
        let mergedMetaJson = node.meta_json
        if (metaMap[node.id]) {
          let base = {}
          if (typeof node.meta_json === 'string' && node.meta_json) {
            try {
              base = JSON.parse(node.meta_json) || {}
            } catch {
              base = {}
            }
          }
          mergedMetaJson = JSON.stringify({ ...base, ...metaMap[node.id] })
        }
        return {
          ...node,
          visibility: visMap[node.id] || node.visibility || 'staged',
          meta_json: mergedMetaJson,
        }
      })
    : []

  const arrows = Array.isArray(fieldState.arrows)
    ? fieldState.arrows.map((arrow) => {
        if (!isRecord(arrow) || typeof arrow.id !== 'string') return arrow
        return {
          ...arrow,
          status: statusMap[arrow.id] || arrow.status || 'proposed',
        }
      })
    : []

  return {
    ...fieldState,
    nodes,
    arrows,
  }
}

const CENSUS_TIER_LABELS = Object.freeze({
  1: 'Calibration & Taste',
  2: 'Foundations & Tensions',
  3: 'Inner Chamber',
})

function extractNodeMetaObject(node) {
  if (!isRecord(node)) return {}
  let merged = {}
  if (typeof node.meta_json === 'string' && node.meta_json) {
    try {
      const parsed = JSON.parse(node.meta_json)
      if (isRecord(parsed)) merged = { ...merged, ...parsed }
    } catch {
      // Ignore malformed JSON
    }
  }
  if (typeof node.local_meta_json === 'string' && node.local_meta_json) {
    try {
      const parsed = JSON.parse(node.local_meta_json)
      if (isRecord(parsed)) merged = { ...merged, ...parsed }
    } catch {
      // Ignore malformed JSON
    }
  }
  if (isRecord(node.meta)) {
    merged = { ...merged, ...node.meta }
  }
  return merged
}

function hasValidNodeTrace(node) {
  const meta = extractNodeMetaObject(node)
  return isRecord(meta.trace) && meta.trace.schema === 'stet.trace.v1'
}

/**
 * Normalize unified `stet daemon` Rust `CensusState` (`question`, `prompt_id`, `options[].text`,
 * `user_votes`, `user_statements`, `user_forks`) and Stage 1 fallback `CensusState` into a single
 * superset DTO consumed by `desktop-shell.html`.
 */
export function normalizeCensusState(raw) {
  if (!isRecord(raw) || !Array.isArray(raw.prompts)) return raw

  const prompts = raw.prompts.map((p, idx) => {
    if (!isRecord(p)) return p
    const tier = typeof p.tier === 'number' ? p.tier : 1
    const order = typeof p.order === 'number' ? p.order : typeof p.index === 'number' ? p.index : idx + 1
    const slug =
      typeof p.slug === 'string' && p.slug
        ? p.slug
        : typeof p.code === 'string' && p.code
          ? p.code.toLowerCase()
          : `p${String(order).padStart(2, '0')}`
    const id =
      typeof p.id === 'string' && p.id
        ? p.id
        : typeof p.prompt_id === 'string' && p.prompt_id
          ? p.prompt_id
          : slug
    const promptText =
      typeof p.prompt === 'string'
        ? p.prompt
        : typeof p.question === 'string'
          ? p.question
          : ''
    const defaultVisibility =
      p.defaultVisibility ||
      p.default_visibility ||
      (tier === 3 ? 'vault_only' : 'staged')

    const options = Array.isArray(p.options)
      ? p.options.map((o, optIdx) => {
          if (!isRecord(o)) return o
          const optId = o.id || o.option_id || `${id}:opt:${optIdx}`
          const optContent = typeof o.content === 'string' ? o.content : typeof o.text === 'string' ? o.text : ''
          return {
            ...o,
            id: optId,
            option_id: o.option_id || optId,
            content: optContent,
            text: o.text ?? optContent,
          }
        })
      : []

    let response = isRecord(p.response) ? p.response : null
    if (!response) {
      if (Array.isArray(p.user_forks) && p.user_forks.length > 0 && isRecord(p.user_forks[0])) {
        const forkNode = p.user_forks[0]
        response = {
          node_id: forkNode.id,
          mode: 'fork',
          content: forkNode.content || '',
          visibility: forkNode.visibility || defaultVisibility,
          traced: hasValidNodeTrace(forkNode),
        }
      } else if (
        Array.isArray(p.user_statements) &&
        p.user_statements.length > 0 &&
        isRecord(p.user_statements[0])
      ) {
        const stmtNode = p.user_statements[0]
        response = {
          node_id: stmtNode.id,
          mode: 'state',
          content: stmtNode.content || '',
          visibility: stmtNode.visibility || defaultVisibility,
          traced: hasValidNodeTrace(stmtNode),
        }
      } else if (Array.isArray(p.user_votes) && p.user_votes.length > 0) {
        const latestVote = p.user_votes[p.user_votes.length - 1]
        if (isRecord(latestVote)) {
          const matchedOpt = options.find(
            (o) =>
              (latestVote.option_key && o.key === latestVote.option_key) ||
              (latestVote.target_node_id && o.id === latestVote.target_node_id),
          )
          const pref = String(latestVote.preference || 'prefers').toUpperCase()
          const labelText = matchedOpt
            ? matchedOpt.content
            : `Option ${String(latestVote.option_key || '').toUpperCase()}`
          response = {
            node_id: latestVote.target_node_id || null,
            arrow_id: latestVote.arrow_id || null,
            mode: 'vote',
            content: `[${pref}] ${labelText}`.trim(),
            visibility: defaultVisibility,
            traced: false,
          }
        }
      }
    }

    const answered = typeof p.answered === 'boolean' ? p.answered : Boolean(response)
    return {
      ...p,
      tier,
      order,
      slug,
      id,
      prompt: promptText,
      defaultVisibility,
      options,
      answered,
      response,
    }
  })

  const tiers = Array.isArray(raw.tiers)
    ? raw.tiers
    : [1, 2, 3].map((tier) => {
        const tierPrompts = prompts.filter((p) => isRecord(p) && p.tier === tier)
        return {
          tier,
          label: CENSUS_TIER_LABELS[tier] || `Tier ${tier}`,
          default_visibility: tier === 3 ? 'vault_only' : 'staged',
          answered: tierPrompts.filter((p) => p.answered).length,
          total: tierPrompts.length,
        }
      })

  const answeredCount =
    typeof raw.answered_count === 'number'
      ? raw.answered_count
      : prompts.filter((p) => isRecord(p) && p.answered).length
  const totalCount =
    typeof raw.total_count === 'number'
      ? raw.total_count
      : typeof raw.total_prompts === 'number'
        ? raw.total_prompts
        : prompts.length

  return {
    ...raw,
    total_count: totalCount,
    answered_count: answeredCount,
    tiers,
    prompts,
  }
}

/**
 * Normalize unified `stet daemon` Rust `CensusDiffReport` and Stage 1 `diffPeerCredo` output into
 * a single superset DTO consumed by `desktop-shell.html`.
 */
export function normalizeCredoDiff(raw, rawPeerJsonl = '') {
  if (
    !isRecord(raw) ||
    (!Array.isArray(raw.agreements) &&
      !Array.isArray(raw.divergences) &&
      !Array.isArray(raw.tensions) &&
      !Array.isArray(raw.forks))
  ) {
    return raw
  }

  let countedPeerNodes = 0
  if (typeof rawPeerJsonl === 'string' && rawPeerJsonl.trim()) {
    for (const line of rawPeerJsonl.split('\n')) {
      const trimmed = line.trim()
      if (!trimmed) continue
      try {
        const parsed = JSON.parse(trimmed)
        if (isRecord(parsed) && parsed.record === 'node') countedPeerNodes += 1
      } catch {
        // Ignore unparsed lines here
      }
    }
  }

  const mapDiffItem = (item) => {
    if (!isRecord(item)) return item
    const promptLabel =
      typeof item.prompt === 'string' && item.prompt
        ? item.prompt
        : item.code && item.topic
          ? `${item.code} · ${item.topic}`
          : item.summary || item.code || 'Prompt'
    const localObj = isRecord(item.local)
      ? item.local
      : { content: item.local_value ?? item.summary ?? '' }
    const peerObj = isRecord(item.peer)
      ? item.peer
      : { content: item.peer_value ?? item.summary ?? '' }
    return {
      ...item,
      prompt: promptLabel,
      local: localObj,
      peer: peerObj,
    }
  }

  const rawTensions = [
    ...(Array.isArray(raw.tensions) ? raw.tensions : []),
    ...(Array.isArray(raw.divergences) ? raw.divergences : []),
  ]
  const seenTensionKeys = new Set()
  const mergedTensions = []
  for (const item of rawTensions) {
    const key = isRecord(item)
      ? `${item.code || item.prompt || ''}|${item.summary || ''}|${item.local_value || item.local?.content || ''}|${item.peer_value || item.peer?.content || ''}`
      : JSON.stringify(item)
    if (seenTensionKeys.has(key)) continue
    seenTensionKeys.add(key)
    mergedTensions.push(mapDiffItem(item))
  }

  return {
    ...raw,
    peer_pubkey: raw.peer_pubkey ?? null,
    peer_node_count:
      typeof raw.peer_node_count === 'number' ? raw.peer_node_count : countedPeerNodes,
    shared_prompt_count:
      typeof raw.shared_prompt_count === 'number'
        ? raw.shared_prompt_count
        : typeof raw.shared_answered_prompts === 'number'
          ? raw.shared_answered_prompts
          : 0,
    agreements: Array.isArray(raw.agreements) ? raw.agreements.map(mapDiffItem) : [],
    tensions: mergedTensions,
    forks: Array.isArray(raw.forks) ? raw.forks.map(mapDiffItem) : [],
  }
}

/**
 * Create the `/api/stet-v8` method dispatcher with strict allowlisting + seamless Stage 1 fallback.
 */
export function createDesktopV8Dispatcher({
  daemonRequest,
  appDataDir,
  logger = console,
}) {
  if (typeof daemonRequest !== 'function') {
    throw new TypeError('createDesktopV8Dispatcher requires a daemonRequest function')
  }
  const overlayStore = createDesktopOverlayStore(appDataDir)

  async function callFallback(method, params) {
    const overlay = overlayStore.load()

    if (method === 'census_state' || method === 'seed_census') {
      const rawField = await daemonRequest('field_state', {})
      const field = enrichFieldStateWithOverlay(rawField, overlay)
      const state = computeCensusStateFromField(field, overlay)
      return method === 'seed_census' ? { seeded: true, ...state } : state
    }

    if (method === 'census_respond' || method === 'answer_census') {
      const slug = typeof params.slug === 'string' ? params.slug.trim() : ''
      const promptId = typeof params.prompt_id === 'string' ? params.prompt_id.trim() : ''
      const prompt = GENESIS_CENSUS_PROMPTS.find(
        (p) => (slug && p.slug === slug) || (promptId && p.id === promptId),
      )
      if (!prompt) {
        throw Object.assign(new Error('Unknown Genesis Census prompt.'), { code: 'invalid_params' })
      }
      const mode = ['vote', 'state', 'fork'].includes(params.mode) ? params.mode : 'state'
      const rawText =
        typeof params.content === 'string'
          ? params.content
          : typeof params.text === 'string'
            ? params.text
            : ''
      let text = rawText.trim()
      const rawOptId = params.option_id ?? params.target_option_id
      let optionId = typeof rawOptId === 'string' && rawOptId.trim() ? rawOptId.trim() : null
      const rawStance = params.stance ?? params.preference
      const stance = rawStance === 'rejects' ? 'rejects' : 'prefers'

      if (mode === 'vote' && !text) {
        const chosen =
          prompt.options.find((o) => o.id === optionId) ||
          prompt.options[Number(params.option_index) || 0] ||
          prompt.options[0]
        optionId = chosen.id
        text = `[${stance.toUpperCase()}] ${chosen.content}`
      }
      if (!text) {
        throw Object.assign(new Error('A non-empty response text is required.'), {
          code: 'invalid_params',
        })
      }

      const created = await daemonRequest('create_document', { text })
      const visibility = ['public', 'staged', 'obfuscated', 'vault_only'].includes(params.visibility)
        ? params.visibility
        : prompt.defaultVisibility

      const trace =
        isRecord(params.trace) && params.trace.schema === 'stet.trace.v1' ? params.trace : undefined

      overlay.visibilityByNode[created.id] = visibility
      overlay.metaByNode[created.id] = {
        ...(overlay.metaByNode[created.id] || {}),
        census_profile: 'census.v1',
        census_role: 'response',
        census_prompt_id: prompt.id,
        census_slug: prompt.slug,
        census_tier: prompt.tier,
        census_mode: mode,
        ...(mode === 'vote' ? { census_stance: stance, census_option_id: optionId } : {}),
        ...(trace ? { trace } : {}),
      }
      overlayStore.save(overlay)

      const rawField = await daemonRequest('field_state', {})
      const field = enrichFieldStateWithOverlay(rawField, overlay)
      return {
        node: {
          ...created,
          visibility,
          meta_json: JSON.stringify({
            ui_state: 'canon',
            ...overlay.metaByNode[created.id],
          }),
        },
        census_state: computeCensusStateFromField(field, overlay),
      }
    }

    if (method === 'create_node') {
      const text = typeof params.content === 'string' ? params.content.trim() : typeof params.text === 'string' ? params.text.trim() : ''
      if (!text) {
        throw Object.assign(new Error('content must be a non-empty string.'), {
          code: 'invalid_params',
        })
      }
      let created
      if (typeof params.parent_id === 'string' && params.parent_id.trim()) {
        const parentId = params.parent_id.trim()
        const blockId = `b_${Date.now().toString(36)}`
        await daemonRequest('upsert_live_projection', {
          doc_id: parentId,
          block_id: blockId,
          kind: 'paragraph',
          content: text,
        })
        const settled = await daemonRequest('settle_live_projections', {
          doc_id: parentId,
          block_ids: [blockId],
        })
        const mintedId = settled?.settled?.[0]?.node_id
        const relationType = params.relation_type === 'forks_from' ? 'forks_from' : 'replies_to'
        if (mintedId) {
          try {
            const proposed = await daemonRequest('propose_arrow', {
              source_id: mintedId,
              target_id: parentId,
              role: 'causal',
              type: relationType,
              rationale: `Human ${relationType} authored in Stet.app`,
            })
            if (proposed?.id) {
              overlay.statusByArrow[proposed.id] = 'canon'
            }
          } catch {
            // Structural contains arrow already connects parent -> child
          }
        }
        created = { id: mintedId, content: text, parent_id: parentId, kind: 'block' }
      } else {
        created = await daemonRequest('create_document', { text })
      }

      if (created?.id) {
        if (['public', 'staged', 'obfuscated', 'vault_only'].includes(params.visibility)) {
          overlay.visibilityByNode[created.id] = params.visibility
        }
        if (isRecord(params.trace) && params.trace.schema === 'stet.trace.v1') {
          overlay.metaByNode[created.id] = {
            ...(overlay.metaByNode[created.id] || {}),
            trace: params.trace,
          }
        }
        overlayStore.save(overlay)
      }
      return created
    }

    if (method === 'create_arrow') {
      const arrow = await daemonRequest('propose_arrow', {
        source_id: params.source_id,
        target_id: params.target_id,
        role: params.role,
        type: params.type,
        rationale:
          typeof params.rationale === 'string' && params.rationale.trim()
            ? params.rationale.trim()
            : 'Human link created in Stet.app',
      })
      if (arrow?.id && params.status === 'canon') {
        overlay.statusByArrow[arrow.id] = 'canon'
        overlayStore.save(overlay)
        return { ...arrow, status: 'canon' }
      }
      return arrow
    }

    if (method === 'set_visibility' || method === 'set_node_visibility') {
      const rawId = params.node_id ?? params.target_id
      const nodeId = typeof rawId === 'string' ? rawId.trim() : ''
      const visibility = params.visibility
      if (!nodeId || !['public', 'staged', 'obfuscated', 'vault_only'].includes(visibility)) {
        throw Object.assign(new Error('Valid node_id and visibility are required.'), {
          code: 'invalid_params',
        })
      }
      overlay.visibilityByNode[nodeId] = visibility
      overlayStore.save(overlay)
      return { node_id: nodeId, visibility }
    }

    if (method === 'attest_standing') {
      const rawTarget = params.target_id ?? params.arrow_id ?? params.node_id
      const targetId = typeof rawTarget === 'string' ? rawTarget.trim() : ''
      const standing = params.standing ?? params.status
      if (!targetId || !['canon', 'pruned', 'revoked', 'proposed'].includes(standing)) {
        throw Object.assign(
          new Error('Valid target_id and standing (canon|pruned|revoked) are required.'),
          { code: 'invalid_params' },
        )
      }
      const rawField = await daemonRequest('field_state', {})
      const isNode =
        Array.isArray(rawField?.nodes) && rawField.nodes.some((n) => n && n.id === targetId)
      const isArrow =
        Array.isArray(rawField?.arrows) && rawField.arrows.some((a) => a && a.id === targetId)
      const mappedArrowStatus = standing === 'revoked' ? 'pruned' : standing
      if (isNode) {
        overlay.metaByNode[targetId] = {
          ...(overlay.metaByNode[targetId] || {}),
          ui_state: standing === 'canon' ? 'canon' : 'pruned',
        }
      }
      if (isArrow || !isNode) {
        overlay.statusByArrow[targetId] = mappedArrowStatus
      }
      overlayStore.save(overlay)
      return { target_id: targetId, standing }
    }

    if (method === 'attest_arrow') {
      const arrowId = typeof params.arrow_id === 'string' ? params.arrow_id.trim() : ''
      const standing = params.standing ?? params.status
      if (!arrowId || !['canon', 'pruned', 'proposed'].includes(standing)) {
        throw Object.assign(new Error('Valid arrow_id and standing (canon|pruned) are required.'), {
          code: 'invalid_params',
        })
      }
      overlay.statusByArrow[arrowId] = standing
      overlayStore.save(overlay)
      return { arrow_id: arrowId, standing }
    }

    if (method === 'prune_node') {
      const nodeId = typeof params.node_id === 'string' ? params.node_id.trim() : ''
      if (!nodeId) {
        throw Object.assign(new Error('node_id is required.'), { code: 'invalid_params' })
      }
      const nextState = params.restore === true ? 'canon' : 'pruned'
      overlay.metaByNode[nodeId] = {
        ...(overlay.metaByNode[nodeId] || {}),
        ui_state: nextState,
      }
      overlayStore.save(overlay)
      return { node_id: nodeId, ui_state: nextState }
    }

    if (method === 'export_jsonl') {
      const rawField = await daemonRequest('field_state', {})
      const field = enrichFieldStateWithOverlay(rawField, overlay)
      return buildPublicExport(field, overlay)
    }

    if (method === 'render_credo') {
      const rawField = await daemonRequest('field_state', {})
      let field = enrichFieldStateWithOverlay(rawField, overlay)
      let effectiveOverlay = overlay
      if (params.include_staged === true && Array.isArray(field?.nodes)) {
        const promotedVis = { ...overlay.visibilityByNode }
        for (const node of field.nodes) {
          if (!node || typeof node.id !== 'string') continue
          const current = promotedVis[node.id] || node.visibility || 'staged'
          if (current === 'staged') promotedVis[node.id] = 'public'
        }
        effectiveOverlay = { ...overlay, visibilityByNode: promotedVis }
        field = enrichFieldStateWithOverlay(rawField, effectiveOverlay)
      }
      const exported = buildPublicExport(field, effectiveOverlay)
      const format = params.format === 'jsonl' ? 'jsonl' : 'markdown'
      return {
        format,
        content: format === 'jsonl' ? exported.jsonl : exported.markdown,
        markdown: exported.markdown,
        jsonl: exported.jsonl,
        public_node_count: exported.public_node_count,
        record_count: exported.record_count,
      }
    }

    if (method === 'credo_diff' || method === 'diff_census') {
      const rawJsonl =
        typeof params.jsonl === 'string'
          ? params.jsonl
          : typeof params.peer_jsonl === 'string'
            ? params.peer_jsonl
            : ''
      const rawField = await daemonRequest('field_state', {})
      const field = enrichFieldStateWithOverlay(rawField, overlay)
      return diffPeerCredo({
        localFieldState: field,
        localOverlay: overlay,
        peerJsonl: rawJsonl,
      })
    }

    if (method === 'import_jsonl' || method === 'import_peer_jsonl') {
      const jsonl =
        typeof params.jsonl === 'string'
          ? params.jsonl
          : typeof params.peer_jsonl === 'string'
            ? params.peer_jsonl
            : ''
      const rawField = await daemonRequest('field_state', {})
      const field = enrichFieldStateWithOverlay(rawField, overlay)
      const summary = diffPeerCredo({
        localFieldState: field,
        localOverlay: overlay,
        peerJsonl: jsonl,
      })
      overlay.importedSlices.unshift({
        imported_at: Date.now(),
        peer_pubkey: summary.peer_pubkey,
        peer_node_count: summary.peer_node_count,
        peer_arrow_count: summary.peer_arrow_count,
        trust: 'untrusted_peer',
      })
      overlay.importedSlices = overlay.importedSlices.slice(0, 25)
      overlayStore.save(overlay)
      return { imported: true, ...summary }
    }

    return undefined
  }

  return async function dispatch(method, params) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A v8 Field method name is required.')
    }
    if (!ALLOWED_V8_METHODS.has(method)) {
      return errorEnvelope('unknown_method', `Unknown or disallowed v8 Field method: ${method}`)
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }

    try {
      let daemonMethod = method
      let daemonParams = normalized

      if (
        method === 'create_node' &&
        ('parent_id' in normalized || 'relation_type' in normalized)
      ) {
        const { parent_id: _parentId, relation_type: _relationType, ...rest } = normalized
        daemonParams = rest
      } else if (method === 'create_arrow' && 'status' in normalized) {
        const { status, rationale, ...rest } = normalized
        if (status === 'proposed') {
          daemonMethod = 'propose_arrow'
          daemonParams = {
            ...rest,
            rationale:
              typeof rationale === 'string' && rationale.trim()
                ? rationale.trim()
                : 'Proposed link in Stet.app',
          }
        } else {
          daemonParams = {
            ...rest,
            ...(typeof rationale === 'string' && rationale.trim()
              ? { rationale: rationale.trim() }
              : {}),
          }
        }
      }

      let value = await daemonRequest(daemonMethod, daemonParams)

      if (
        method === 'create_node' &&
        typeof normalized.parent_id === 'string' &&
        normalized.parent_id.trim() &&
        isRecord(value) &&
        typeof value.id === 'string'
      ) {
        const parentId = normalized.parent_id.trim()
        const relType = normalized.relation_type === 'forks_from' ? 'forks_from' : 'replies_to'
        await daemonRequest('create_arrow', {
          source_id: value.id,
          target_id: parentId,
          role: 'causal',
          type: relType,
          rationale: `Human ${relType} authored in Stet.app`,
        })
      }

      if (method === 'field_state') {
        const overlay = overlayStore.load()
        value = enrichFieldStateWithOverlay(value, overlay)
      } else if (method === 'census_state' || method === 'seed_census') {
        value = normalizeCensusState(value)
      } else if (
        (method === 'census_respond' || method === 'answer_census') &&
        isRecord(value) &&
        isRecord(value.census_state)
      ) {
        value = {
          ...value,
          census_state: normalizeCensusState(value.census_state),
        }
      } else if (method === 'credo_diff' || method === 'diff_census') {
        const rawPeerJsonl =
          typeof normalized.jsonl === 'string'
            ? normalized.jsonl
            : typeof normalized.peer_jsonl === 'string'
              ? normalized.peer_jsonl
              : ''
        value = normalizeCredoDiff(value, rawPeerJsonl)
      }
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (error?.code === 'unknown_method') {
        try {
          const synthesized = await callFallback(method, normalized)
          if (synthesized !== undefined) {
            return { ok: true, value: synthesized }
          }
        } catch (fallbackErr) {
          if (isRecord(fallbackErr) && typeof fallbackErr.code === 'string') {
            return errorEnvelope(fallbackErr.code, fallbackErr.message)
          }
          logger?.error?.('[stet-desktop] fallback handler error:', fallbackErr)
          return errorEnvelope('internal', 'The desktop v8 host could not complete that request.')
        }
      }
      if (isRecord(error) && typeof error.code === 'string' && typeof error.message === 'string') {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet-desktop] daemon request error:', error)
      return errorEnvelope('internal', 'The desktop v8 host could not complete that request.')
    }
  }
}

export function createLocalWebRequestHandler({
  sessionToken,
  dispatchV8,
  nativeBridge,
  shellHtmlPath = DEFAULT_SHELL_HTML_PATH,
  logger = console,
}) {
  return async function handleRequest(req, res) {
    try {
      const parsedUrl = new URL(req.url || '/', `http://${req.headers?.host || '127.0.0.1'}`)
      const pathname = parsedUrl.pathname
      const verb = String(req.method || 'GET').toUpperCase()

      // Shell entry (`GET /` or `GET /desktop-shell.html`):
      // Supports initial `?token=<ephemeral>` bootstrap into an HttpOnly; SameSite=Strict cookie.
      if ((pathname === '/' || pathname === '/desktop-shell.html') && verb === 'GET') {
        const queryToken = parsedUrl.searchParams.get('token')
        const headerOrCookieToken = extractRequestToken(req)
        const validQuery = queryToken !== null && tokensMatch(sessionToken, queryToken)
        const validExisting =
          headerOrCookieToken !== null && tokensMatch(sessionToken, headerOrCookieToken)

        if (!validQuery && !validExisting) {
          sendJson(res, 401, errorEnvelope('unauthorized', 'Valid desktop session token required.'))
          return
        }

        const html = readFileSync(shellHtmlPath, 'utf8')
        const headers = {
          'content-type': 'text/html; charset=utf-8',
          'cache-control': 'no-store',
          'x-content-type-options': 'nosniff',
          'x-frame-options': 'DENY',
          'referrer-policy': 'no-referrer',
          'content-security-policy':
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        }
        if (validQuery) {
          headers['set-cookie'] =
            `${SESSION_COOKIE_NAME}=${encodeURIComponent(sessionToken)}; HttpOnly; SameSite=Strict; Path=/`
        }
        res.writeHead(200, headers)
        res.end(html)
        return
      }

      if (pathname === '/favicon.ico' && verb === 'GET') {
        res.writeHead(204)
        res.end()
        return
      }

      // Every API route requires session authentication (Bearer header, x-stet-token, or HttpOnly cookie).
      const reqToken = extractRequestToken(req)
      if (!reqToken || !tokensMatch(sessionToken, reqToken)) {
        sendJson(res, 401, errorEnvelope('unauthorized', 'Missing or invalid desktop session token.'))
        return
      }

      if (pathname === STET_DESKTOP_INFO_PATH && verb === 'GET') {
        sendJson(res, 200, {
          ok: true,
          value: {
            mode: 'standalone',
            workspaceDir: nativeBridge.workspaceDir,
            recentFiles: nativeBridge.listRecent(),
          },
        })
        return
      }

      if (pathname === STET_V8_API_PATH || pathname === STET_ESSAY_API_PATH) {
        if (verb !== 'POST') {
          sendJson(
            res,
            405,
            errorEnvelope('method_not_allowed', `Use POST for ${pathname}.`),
            { allow: 'POST' },
          )
          return
        }
        if (!isSameOrigin(req)) {
          sendJson(res, 403, errorEnvelope('origin', 'Cross-origin requests are not accepted.'))
          return
        }

        const maxBytes =
          pathname === STET_ESSAY_API_PATH ? DEFAULT_MAX_ESSAY_BYTES + 65536 : DEFAULT_MAX_V8_BODY_BYTES
        let rawBody
        try {
          rawBody = await readRequestBody(req, maxBytes)
        } catch (err) {
          sendJson(res, err.status || 413, errorEnvelope(err.code || 'body_too_large', err.message))
          return
        }

        let parsed
        try {
          parsed = JSON.parse(rawBody)
        } catch {
          sendJson(res, 400, errorEnvelope('invalid_json', 'Request body must be valid JSON.'))
          return
        }
        if (!isRecord(parsed) || typeof parsed.method !== 'string' || parsed.method.length === 0) {
          sendJson(
            res,
            400,
            errorEnvelope('invalid_request', 'Request body must be a JSON object with a method string.'),
          )
          return
        }
        const params = parsed.params === undefined || parsed.params === null ? {} : parsed.params
        if (!isRecord(params)) {
          sendJson(res, 400, errorEnvelope('invalid_request', 'params must be a JSON object.'))
          return
        }

        const result =
          pathname === STET_V8_API_PATH
            ? await dispatchV8(parsed.method, params)
            : await nativeBridge.call(parsed.method, params)
        sendJson(res, 200, result)
        return
      }

      sendJson(res, 404, errorEnvelope('not_found', `Unknown desktop route: ${pathname}`))
    } catch (error) {
      logger?.error?.('[stet-desktop] unhandled HTTP error:', error)
      if (!res.headersSent) {
        sendJson(res, 500, errorEnvelope('internal', 'Internal desktop server error.'))
      } else {
        try {
          res.end()
        } catch {
          // Ignore
        }
      }
    }
  }
}

/**
 * Start the localhost-only (`127.0.0.1`) authenticated desktop web host (Mode 2 standalone).
 */
export async function startLocalWebHost({
  port = 0,
  host = '127.0.0.1',
  sessionToken,
  socketPath,
  ensureDaemon,
  connectSocket = createConnection,
  httpListen,
  daemonRequest,
  appDataDir,
  workspaceDir,
  dialogAdapter,
  shellHtmlPath = DEFAULT_SHELL_HTML_PATH,
  logger = console,
} = {}) {
  if (host !== '127.0.0.1' && host !== 'localhost') {
    throw new Error(`LocalWebHost refuses non-loopback bind address: ${host}`)
  }
  if (typeof sessionToken !== 'string' || sessionToken.length < 32) {
    throw new Error('LocalWebHost requires a strong per-launch sessionToken (>= 32 chars).')
  }

  let socketClient = null
  let performDaemonRequest = daemonRequest
  if (typeof performDaemonRequest !== 'function') {
    if (!socketPath) {
      throw new Error('startLocalWebHost requires either socketPath or daemonRequest.')
    }
    socketClient = new DaemonSocketClient({
      socketPath,
      ensureDaemon,
      connectSocket,
      logger,
    })
    performDaemonRequest = (method, params) => socketClient.request(method, params)
  }

  const dispatchV8 = createDesktopV8Dispatcher({
    daemonRequest: performDaemonRequest,
    appDataDir,
    logger,
  })

  const nativeBridge = createNativeBridge({
    appDataDir,
    workspaceDir,
    dialogAdapter,
    logger,
  })

  const handler = createLocalWebRequestHandler({
    sessionToken,
    dispatchV8,
    nativeBridge,
    shellHtmlPath,
    logger,
  })

  if (typeof httpListen === 'function') {
    const customListener = await httpListen({ port, host: '127.0.0.1', handler })
    const boundPort = customListener.port
    const baseUrl = `http://127.0.0.1:${boundPort}`
    const launchUrl = `${baseUrl}/?token=${sessionToken}`
    let closed = false
    return {
      host: '127.0.0.1',
      port: boundPort,
      baseUrl,
      launchUrl,
      handler,
      nativeBridge,
      dispatchV8,
      async close() {
        if (closed) return
        closed = true
        socketClient?.dispose()
        await customListener.close?.()
      },
    }
  }

  const sockets = new Set()
  const server = createServer(handler)

  server.on('connection', (socket) => {
    sockets.add(socket)
    socket.on('close', () => sockets.delete(socket))
  })

  await new Promise((resolvePromise, rejectPromise) => {
    server.once('error', rejectPromise)
    server.listen(port, '127.0.0.1', () => {
      server.removeListener('error', rejectPromise)
      resolvePromise()
    })
  })

  const address = server.address()
  const boundPort = typeof address === 'object' && address ? address.port : port
  const baseUrl = `http://127.0.0.1:${boundPort}`
  const launchUrl = `${baseUrl}/?token=${sessionToken}`

  let closed = false
  async function close() {
    if (closed) return
    closed = true
    socketClient?.dispose()
    for (const sock of sockets) {
      try {
        sock.destroy()
      } catch {
        // Ignore
      }
    }
    sockets.clear()
    await new Promise((resolvePromise) => {
      server.close(() => resolvePromise())
    })
  }

  return {
    host: '127.0.0.1',
    port: boundPort,
    baseUrl,
    launchUrl,
    nativeBridge,
    dispatchV8,
    close,
  }
}
