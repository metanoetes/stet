// Host-side semantic-lineage orchestrator for Stet WP4.
//
// Calls the sidecar's host-only lineagePrepare/lineageCommit RPCs around one optional DSH `llm`
// classification. It never writes prose; only a validated immutable lineage row can result.

import { callActiveModel, resolveActiveRoute } from './active-llm.js'

export const LINEAGE_TIMEOUT_MS = 15_000
export const LINEAGE_MAX_TOKENS = 700

const LINEAGE_KINDS = [
  'tone_shift',
  'abandoned_branch',
  'ai_rejection',
  'structural_cut',
  'refinement',
]
const MAX_TEXT_CHARS = 8_000
const MAX_BURST_JSON_CHARS = 12_000

function boundText(value, max) {
  if (typeof value !== 'string') return ''
  return value.length <= max ? value : value.slice(0, max)
}

function sanitizeRequest(request) {
  const src = request && typeof request === 'object' ? request : {}
  return {
    post_id: boundText(src.post_id, 256),
    node_id: boundText(src.node_id, 256),
    burst_id: typeof src.burst_id === 'number' && Number.isSafeInteger(src.burst_id) ? src.burst_id : null,
    tx_id: typeof src.tx_id === 'number' && Number.isSafeInteger(src.tx_id) ? src.tx_id : null,
    before_text: boundText(src.before_text, MAX_TEXT_CHARS),
    after_text: boundText(src.after_text, MAX_TEXT_CHARS),
    burst_json: boundText(src.burst_json, MAX_BURST_JSON_CHARS),
  }
}

function safeLog(logger, level, ...args) {
  try {
    logger?.[level]?.(...args)
  } catch {
    // Logging must not reject background work.
  }
}

function formatError(error, fallback) {
  if (typeof error === 'string') {
    const text = error.trim()
    if (text.length > 0) return text
  }
  if (error instanceof Error) {
    const text = typeof error.message === 'string' ? error.message.trim() : ''
    if (text.length > 0) return text
    if (typeof error.name === 'string' && error.name.trim().length > 0) return error.name
  }
  if (error && typeof error === 'object') {
    const code = typeof error.code === 'string' ? error.code.trim() : ''
    const message = typeof error.message === 'string' ? error.message.trim() : ''
    if (code.length > 0 && message.length > 0) return `${code}: ${message}`
    if (message.length > 0) return message
    if (code.length > 0) return code
  }
  return fallback
}

function isUsableRoute(route) {
  return Boolean(
    route &&
      typeof route === 'object' &&
      typeof route.provider === 'string' &&
      route.provider.trim().length > 0 &&
      typeof route.model === 'string' &&
      route.model.trim().length > 0,
  )
}

function positiveFinite(value, fallback) {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : fallback
}

function positiveSafeInt(value, fallback) {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : fallback
}

function sanitizeBurstIds(ids) {
  if (!Array.isArray(ids)) return []
  const out = []
  const seen = new Set()
  for (const id of ids) {
    if (typeof id !== 'number' || !Number.isSafeInteger(id) || seen.has(id)) continue
    seen.add(id)
    out.push(id)
    if (out.length >= 64) break
  }
  return out
}

/** Build the deterministic raw-JSON classification prompt from one bounded request. */
export function buildLineagePrompt(request) {
  const safe = sanitizeRequest(request)
  const system = [
    'You are Stet semantic lineage, a bounded classifier for one high-friction burst. Never write or rewrite post text.',
    'Return exactly one raw JSON object, with no prose and no markdown code fences, in one of these two shapes:',
    '{"action":"lineage","kind":"' + LINEAGE_KINDS.join('"|"') + '","summary":"<one concise sentence>","detail":<optional JSON object>}',
    '{"action":"NO_OP","reason":"<one concise sentence>"}',
    'Unknown fields, unknown kinds, an empty summary/reason, mixed actions, or malformed detail fail closed.',
    'Use only the bounded evidence below. Do not invent facts or leak anything outside it.',
  ].join('\n')
  const user = [
    'Classify this burst. Allowed kinds: ' + LINEAGE_KINDS.join(', ') + '.',
    `Post: ${safe.post_id}`,
    `Node: ${safe.node_id}`,
    `Burst id: ${safe.burst_id ?? ''}`,
    `Transaction id: ${safe.tx_id ?? ''}`,
    'Before text:',
    '<<<BEFORE_TEXT',
    safe.before_text,
    'BEFORE_TEXT>>>',
    'After text:',
    '<<<AFTER_TEXT',
    safe.after_text,
    'AFTER_TEXT>>>',
    'Burst snapshot JSON:',
    '<<<BURST_JSON',
    safe.burst_json,
    'BURST_JSON>>>',
    'Return raw JSON only, with no prose and no markdown code fence.',
  ].join('\n')
  return { system, user }
}

/**
 * Single-flight-per-post semantic classifier coordinator. It never retries a burst in this call.
 */
