// Host half of `@stet/dsh-focus-monitor`.
//
// Registers owner-authenticated `GET` / `POST /api/focus-monitor` on DSH's webServer,
// resolves attention passages into Stet `#meme` / `motif` nodes via `stet-vaultd`'s Unix
// socket (`search_field`), and plants decaying `source: "system"` epigenetic `promote`
// flags (`set_memome_flag`).
//
// When `stet-vaultd` does not yet expose `set_memome_flag` (or is temporarily offline),
// planned flag requests are journaled to `~/.stet/focus_flags_queue.jsonl` (0600, TTL-pruned,
// deduplicated) and automatically drained once `set_memome_flag` becomes available.

import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'

import {
  AttentionDedupGate,
  DEFAULT_MIN_SCORE,
  DEFAULT_SEARCH_LIMIT,
  isValidSurface,
  isValidTrigger,
  normalizeAttentionText,
  planMemomeFlags,
} from './core.js'

export const API_PATH = '/api/focus-monitor'
export const DEFAULT_MAX_BODY_BYTES = 32 * 1024
export const DEFAULT_RPC_TIMEOUT_MS = 18_000
export const DEFAULT_MAX_QUEUE_ENTRIES = 500
export const DEFAULT_MAX_RECENT_EVENTS = 25

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

/**
 * Resolve `stet-vaultd`'s Unix domain socket using the same precedence as
 * `crates/stet-vault/src/v8/daemon.rs`.
 */
export function resolveStetSocketPath({ config = {}, profileDir, env = process.env, home = homedir() } = {}) {
  const explicit = typeof config.socketPath === 'string' && config.socketPath.trim()
    ? config.socketPath.trim()
    : (typeof env.STET_IPC_SOCKET === 'string' && env.STET_IPC_SOCKET.trim() ? env.STET_IPC_SOCKET.trim() : '')
  if (explicit) return explicit

  const candidates = []
  if (typeof profileDir === 'string' && profileDir.trim()) {
    candidates.push(join(profileDir.trim(), 'stet', 'vault.sock'))
  }
  if (typeof env.DSH_PROFILE_DIR === 'string' && env.DSH_PROFILE_DIR.trim()) {
    candidates.push(join(env.DSH_PROFILE_DIR.trim(), 'stet', 'vault.sock'))
  }
  if (typeof env.STET_HOME === 'string' && env.STET_HOME.trim()) {
    candidates.push(join(env.STET_HOME.trim(), 'vault.sock'))
  }
  candidates.push(join(home, '.stet', 'vault.sock'))
  candidates.push(join(home, '.dsh', 'profiles', 'web', 'stet', 'vault.sock'))
  candidates.push(join(home, '.dsh', 'stet', 'vault.sock'))

  for (const path of candidates) {
    if (existsSync(path)) return path
  }
  return candidates[0] ?? join(home, '.stet', 'vault.sock')
}

export function resolveQueuePath({ config = {}, env = process.env, home = homedir() } = {}) {
  if (typeof config.queuePath === 'string' && config.queuePath.trim()) {
    return config.queuePath.trim()
  }
  if (typeof env.STET_FOCUS_QUEUE_PATH === 'string' && env.STET_FOCUS_QUEUE_PATH.trim()) {
    return env.STET_FOCUS_QUEUE_PATH.trim()
  }
  const base = (typeof env.STET_HOME === 'string' && env.STET_HOME.trim())
    ? env.STET_HOME.trim()
    : join(home, '.stet')
  return join(base, 'focus_flags_queue.jsonl')
}

/**
 * Send one newline-delimited JSON-RPC request over a `stet-vaultd` Unix socket.
 */
