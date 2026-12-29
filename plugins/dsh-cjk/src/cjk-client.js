// Browser-side batched CJK annotation client, LRU cache, and user preference store.

export const CJK_API_PATH = '/api/stet-cjk'
export const CJK_PREFS_STORAGE_KEY = 'stet:cjk:prefs:v2'
const MAX_CACHE_ENTRIES = 2000
const MAX_BATCH_SIZE = 64
const BATCH_DELAY_MS = 16

const CJK_TEST_RE = /[\u3400-\u4DBF\u4E00-\u9FFF\uF900-\uFAFF]|\uD840[\uDC00-\uDFFF]|[\uD841-\uD868][\uDC00-\uDFFF]|\uD869[\uDC00-\uDEDF]/

export function hasCjk(text) {
  return typeof text === 'string' && text.length > 0 && CJK_TEST_RE.test(text)
}

export function isCjkRune(r) {
  if (!r) return false
  const cp = r.codePointAt(0)
  if (cp === undefined) return false
  return (
    (cp >= 0x3400 && cp <= 0x4dbf)
    || (cp >= 0x4e00 && cp <= 0x9fff)
    || (cp >= 0xf900 && cp <= 0xfaff)
    || (cp >= 0x20000 && cp <= 0x2fa1f)
  )
}

const TONE_MARKS = Object.freeze({
  ā: 1, ē: 1, ī: 1, ō: 1, ū: 1, ǖ: 1, Ā: 1, Ē: 1, Ī: 1, Ō: 1, Ū: 1, Ǖ: 1,
  á: 2, é: 2, í: 2, ó: 2, ú: 2, ǘ: 2, Á: 2, É: 2, Í: 2, Ó: 2, Ú: 2, Ǘ: 2,
  ǎ: 3, ě: 3, ǐ: 3, ǒ: 3, ǔ: 3, ǚ: 3, Ǎ: 3, Ě: 3, Ǐ: 3, Ǒ: 3, Ǔ: 3, Ǚ: 3,
  à: 4, è: 4, ì: 4, ò: 4, ù: 4, ǜ: 4, À: 4, È: 4, Ì: 4, Ò: 4, Ù: 4, Ǜ: 4,
})

const PLAIN_VOWELS = new Set(['a', 'e', 'i', 'o', 'u', 'ü', 'A', 'E', 'I', 'O', 'U', 'Ü'])

/** Derive Mandarin tone (1-4), 0 (neutral), or null from tone-marked or numeric pinyin. */
export function toneOf(syllable) {
  if (typeof syllable !== 'string' || !syllable) return null
  const num = syllable.match(/[1-5]/)
  if (num) {
    const d = Number(num[0])
    return d === 5 ? 0 : d
  }
  for (const ch of syllable) {
    if (TONE_MARKS[ch] !== undefined) return TONE_MARKS[ch]
  }
  for (const ch of syllable) {
    if (PLAIN_VOWELS.has(ch)) return 0
  }
  return null
}

const DEFAULT_PREFS = Object.freeze({
  enabled: true,
  pinyin: true,
  tones: true,
  llmFallback: true,
})

function readStoredPrefs(storage) {
  if (!storage) return { ...DEFAULT_PREFS }
  try {
    const raw = storage.getItem(CJK_PREFS_STORAGE_KEY)
    if (!raw) return { ...DEFAULT_PREFS }
    const parsed = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object') return { ...DEFAULT_PREFS }
    return {
      enabled: parsed.enabled !== false,
      pinyin: parsed.pinyin !== false,
      tones: parsed.tones !== false,
      llmFallback: parsed.llmFallback !== false,
    }
  } catch {
    return { ...DEFAULT_PREFS }
  }
}

export function syncPrefsToDocument(prefs, doc = globalThis.document) {
  const root = doc?.documentElement
  if (!root || !root.dataset) return
  root.dataset.stetCjkEnabled = prefs.enabled ? 'on' : 'off'
  root.dataset.stetCjkPinyin = prefs.pinyin ? 'on' : 'off'
  root.dataset.stetCjkTones = prefs.tones ? 'on' : 'off'
}

