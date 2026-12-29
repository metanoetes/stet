// Shared HTTP JSON-RPC handler helper for `@stet/dsh-core` (`/api/stet-v8`).

export const DEFAULT_MAX_BODY_BYTES = 4 * 1024 * 1024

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
        body = errorEnvelope('method_not_allowed', 'Use POST for /api/stet-v8.')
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