export function callStetDaemon(socketPath, method, params = {}, options = {}) {
  const timeoutMs = Number.isFinite(options.timeoutMs) && options.timeoutMs > 0
    ? options.timeoutMs
    : DEFAULT_RPC_TIMEOUT_MS

  return new Promise((resolve, reject) => {
    let settled = false
    let buffer = ''

    const finish = (err, value) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      try { socket.destroy() } catch { /* ignore */ }
      if (err) reject(err)
      else resolve(value)
    }

    const socket = createConnection({ path: socketPath })
    const timer = setTimeout(() => {
      const err = new Error(`stet-vaultd RPC timed out (${method})`)
      err.code = 'timeout'
      finish(err)
    }, timeoutMs)
    if (typeof timer.unref === 'function') timer.unref()

    socket.setEncoding('utf8')
    socket.on('connect', () => {
      const line = `${JSON.stringify({ id: 1, method, params })}\n`
      socket.write(line, 'utf8')
    })
    socket.on('data', (chunk) => {
      buffer += chunk
      const nl = buffer.indexOf('\n')
      if (nl === -1) return
      const line = buffer.slice(0, nl).trim()
      try {
        const parsed = JSON.parse(line)
        if (parsed && parsed.ok === true) {
          finish(null, parsed.value)
        } else {
          const code = parsed?.error?.code || 'rpc_error'
          const message = parsed?.error?.message || `stet-vaultd rejected ${method}`
          const err = new Error(message)
          err.code = code
          finish(err)
        }
      } catch (parseErr) {
        const err = new Error(`invalid JSON response from stet-vaultd: ${parseErr.message}`)
        err.code = 'invalid_response'
        finish(err)
      }
    })
    socket.on('error', (ioErr) => {
      const err = new Error(`stet-vaultd socket unavailable: ${ioErr.message}`)
      err.code = ioErr.code === 'ENOENT' || ioErr.code === 'ECONNREFUSED'
        ? 'vault_unavailable'
        : 'socket_error'
      finish(err)
    })
    socket.on('end', () => {
      if (!settled) {
        const err = new Error(`stet-vaultd closed connection during ${method}`)
        err.code = 'connection_closed'
        finish(err)
      }
    })
  })
}

function isUnknownMethodError(error) {
  if (!error) return false
  const code = String(error.code || '').toLowerCase()
  const msg = String(error.message || '').toLowerCase()
  return code === 'unknown_method'
    || code === 'method_not_found'
    || msg.includes('unknown method')
    || msg.includes('unknown rpc')
}

/**
 * File-backed JSONL queue for pending epigenetic `SetMemomeFlagRequest` payloads.
 * Deduplicates by `(target_id, species)`, prunes expired TTLs, and writes atomically (0600).
 */
export class FocusFlagQueue {
  constructor(filePath, { maxEntries = DEFAULT_MAX_QUEUE_ENTRIES } = {}) {
    this.filePath = filePath
    this.maxEntries = maxEntries
  }

  readAll(now = Date.now()) {
    if (!this.filePath || !existsSync(this.filePath)) return []
    let raw = ''
    try {
      raw = readFileSync(this.filePath, 'utf8')
    } catch {
      return []
    }
    const kept = []
    for (const line of raw.split('\n')) {
      const trimmed = line.trim()
      if (!trimmed) continue
      try {
        const item = JSON.parse(trimmed)
        if (!isRecord(item) || !isRecord(item.request)) continue
        if (Number.isFinite(item.expires_at) && item.expires_at <= now) continue
        kept.push(item)
      } catch {
        // skip corrupted line
      }
    }
    return kept
  }

  writeAll(items) {
    if (!this.filePath) return
    const dir = dirname(this.filePath)
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    const bounded = items.slice(-this.maxEntries)
    const body = bounded.map(item => JSON.stringify(item)).join('\n') + (bounded.length > 0 ? '\n' : '')
    const tmp = `${this.filePath}.${process.pid}.${Date.now()}.tmp`
    writeFileSync(tmp, body, { encoding: 'utf8', mode: 0o600 })
    renameSync(tmp, this.filePath)
  }

  enqueue(flagRequests, { now = Date.now() } = {}) {
    if (!Array.isArray(flagRequests) || flagRequests.length === 0) return 0
    const existing = this.readAll(now)
    const byKey = new Map()
    for (const item of existing) {
      const key = `${item.request.target_id}\0${item.request.species}`
      byKey.set(key, item)
    }
    let added = 0
    for (const req of flagRequests) {
      if (!req || typeof req.target_id !== 'string' || typeof req.species !== 'string') continue
      const ttlMs = Number.isFinite(req.ttl_ms) && req.ttl_ms > 0 ? req.ttl_ms : 60 * 60 * 1_000
      const key = `${req.target_id}\0${req.species}`
      const prev = byKey.get(key)
      const strength = prev ? Math.max(Number(prev.request.strength ?? 0), Number(req.strength ?? 1)) : req.strength
      byKey.set(key, {
        queued_at: now,
        expires_at: now + ttlMs,
        request: { ...req, strength },
      })
      added += 1
    }
    this.writeAll(Array.from(byKey.values()))
    return added
  }

  depth(now = Date.now()) {
    return this.readAll(now).length
  }
}

/**
 * Core Host service that handles attention events, queries Stet, applies or queues
 * epigenetic flags, and tracks concise telemetry for the DSH HUD.
 */
