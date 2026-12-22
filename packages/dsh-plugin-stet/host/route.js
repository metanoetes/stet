// `POST /api/stet` — the authenticated Host route that fronts one sidecar-owned Vault.
//
// The DSH Host plugin calls `createStetRoute` with the `webServer` service. The route has no
// imports from the DSH runtime, so the HTTP handler, envelope logic, and disposal can be tested
// with plain Node fakes.

import { SidecarClient, SidecarError, resolveSidecarBinary } from './sidecar.js'
import { resolveVaultSettings } from './vault.js'

export const STET_API_PATH = '/api/stet'
export const DEFAULT_MAX_BODY_BYTES = 4 * 1024 * 1024

// Browser-callable operations. `shutdown` is deliberately Host-only: disposing the plugin sends
// it directly to the sidecar rather than letting a request take the vault offline.
// `agentState` is the export projection the DSH read tools use: it omits posts inside a
// `vault_only` closure, pruned posts, and every Arrow touching either. `state` stays the local
// UI's unfiltered view. `search`, `walk` and `buildContext` are the schema-v7 retrieval reads the
// DSH tools `stet_search`, `stet_walk` and `stet_context` pass through; they read the same export
// projection inside the vault, so they are safe for the browser too. `rebuildSearchIndex` and the
// phase methods stay Host-only.
export const STET_METHODS = Object.freeze([
  'ping',
  'state',
  'agentState',
  'search',
  'walk',
  'buildContext',
  'createPost',
  'createEdge',
  'proposeEdge',
  'setEdgeStatus',
  'voteEdge',
  'recordEdgeWalk',
  'updatePost',
  'setActiveProfile',
  'acceptMarginCard',
  'dismissMarginCard',
  'reanalyzeTaste',
  'cueTurn',
  'prunePost',
  'ingestPulse',
])

const METHOD_SET = new Set(STET_METHODS)

class ApiError extends Error {
  constructor(code, message, status) {
    super(message)
    this.name = 'ApiError'
    this.code = code
    this.status = status
  }
}

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function errorEnvelope(code, message) {
  return { ok: false, error: { code, message } }
}

/** Wrap a `(method, params) => value` request function in the stable protocol envelope. */
export function createApiHandler({ request, logger = console, onAfterCall }) {
  if (typeof request !== 'function') throw new TypeError('createApiHandler requires a request function')

  return async function call(method, params) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A Stet method name is required.')
    }
    if (!METHOD_SET.has(method)) {
      return errorEnvelope('unknown_method', `Unknown Stet method: ${method}`)
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    try {
      const value = await request(method, normalized)
      if (typeof onAfterCall === 'function') {
        try {
          const result = onAfterCall(method, normalized, value)
          if (result && typeof result.then === 'function') {
            result.catch((error) => {
              logger?.warn?.('[stet] after-call hook failed:', error)
            })
          }
        } catch (error) {
          logger?.warn?.('[stet] after-call hook failed:', error)
        }
      }
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (error instanceof SidecarError || (isRecord(error) && typeof error.code === 'string' && typeof error.message === 'string')) {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet] host request failed:', error)
      return errorEnvelope('internal', 'The Stet host could not complete that request.')
    }
  }
}

async function readBody(req, maxBodyBytes) {
  const declared = Number(req.headers?.['content-length'])
  if (Number.isFinite(declared) && declared > maxBodyBytes) {
    throw new ApiError('body_too_large', 'Request body is too large.', 413)
  }
  const chunks = []
  let total = 0
  for await (const chunk of req) {
    const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    total += bytes.length
    if (total > maxBodyBytes) {
      throw new ApiError('body_too_large', 'Request body is too large.', 413)
    }
    chunks.push(bytes)
  }
  return Buffer.concat(chunks).toString('utf8')
}

function sameOrigin(req) {
  const origin = req.headers?.origin
  const host = req.headers?.['x-forwarded-host'] ?? req.headers?.host
  if (typeof origin !== 'string' || typeof host !== 'string') return true
  try {
    return new URL(origin).host === host
  } catch {
    return false
  }
}