export function createLineageOrchestrator({
  hostCall,
  llm,
  agentDefaultModel,
  config = {},
  logger = console,
  callModel = callActiveModel,
  resolveRoute = resolveActiveRoute,
  timeoutMs = LINEAGE_TIMEOUT_MS,
  maxTokens = LINEAGE_MAX_TOKENS,
} = {}) {
  if (typeof hostCall !== 'function') {
    throw new TypeError('createLineageOrchestrator requires a hostCall function')
  }
  const effectiveTimeoutMs = positiveFinite(timeoutMs, LINEAGE_TIMEOUT_MS)
  const effectiveMaxTokens = positiveSafeInt(maxTokens, LINEAGE_MAX_TOKENS)
  const inFlight = new Map()
  const pendingEntries = new Set()
  let disposed = false

  async function safeHostCall(method, params) {
    try {
      const response = await hostCall(method, params)
      if (response && typeof response === 'object' && response.ok === true) {
        return { ok: true, value: response.value }
      }
      const error = response && typeof response === 'object' ? response.error : undefined
      safeLog(logger, 'warn', `[stet] lineage ${method} failed:`, error ?? response)
      return {
        ok: false,
        error: error ?? { code: 'invalid_response', message: `${method} returned an invalid envelope` },
      }
    } catch (error) {
      safeLog(logger, 'warn', `[stet] lineage ${method} threw:`, error)
      return { ok: false, error: { code: 'host_error', message: formatError(error, `${method} threw`) } }
    }
  }

  async function safeInvokeModel(options) {
    try {
      const result = await callModel(options)
      if (result && typeof result === 'object' && result.ok === true && typeof result.text === 'string') {
        return { ok: true, text: result.text }
      }
      const error = result && typeof result === 'object' ? result.error : undefined
      return { ok: false, error: formatError(error, 'model call failed') }
    } catch (error) {
      safeLog(logger, 'warn', '[stet] lineage model call threw:', error)
      return { ok: false, error: formatError(error, 'model call threw') }
    }
  }

  async function runOne(postId, burstId, route, signal) {
    let token = null
    try {
      const prepared = await safeHostCall('lineagePrepare', { post_id: postId, burst_id: burstId })
      if (disposed || signal.aborted || !prepared.ok) return
      const value = prepared.value
      if (!value || value.eligible !== true) return
      token = typeof value.token === 'string' && value.token.length > 0 ? value.token : null
      if (token === null) {
        safeLog(logger, 'warn', '[stet] lineagePrepare returned eligible without a token')
        return
      }
      const result = await safeInvokeModel({
        llm,
        route,
        prompt: buildLineagePrompt(value.request),
        maxTokens: effectiveMaxTokens,
        timeoutMs: effectiveTimeoutMs,
        signal,
      })
      if (disposed || signal.aborted) return
      const params = result.ok
        ? { token, raw_reply: result.text }
        : { token, transport_error: result.error }
      await safeHostCall('lineageCommit', params)
    } finally {
      if (token !== null) await safeHostCall('lineageAbort', { token })
    }
  }

  async function runBursts(postId, burstIds, route, signal) {
    for (const burstId of burstIds) {
      if (disposed || signal.aborted) return
      await runOne(postId, burstId, route, signal)
    }
  }

  function enqueueBursts(postId, burstIds) {
    if (disposed) return false
    if (typeof postId !== 'string' || postId.trim().length === 0) return false
    if (!Array.isArray(burstIds) || burstIds.length === 0) return false
    if (inFlight.has(postId)) return false
    const validBursts = sanitizeBurstIds(burstIds)
    if (validBursts.length === 0) return false

    let route = null
    try {
      route = resolveRoute({ llm, agentDefaultModel, config, stage: 'lineage' })
    } catch (error) {
      safeLog(logger, 'warn', '[stet] failed to resolve lineage route:', error)
      return false
    }
    if (!isUsableRoute(route)) return false

    const controller = new AbortController()
    const entry = { controller, promise: null }
    inFlight.set(postId, entry)
    pendingEntries.add(entry)
    entry.promise = (async () => {
      try {
        await runBursts(postId, validBursts, route, controller.signal)
      } catch (error) {
        safeLog(logger, 'warn', '[stet] lineage orchestrator run failed:', error)
      } finally {
        if (inFlight.get(postId) === entry) inFlight.delete(postId)
        pendingEntries.delete(entry)
      }
    })()
    return true
  }

  function cancelPost(postId) {
    const entry = inFlight.get(postId)
    if (!entry || entry.controller.signal.aborted) return false
    entry.controller.abort('user_edited')
    return true
  }

  function drain() {
    if (pendingEntries.size === 0) return Promise.resolve()
    return Promise.allSettled(Array.from(pendingEntries, (entry) => entry.promise)).then(() => undefined)
  }

  function dispose() {
    disposed = true
    for (const entry of inFlight.values()) {
      if (!entry.controller.signal.aborted) entry.controller.abort('disposed')
    }
    return drain()
  }

  return {
    enqueueBursts,
    cancelPost,
    dispose,
    drain,
    get activeCount() { return inFlight.size },
    get disposed() { return disposed },
  }
}