export function createFocusMonitorService({
  socketPath,
  queuePath,
  rpcCall,
  now = () => Date.now(),
  logger = console,
  searchLimit = DEFAULT_SEARCH_LIMIT,
  minScore = DEFAULT_MIN_SCORE,
} = {}) {
  const invoke = typeof rpcCall === 'function'
    ? rpcCall
    : (method, params, opts) => callStetDaemon(socketPath, method, params, opts)

  const queue = queuePath ? new FocusFlagQueue(queuePath) : null
  const dedup = new AttentionDedupGate()
  const recentEvents = []
  let flagRpcSupported = null // null = unknown, true = live, false = not yet exposed on daemon
  let lastSurface = 'idle'
  let lastActivityAt = 0
  const stats = {
    received: 0,
    deduped: 0,
    matchedEvents: 0,
    flagsApplied: 0,
    flagsQueued: 0,
    queueDrained: 0,
  }

  async function applyOrQueueFlags(flagRequests, currentNow) {
    let appliedCount = 0
    let queuedCount = 0
    if (flagRequests.length === 0) return { appliedCount, queuedCount }

    stats.matchedEvents += 1
    const toQueue = []
    for (let i = 0; i < flagRequests.length; i += 1) {
      const req = flagRequests[i]
      try {
        await invoke('set_memome_flag', req)
        flagRpcSupported = true
        appliedCount += 1
      } catch (err) {
        if (isUnknownMethodError(err)) {
          flagRpcSupported = false
          toQueue.push(...flagRequests.slice(i))
          break
        }
        logger?.warn?.('[focus-monitor] set_memome_flag error:', err?.message || err)
        toQueue.push(...flagRequests.slice(i))
        break
      }
    }

    if (toQueue.length > 0 && queue) {
      queuedCount = queue.enqueue(toQueue, { now: currentNow })
      stats.flagsQueued += queuedCount
    }
    stats.flagsApplied += appliedCount

    if (appliedCount > 0 && queue && queue.depth(currentNow) > 0) {
      void drainQueue().catch(() => {})
    }
    return { appliedCount, queuedCount }
  }

  async function drainQueue() {
    if (!queue) return { drained: 0, remaining: 0, flagRpcSupported }
    const currentNow = now()
    const items = queue.readAll(currentNow)
    if (items.length === 0) return { drained: 0, remaining: 0, flagRpcSupported }

    let drained = 0
    const remaining = []
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i]
      const remainingTtl = Math.max(60_000, item.expires_at - currentNow)
      try {
        await invoke('set_memome_flag', { ...item.request, ttl_ms: remainingTtl })
        flagRpcSupported = true
        drained += 1
      } catch (err) {
        if (isUnknownMethodError(err)) {
          flagRpcSupported = false
          remaining.push(...items.slice(i))
          break
        }
        remaining.push(...items.slice(i))
        break
      }
    }
    if (drained > 0 || remaining.length !== items.length) {
      try { queue.writeAll(remaining) } catch (err) { logger?.warn?.('[focus-monitor] queue write failed:', err) }
    }
    stats.queueDrained += drained
    return { drained, remaining: remaining.length, flagRpcSupported }
  }

  async function handleAttention(body) {
    const currentNow = now()
    stats.received += 1

    const rawSurface = body?.surface
    const rawTrigger = body?.trigger
    const surface = rawSurface === undefined ? 'reader' : rawSurface
    const trigger = rawTrigger === undefined ? 'highlight' : rawTrigger
    const host = typeof body?.host === 'string' && body.host.trim() ? body.host.trim() : 'dsh'
    const dwellMs = Number.isFinite(body?.dwellMs) && body.dwellMs >= 0 ? Math.round(body.dwellMs) : 0
    const rawText = typeof body?.text === 'string' ? body.text : ''

    if (!isValidSurface(surface) || !isValidTrigger(trigger) || surface === 'menu') {
      return {
        surface: String(surface),
        trigger: String(trigger),
        skipped: 'unsupported_surface_or_trigger',
        matchedMemes: [],
        appliedCount: 0,
        queuedCount: 0,
        flagRpcSupported,
        queueDepth: queue ? queue.depth(currentNow) : 0,
      }
    }

    lastSurface = surface
    lastActivityAt = currentNow

    if (surface === 'idle') {
      return {
        surface,
        trigger,
        skipped: 'idle',
        matchedMemes: [],
        appliedCount: 0,
        queuedCount: 0,
        flagRpcSupported,
        queueDepth: queue ? queue.depth(currentNow) : 0,
      }
    }

    const gate = dedup.shouldAllow({ surface, trigger, text: rawText, now: currentNow })
    if (!gate.allow) {
      stats.deduped += 1
      return {
        surface,
        trigger,
        skipped: gate.reason,
        matchedMemes: [],
        appliedCount: 0,
        queuedCount: 0,
        flagRpcSupported,
        queueDepth: queue ? queue.depth(currentNow) : 0,
      }
    }

    const query = normalizeAttentionText(rawText)
    let searchResult
    try {
      searchResult = await invoke('search_field', {
        query,
        kinds: ['meme', 'motif'],
        limit: searchLimit,
        min_score: minScore,
      })
    } catch (err) {
      return {
        surface,
        trigger,
        skipped: 'vault_unavailable',
        error: err.message,
        matchedMemes: [],
        appliedCount: 0,
        queuedCount: 0,
        flagRpcSupported,
        queueDepth: queue ? queue.depth(currentNow) : 0,
      }
    }

    dedup.record(gate.fingerprint, currentNow)
    const hits = Array.isArray(searchResult?.items) ? searchResult.items : []
    const { matchedMemes, flagRequests } = planMemomeFlags({
      host,
      surface,
      trigger,
      dwellMs,
      text: query,
      hits,
      minScore,
      maxMemes: searchLimit,
    })

    const { appliedCount, queuedCount } = await applyOrQueueFlags(flagRequests, currentNow)

    const summary = {
      at: currentNow,
      host,
      surface,
      trigger,
      dwellMs,
      excerpt: query.length > 96 ? `${query.slice(0, 93)}...` : query,
      matchedMemes,
      appliedCount,
      queuedCount,
    }
    if (matchedMemes.length > 0 || trigger === 'highlight') {
      recentEvents.unshift(summary)
      if (recentEvents.length > DEFAULT_MAX_RECENT_EVENTS) {
        recentEvents.length = DEFAULT_MAX_RECENT_EVENTS
      }
    }

    return {
      ...summary,
      skipped: null,
      flagRpcSupported,
      queueDepth: queue ? queue.depth(currentNow) : 0,
    }
  }

  async function getStatus() {
    const currentNow = now()
    let vaultReachable = false
    let vaultInfo = null
    try {
      vaultInfo = await invoke('health', {}, { timeoutMs: 3_000 })
      vaultReachable = true
    } catch {
      vaultReachable = false
    }
    return {
      socketPath,
      queuePath: queuePath || null,
      vaultReachable,
      vaultInfo,
      flagRpcSupported,
      queueDepth: queue ? queue.depth(currentNow) : 0,
      lastSurface,
      lastActivityAt,
      stats: { ...stats },
      recentEvents: recentEvents.slice(0, 12),
    }
  }

  return {
    handleAttention,
    drainQueue,
    getStatus,
  }
}

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
    },
  })
}