/** Build the Node-style `(req, res)` handler used by a DSH webServer exact route. */
export function createStetHandler({ call, maxBodyBytes = DEFAULT_MAX_BODY_BYTES, logger = console }) {
  if (typeof call !== 'function') throw new TypeError('createStetHandler requires a call function')

  return async function handle(req, res) {
    let status = 200
    let body
    try {
      const method = String(req.method ?? '').toUpperCase()
      if (method !== 'POST') {
        status = 405
        res.setHeader?.('allow', 'POST')
        body = errorEnvelope('method_not_allowed', 'Use POST for /api/stet.')
      } else if (!sameOrigin(req)) {
        status = 403
        body = errorEnvelope('origin', 'Cross-origin requests are not accepted.')
      } else {
        const text = await readBody(req, maxBodyBytes)
        let parsed
        try {
          parsed = JSON.parse(text)
        } catch {
          throw new ApiError('invalid_json', 'Request body must be valid JSON.', 400)
        }
        if (!isRecord(parsed)) {
          throw new ApiError('invalid_request', 'Request body must be a JSON object.', 400)
        }
        if (typeof parsed.method !== 'string' || parsed.method.length === 0) {
          throw new ApiError('invalid_request', 'Request body needs a method string.', 400)
        }
        const params = parsed.params === undefined || parsed.params === null ? {} : parsed.params
        if (!isRecord(params)) {
          throw new ApiError('invalid_request', 'params must be a JSON object.', 400)
        }
        body = await call(parsed.method, params)
      }
    } catch (error) {
      if (error instanceof ApiError) {
        status = error.status
        body = errorEnvelope(error.code, error.message)
      } else {
        logger?.error?.('[stet] HTTP handler failed:', error)
        status = 500
        body = errorEnvelope('internal', 'The Stet host could not complete that request.')
      }
    }
    try {
      res.writeHead(status, {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': 'no-store',
      })
      res.end(JSON.stringify(body))
    } catch (error) {
      logger?.warn?.('[stet] failed to write the API response:', error)
    }
  }
}

/**
 * Resolve the vault/key/sidecar, lazily own one sidecar, and register the exact route.
 *
 * `request` is an optional test seam: when supplied it replaces the lazy sidecar entirely.
 * Disposal unregisters the route and kills the sidecar (sending `shutdown` first, then
 * SIGTERM/SIGKILL if the process does not exit).
 */
export function createStetRoute({
  webServer,
  config = {},
  env = process.env,
  profileDir,
  logger = console,
  request,
  maxBodyBytes = DEFAULT_MAX_BODY_BYTES,
  onAfterCall,
} = {}) {
  if (webServer === undefined || webServer === null || typeof webServer.register !== 'function') {
    throw new Error('createStetRoute requires a DSH webServer service')
  }

  const settings = resolveVaultSettings({ config: config ?? {}, env, profileDir })
  let sidecar = null

  let performRequest = request
  if (typeof performRequest !== 'function') {
    performRequest = async (method, params) => {
      if (sidecar === null) {
        const command = resolveSidecarBinary({ config: config ?? {}, env })
        sidecar = new SidecarClient({
          command,
          env: { ...env, STET_VAULT_DB: settings.vaultPath, STET_VAULT_KEY_HEX: settings.keyHex },
          logger,
        })
      }
      return sidecar.request(method, params)
    }
  }

  const call = createApiHandler({ request: performRequest, logger, onAfterCall })
  const handler = createStetHandler({ call, maxBodyBytes, logger })
  const unregister = webServer.register({
    kind: 'exact',
    path: STET_API_PATH,
    auth: 'required',
    handler,
  })

  let disposed = false
  let disposing = null

  // Host-only sidecar access. Unlike `call`, this deliberately bypasses METHOD_SET so the Host
  // orchestrator can use phase methods that a browser request must not reach.
  async function hostCall(method, params = {}) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A Stet method name is required.')
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    try {
      const value = await performRequest(method, normalized)
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (error instanceof SidecarError || (isRecord(error) && typeof error.code === 'string' && typeof error.message === 'string')) {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet] host call failed:', error)
      return errorEnvelope('internal', 'The Stet host could not complete that request.')
    }
  }
  function dispose() {
    if (disposing !== null) return disposing
    disposed = true
    disposing = (async () => {
      try {
        if (typeof unregister === 'function') unregister()
      } catch (error) {
        logger?.warn?.('[stet] failed to unregister the API route:', error)
      }
      if (sidecar !== null) await sidecar.dispose()
    })()
    return disposing
  }

  return {
    settings,
    call,
    hostCall,
    handler,
    path: STET_API_PATH,
    registration: unregister,
    dispose,
    get client() {
      return sidecar
    },
    get pid() {
      return sidecar?.pid ?? null
    },
    get disposed() {
      return disposed
    },
  }
}
