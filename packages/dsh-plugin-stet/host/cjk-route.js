// `POST /api/stet-cjk` — Authenticated local Host route for Stet CJK phrase grouping,
// tone-marked pinyin, offline dictionary lookup, personal overrides, and optional Tier 3
// LLM gloss fallback (strictly using Stet's `compile` model slot; never hijacking foreground chat).

import { createCjkLexicon, hasCjkText, isCjkRune } from './cjk-lexicon.js'

export const STET_CJK_API_PATH = '/api/stet-cjk'
export const DEFAULT_MAX_CJK_BODY_BYTES = 2 * 1024 * 1024
export const MAX_ANNOTATE_TEXTS = 128
export const MAX_ANNOTATE_TEXT_LEN = 8192
export const MAX_FALLBACK_WORD_RUNES = 16
export const DEFAULT_FALLBACK_TIMEOUT_MS = 12_000

export const CJK_METHODS = Object.freeze([
  'annotate',
  'gloss_fallback',
  'pin_override',
  'clear_fallback',
])

const METHOD_SET = new Set(CJK_METHODS)

class CjkApiError extends Error {
  constructor(code, message, status = 400) {
    super(message)
    this.name = 'CjkApiError'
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

async function readBody(req, maxBytes) {
  const chunks = []
  let total = 0
  for await (const chunk of req) {
    const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    total += buf.length
    if (total > maxBytes) {
      throw new CjkApiError('body_too_large', 'CJK request body exceeds size limit.', 413)
    }
    chunks.push(buf)
  }
  return Buffer.concat(chunks).toString('utf8')
}

function stripJsonFences(raw) {
  const trimmed = String(raw || '').trim()
  const fenced = trimmed.match(/^```(?:json)?\s*([\s\S]*?)\s*```$/i)
  const candidate = fenced ? fenced[1].trim() : trimmed
  const first = candidate.indexOf('{')
  const last = candidate.lastIndexOf('}')
  if (first !== -1 && last > first) {
    return candidate.slice(first, last + 1)
  }
  return candidate
}

/** Validate and normalize an LLM gloss JSON response. */
export function parseLlmGlossReply(rawText) {
  const cleaned = stripJsonFences(rawText)
  let obj
  try {
    obj = JSON.parse(cleaned)
  } catch {
    return null
  }
  if (!isRecord(obj)) return null
  const gloss = typeof obj.gloss === 'string' ? obj.gloss.replace(/\s+/g, ' ').trim() : ''
  const pinyin = typeof obj.pinyin === 'string' ? obj.pinyin.replace(/\s+/g, ' ').trim() : ''
  if (!gloss || gloss.length < 2) return null
  return {
    pinyin: pinyin.slice(0, 120) || null,
    gloss: gloss.slice(0, 160),
  }
}

/**
 * Pure RPC dispatcher for `/api/stet-cjk` methods (testable without HTTP server).
 */
export function createCjkApiHandler({
  lexicon = null,
  lexiconPath = null,
  lexiconData = null,
  userDataDir = null,
  resolveCompileRoute = null,
  callModel = null,
  timeoutMs = DEFAULT_FALLBACK_TIMEOUT_MS,
  logger = console,
} = {}) {
  const engine = lexicon || createCjkLexicon({ lexiconPath, lexiconData, userDataDir })
  const inflightFallbacks = new Map()

  async function handleAnnotate(params) {
    const texts = params.texts
    if (!Array.isArray(texts)) {
      throw new CjkApiError('invalid_params', 'params.texts must be an array of strings.', 400)
    }
    if (texts.length > MAX_ANNOTATE_TEXTS) {
      throw new CjkApiError('invalid_params', `params.texts exceeds max batch size (${MAX_ANNOTATE_TEXTS}).`, 400)
    }
    const clean = texts.map((item) => {
      if (typeof item !== 'string') {
        throw new CjkApiError('invalid_params', 'every entry in params.texts must be a string.', 400)
      }
      return item.length > MAX_ANNOTATE_TEXT_LEN ? item.slice(0, MAX_ANNOTATE_TEXT_LEN) : item
    })
    return engine.annotateBatch(clean)
  }

  async function handleGlossFallback(params) {
    const rawWord = typeof params.word === 'string' ? params.word.trim() : ''
    const runes = Array.from(rawWord)
    if (runes.length === 0 || runes.length > MAX_FALLBACK_WORD_RUNES || !runes.some(isCjkRune)) {
      throw new CjkApiError('invalid_params', 'params.word must be a non-empty CJK word or phrase (<= 16 chars).', 400)
    }
    const force = params.force === true
    const context = typeof params.context === 'string'
      ? params.context.replace(/\s+/g, ' ').trim().slice(0, 240)
      : ''

    // Check Tiers 1 -> 2 -> 3 unless force-retrying a Tier 3 entry.
    const existing = engine.lookupWord(rawWord)
    if (existing && !(force && existing.source === 'llm')) {
      return {
        available: true,
        cached: true,
        ...existing,
      }
    }

    if (typeof resolveCompileRoute !== 'function' || typeof callModel !== 'function') {
      return { available: false, reason: 'fallback_unconfigured' }
    }

    const route = resolveCompileRoute()
    if (!route || !route.provider || !route.model) {
      return { available: false, reason: 'no_compile_model' }
    }

    const inflightKey = `${rawWord}|${force ? '1' : '0'}`
    if (inflightFallbacks.has(inflightKey)) {
      return inflightFallbacks.get(inflightKey)
    }

    const run = (async () => {
      const modelLabel = `${route.provider}/${route.model}`
      const prompt = {
        system: [
          'You are a precise classical and modern Chinese lexicographer.',
          'Given a Chinese word or phrase (and optional short context), respond ONLY with strict JSON:',
          '{"pinyin":"tone-marked pinyin with spaces between syllables","gloss":"concise English meaning <= 90 chars"}',
          'Do not invent folk etymologies. Prefer the classical or philosophical meaning when context indicates classical Chinese.',
        ].join(' '),
        user: context
          ? `Phrase: ${rawWord}\nContext: ${context}`
          : `Phrase: ${rawWord}`,
      }

      const res = await callModel({
        route,
        prompt,
        maxTokens: 180,
        timeoutMs,
      })

      if (!res || res.ok !== true) {
        logger?.warn?.('[stet-cjk] LLM gloss fallback failed:', res?.error || 'unknown error')
        return {
          available: false,
          reason: 'llm_error',
          message: res?.error || 'LLM gloss lookup failed.',
        }
      }

      const parsed = parseLlmGlossReply(res.text)
      if (!parsed) {
        return {
          available: false,
          reason: 'invalid_llm_output',
          message: 'Model did not return valid JSON gloss.',
        }
      }

      // Persist to Tier 3 offline cache (never overwriting Tier 1 or Tier 2).
      const saved = engine.saveLlmCacheEntry({
        word: rawWord,
        pinyin: parsed.pinyin || '',
        gloss: parsed.gloss,
        model: modelLabel,
      })

      return {
        available: true,
        cached: false,
        word: rawWord,
        pinyin: saved.pinyin,
        gloss: saved.gloss,
        source: 'llm',
        model: saved.model,
        detail: saved.model ? `AI · ${saved.model}` : 'AI',
      }
    })().finally(() => {
      inflightFallbacks.delete(inflightKey)
    })

    inflightFallbacks.set(inflightKey, run)
    return run
  }

  async function handlePinOverride(params) {
    const word = typeof params.word === 'string' ? params.word.trim() : ''
    const gloss = typeof params.gloss === 'string' ? params.gloss.trim() : ''
    const pinyin = typeof params.pinyin === 'string' ? params.pinyin.trim() : ''
    if (!word || !hasCjkText(word) || Array.from(word).length > MAX_FALLBACK_WORD_RUNES) {
      throw new CjkApiError('invalid_params', 'params.word must be a valid CJK phrase.', 400)
    }
    if (!gloss || gloss.length > 240) {
      throw new CjkApiError('invalid_params', 'params.gloss must be a non-empty string (<= 240 chars).', 400)
    }
    const saved = engine.savePersonalOverride({ word, pinyin, gloss })
    // Also evict any stale Tier 3 entry so personal override is cleanly authoritative.
    engine.clearLlmCacheEntry(word)
    return {
      word,
      pinyin: saved.pinyin,
      gloss: saved.gloss,
      source: 'personal',
      detail: 'personal override',
    }
  }

  async function handleClearFallback(params) {
    const word = typeof params.word === 'string' ? params.word.trim() : ''
    if (!word || Array.from(word).length > MAX_FALLBACK_WORD_RUNES) {
      throw new CjkApiError('invalid_params', 'params.word is required.', 400)
    }
    const scope = params.scope === 'personal' ? 'personal' : 'llm'
    const removed = scope === 'personal'
      ? engine.clearPersonalOverride(word)
      : engine.clearLlmCacheEntry(word)
    return { word, scope, removed }
  }

  return async function call(method, params = {}) {
    if (typeof method !== 'string' || !METHOD_SET.has(method)) {
      return errorEnvelope('unknown_method', `Unknown CJK method: ${String(method)}`)
    }
    const safeParams = isRecord(params) ? params : {}
    try {
      let value
      if (method === 'annotate') value = await handleAnnotate(safeParams)
      else if (method === 'gloss_fallback') value = await handleGlossFallback(safeParams)
      else if (method === 'pin_override') value = await handlePinOverride(safeParams)
      else if (method === 'clear_fallback') value = await handleClearFallback(safeParams)
      return { ok: true, value }
    } catch (error) {
      if (error instanceof CjkApiError) {
        return errorEnvelope(error.code, error.message)
      }
      logger?.warn?.('[stet-cjk] RPC error:', error)
      return errorEnvelope('internal', error?.message || 'CJK lexicon operation failed.')
    }
  }
}

export function createCjkHttpHandler({ call, maxBodyBytes = DEFAULT_MAX_CJK_BODY_BYTES, logger = console }) {
  if (typeof call !== 'function') throw new TypeError('createCjkHttpHandler requires a call function')

  return async function handle(req, res) {
    let status = 200
    let body
    try {
      const verb = String(req.method ?? '').toUpperCase()
      if (verb !== 'POST') {
        status = 405
        res.setHeader?.('allow', 'POST')
        body = errorEnvelope('method_not_allowed', 'Use POST for /api/stet-cjk.')
      } else if (!sameOrigin(req)) {
        status = 403
        body = errorEnvelope('origin', 'Cross-origin requests are not accepted.')
      } else {
        const text = await readBody(req, maxBodyBytes)
        let parsed
        try {
          parsed = JSON.parse(text)
        } catch {
          throw new CjkApiError('invalid_json', 'Request body must be valid JSON.', 400)
        }
        if (!isRecord(parsed) || typeof parsed.method !== 'string' || !parsed.method) {
          throw new CjkApiError('invalid_request', 'Request body must include a method string.', 400)
        }
        const params = parsed.params === undefined || parsed.params === null ? {} : parsed.params
        if (!isRecord(params)) {
          throw new CjkApiError('invalid_request', 'params must be a JSON object.', 400)
        }
        body = await call(parsed.method, params)
      }
    } catch (error) {
      if (error instanceof CjkApiError) {
        status = error.status
        body = errorEnvelope(error.code, error.message)
      } else {
        logger?.error?.('[stet-cjk] HTTP handler failed:', error)
        status = 500
        body = errorEnvelope('internal', 'The Stet CJK route could not complete that request.')
      }
    }
    try {
      res.writeHead(status, {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': 'no-store',
      })
      res.end(JSON.stringify(body))
    } catch (error) {
      logger?.warn?.('[stet-cjk] failed to write response:', error)
    }
  }
}

export function createCjkRoute({
  webServer,
  logger = console,
  maxBodyBytes = DEFAULT_MAX_CJK_BODY_BYTES,
  lexicon = null,
  lexiconPath = null,
  lexiconData = null,
  userDataDir = null,
  resolveCompileRoute = null,
  callModel = null,
  timeoutMs = DEFAULT_FALLBACK_TIMEOUT_MS,
} = {}) {
  if (!webServer || typeof webServer.register !== 'function') {
    throw new Error('createCjkRoute requires a DSH webServer service')
  }
  const call = createCjkApiHandler({
    lexicon,
    lexiconPath,
    lexiconData,
    userDataDir,
    resolveCompileRoute,
    callModel,
    timeoutMs,
    logger,
  })
  const handler = createCjkHttpHandler({ call, maxBodyBytes, logger })
  const unregister = webServer.register({
    kind: 'exact',
    path: STET_CJK_API_PATH,
    auth: 'required',
    handler,
  })

  let disposed = false
  let disposing = null
  function dispose() {
    if (disposing !== null) return disposing
    disposed = true
    disposing = Promise.resolve().then(() => {
      try {
        if (typeof unregister === 'function') unregister()
      } catch (error) {
        logger?.warn?.('[stet-cjk] failed to unregister route:', error)
      }
    })
    return disposing
  }

  return {
    call,
    handler,
    path: STET_CJK_API_PATH,
    dispose,
    get disposed() { return disposed },
  }
}