async function readJsonBody(req, maxBytes = DEFAULT_MAX_BODY_BYTES) {
  let total = 0
  const chunks = []
  for await (const chunk of req) {
    const buf = typeof chunk === 'string' ? Buffer.from(chunk, 'utf8') : chunk
    total += buf.length
    if (total > maxBytes) {
      const err = new Error('Request body too large.')
      err.code = 'body_too_large'
      throw err
    }
    chunks.push(buf)
  }
  const text = Buffer.concat(chunks).toString('utf8').trim()
  if (!text) return {}
  try {
    const parsed = JSON.parse(text)
    if (!isRecord(parsed)) throw new Error('Body must be a JSON object.')
    return parsed
  } catch (err) {
    const bad = new Error(`Invalid JSON body: ${err.message}`)
    bad.code = 'invalid_json'
    throw bad
  }
}

async function sendNodeResponse(res, response) {
  res.statusCode = response.status
  response.headers.forEach((value, key) => {
    res.setHeader(key, value)
  })
  const buf = Buffer.from(await response.arrayBuffer())
  res.end(buf)
}

function isSameOrigin(req) {
  const headers = req?.headers ?? {}
  const secFetchSite = String(headers['sec-fetch-site'] || '').trim().toLowerCase()
  if (secFetchSite && secFetchSite !== 'same-origin' && secFetchSite !== 'none') {
    return false
  }
  const origin = headers.origin
  if (!origin) return true
  const host = headers.host
  if (!host) return false
  try {
    return new URL(String(origin)).host.toLowerCase() === String(host).toLowerCase()
  } catch {
    return false
  }
}

export async function invokeStetHostCall(hostCall, method, params) {
  const res = await hostCall(method, params)
  if (res && res.ok === true) {
    return res.value
  }
  const code = res?.error?.code || 'rpc_error'
  const message = res?.error?.message || `stetHost rejected ${method}`
  const err = new Error(message)
  err.code = code
  throw err
}