function safeLocalStorage() {
  try {
    return typeof window !== 'undefined' ? window.localStorage : null
  } catch {
    return null
  }
}

export function createCjkClient({
  apiPath = CJK_API_PATH,
  fetchImpl = null,
  storage = undefined,
  doc = null,
  batchDelayMs = BATCH_DELAY_MS,
  headers = null,
} = {}) {
  const resolvedStorage = storage !== undefined ? storage : safeLocalStorage()
  const resolvedDoc = doc ?? (typeof document !== 'undefined' ? document : null)

  let prefs = readStoredPrefs(resolvedStorage)
  syncPrefsToDocument(prefs, resolvedDoc)

  const prefListeners = new Set()
  const lexiconListeners = new Set()

  // LRU cache: text -> { spans, pinyinPerChar }
  const textCache = new Map()
  // Char info cache: char -> { pinyin: string[], english: string[] }
  const charCache = new Map()

  // Batch queue: text -> Array<{ resolve }>
  const pendingMap = new Map()
  let batchTimer = null
  let routeUnavailableUntil = 0

  function getFetch() {
    if (typeof fetchImpl === 'function') return fetchImpl
    return typeof globalThis.fetch === 'function' ? globalThis.fetch : null
  }

  function cacheSet(text, value) {
    if (textCache.has(text)) textCache.delete(text)
    textCache.set(text, value)
    if (textCache.size > MAX_CACHE_ENTRIES) {
      const oldest = textCache.keys().next().value
      if (oldest !== undefined) textCache.delete(oldest)
    }
  }

  function getCached(text) {
    const hit = textCache.get(text)
    if (!hit) return null
    textCache.delete(text)
    textCache.set(text, hit)
    return hit
  }

  function getCharInfo(ch) {
    return charCache.get(ch) || null
  }

  function getCharsSnapshot(word) {
    const out = {}
    for (const r of Array.from(String(word || ''))) {
      if (charCache.has(r)) out[r] = charCache.get(r)
    }
    return out
  }

  async function callApi(method, params) {
    const fn = getFetch()
    if (!fn) return { ok: false, error: { code: 'no_fetch', message: 'fetch unavailable' } }
    const reqHeaders = {
      'Content-Type': 'application/json',
      Accept: 'application/json',
      ...(typeof headers === 'function' ? headers() : (headers || {})),
    }
    const response = await fn(apiPath, {
      method: 'POST',
      headers: reqHeaders,
      credentials: 'same-origin',
      body: JSON.stringify({ method, params }),
    })
    if (response.status === 404 || response.status === 405) {
      routeUnavailableUntil = Date.now() + 30_000
      return { ok: false, error: { code: 'not_found', message: `HTTP ${response.status}` } }
    }
    let payload = null
    try { payload = await response.json() } catch { payload = null }
    if (!response.ok || !payload || typeof payload !== 'object') {
      return {
        ok: false,
        error: { code: 'http_error', message: `HTTP ${response.status}` },
      }
    }
    return payload
  }

  async function flushBatch() {
    batchTimer = null
    if (pendingMap.size === 0) return

    const entries = Array.from(pendingMap.entries())
    pendingMap.clear()

    if (Date.now() < routeUnavailableUntil) {
      for (const [, waiters] of entries) {
        for (const resolve of waiters) resolve(null)
      }
      return
    }

    for (let offset = 0; offset < entries.length; offset += MAX_BATCH_SIZE) {
      const chunk = entries.slice(offset, offset + MAX_BATCH_SIZE)
      const texts = chunk.map(([t]) => t)
      try {
        const res = await callApi('annotate', { texts })
        if (res?.ok === true && res.value && Array.isArray(res.value.results)) {
          const charsObj = res.value.chars && typeof res.value.chars === 'object' ? res.value.chars : {}
          for (const [ch, info] of Object.entries(charsObj)) {
            if (info && typeof info === 'object') {
              charCache.set(ch, {
                pinyin: Array.isArray(info.pinyin) ? info.pinyin : [],
                english: Array.isArray(info.english) ? info.english : [],
              })
            }
          }
          for (let i = 0; i < chunk.length; i += 1) {
            const [text, waiters] = chunk[i]
            const ann = res.value.results[i] || null
            if (ann) cacheSet(text, ann)
            for (const resolve of waiters) resolve(ann)
          }
        } else {
          for (const [, waiters] of chunk) {
            for (const resolve of waiters) resolve(null)
          }
        }
      } catch {
        for (const [, waiters] of chunk) {
          for (const resolve of waiters) resolve(null)
        }
      }
    }
  }

  function requestAnnotation(text) {
    if (!hasCjk(text)) return Promise.resolve(null)
    const cached = getCached(text)
    if (cached) return Promise.resolve(cached)
    if (Date.now() < routeUnavailableUntil) return Promise.resolve(null)

    return new Promise((resolve) => {
      let waiters = pendingMap.get(text)
      if (!waiters) {
        waiters = []
        pendingMap.set(text, waiters)
      }
      waiters.push(resolve)
      if (batchTimer === null) {
        batchTimer = setTimeout(() => { void flushBatch() }, batchDelayMs)
      }
    })
  }

  function invalidateWord(word) {
    if (!word) return
    for (const key of Array.from(textCache.keys())) {
      if (key.includes(word)) textCache.delete(key)
    }
    for (const fn of lexiconListeners) {
      try { fn(word) } catch { /* ignore */ }
    }
  }

  async function requestFallbackGloss(word, { context = '', force = false } = {}) {
    const res = await callApi('gloss_fallback', { word, context, force })
    if (res?.ok === true && res.value) {
      if (res.value.available) invalidateWord(word)
      return res.value
    }
    return {
      available: false,
      reason: res?.error?.code || 'error',
      message: res?.error?.message || 'Fallback lookup failed.',
    }
  }

  async function pinOverride({ word, pinyin = '', gloss }) {
    const res = await callApi('pin_override', { word, pinyin, gloss })
    if (res?.ok === true && res.value) {
      invalidateWord(word)
      return { ok: true, value: res.value }
    }
    return { ok: false, error: res?.error?.message || 'Could not pin override.' }
  }

  async function clearFallback(word, scope = 'llm') {
    const res = await callApi('clear_fallback', { word, scope })
    if (res?.ok === true) {
      invalidateWord(word)
      return { ok: true, value: res.value }
    }
    return { ok: false, error: res?.error?.message || 'Could not clear gloss.' }
  }

  function getPrefs() {
    return { ...prefs }
  }

  function setPrefs(patch) {
    prefs = {
      enabled: patch.enabled !== undefined ? Boolean(patch.enabled) : prefs.enabled,
      pinyin: patch.pinyin !== undefined ? Boolean(patch.pinyin) : prefs.pinyin,
      tones: patch.tones !== undefined ? Boolean(patch.tones) : prefs.tones,
      llmFallback: patch.llmFallback !== undefined ? Boolean(patch.llmFallback) : prefs.llmFallback,
    }
    syncPrefsToDocument(prefs, resolvedDoc)
    if (resolvedStorage) {
      try { resolvedStorage.setItem(CJK_PREFS_STORAGE_KEY, JSON.stringify(prefs)) } catch { /* ignore */ }
    }
    for (const fn of prefListeners) {
      try { fn(getPrefs()) } catch { /* ignore */ }
    }
    return getPrefs()
  }

  function subscribePrefs(fn) {
    prefListeners.add(fn)
    return () => prefListeners.delete(fn)
  }

  function subscribeLexicon(fn) {
    lexiconListeners.add(fn)
    return () => lexiconListeners.delete(fn)
  }

  function resetUnavailableBackoff() {
    routeUnavailableUntil = 0
  }

  return {
    getCached,
    getCharInfo,
    getCharsSnapshot,
    requestAnnotation,
    requestFallbackGloss,
    pinOverride,
    clearFallback,
    getPrefs,
    setPrefs,
    subscribePrefs,
    subscribeLexicon,
    invalidateWord,
    resetUnavailableBackoff,
  }
}

let sharedClient = null

export function getSharedCjkClient(options) {
  if (!sharedClient) {
    sharedClient = createCjkClient(options)
  }
  return sharedClient
}