export function apply(ctx, config = {}) {
  const profile = ctx.get?.('profileContext')
  const profileDir = typeof profile?.dir === 'string' && profile.dir.length > 0 ? profile.dir : undefined
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console

  const fallbackSocketPath = resolveStetSocketPath({ config, profileDir })
  const resolveLiveSocketPath = () => {
    const host = ctx.get?.('stetHost')
    const fromHost = typeof host?.getSocketPath === 'function' ? host.getSocketPath() : null
    return (typeof fromHost === 'string' && fromHost.trim()) ? fromHost.trim() : fallbackSocketPath
  }
  const queuePath = resolveQueuePath({ config })
  const service = createFocusMonitorService({
    socketPath: fallbackSocketPath,
    rpcCall: (method, params, opts) => {
      const host = ctx.get?.('stetHost')
      if (typeof host?.hostCall === 'function') {
        return invokeStetHostCall(host.hostCall, method, params)
      }
      return callStetDaemon(resolveLiveSocketPath(), method, params, opts)
    },
    queuePath,
    logger,
    searchLimit: Number.isInteger(config.searchLimit) ? config.searchLimit : DEFAULT_SEARCH_LIMIT,
    minScore: Number.isFinite(config.minScore) ? config.minScore : DEFAULT_MIN_SCORE,
  })

  const mountRoute = (targetCtx, webServer) => {
    if (!webServer || typeof webServer.register !== 'function') return
    const registerEffect = typeof targetCtx?.effect === 'function'
      ? targetCtx.effect.bind(targetCtx)
      : (fn) => fn()
    registerEffect(() => webServer.register({
      kind: 'exact',
      path: API_PATH,
      auth: 'required',
      handler: async (req, res, peer) => {
        if (peer?.principal?.kind !== 'owner') {
          await sendNodeResponse(res, jsonResponse({
            ok: false,
            error: { code: 'forbidden', message: 'Owner access is required.' },
          }, 403))
          return
        }
        const method = String(req.method || 'GET').toUpperCase()
        try {
          if (method === 'GET') {
            const value = await service.getStatus()
            await sendNodeResponse(res, jsonResponse({ ok: true, value }))
            return
          }
          if (method !== 'POST') {
            await sendNodeResponse(res, jsonResponse({
              ok: false,
              error: { code: 'method_not_allowed', message: 'Only GET and POST are supported.' },
            }, 405))
            return
          }
          if (!isSameOrigin(req)) {
            await sendNodeResponse(res, jsonResponse({
              ok: false,
              error: { code: 'forbidden', message: 'Cross-origin requests are not allowed.' },
            }, 403))
            return
          }
          const body = await readJsonBody(req)
          const action = typeof body.action === 'string' ? body.action : 'attention'
          if (action === 'status') {
            const value = await service.getStatus()
            await sendNodeResponse(res, jsonResponse({ ok: true, value }))
            return
          }
          if (action === 'flush') {
            const value = await service.drainQueue()
            await sendNodeResponse(res, jsonResponse({ ok: true, value }))
            return
          }
          if (action === 'attention') {
            const value = await service.handleAttention(body)
            await sendNodeResponse(res, jsonResponse({ ok: true, value }))
            return
          }
          await sendNodeResponse(res, jsonResponse({
            ok: false,
            error: { code: 'invalid_action', message: `Unknown focus-monitor action: ${action}` },
          }, 400))
        } catch (err) {
          const status = err?.code === 'body_too_large' ? 413
            : err?.code === 'invalid_json' ? 400
              : 500
          await sendNodeResponse(res, jsonResponse({
            ok: false,
            error: { code: err?.code || 'internal', message: err?.message || 'Focus monitor request failed.' },
          }, status))
        }
      },
    }), 'focus-monitor: web route')
  }

  // Opportunistically drain any queued flags shortly after startup.
  const startupTimer = setTimeout(() => {
    void service.drainQueue().catch(() => {})
  }, 2_500)
  if (typeof startupTimer.unref === 'function') startupTimer.unref()
  ctx.effect?.(() => () => clearTimeout(startupTimer), 'focus-monitor: startup drain timer')

  if (typeof ctx.inject === 'function') {
    ctx.inject(['webServer'], (webCtx) => {
      const ws = webCtx.webServer ?? webCtx.get?.('webServer')
      mountRoute(webCtx, ws)
    })
  } else {
    mountRoute(ctx, ctx.get?.('webServer'))
  }
}
