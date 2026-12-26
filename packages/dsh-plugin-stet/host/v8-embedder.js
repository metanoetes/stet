// Async Host-side 384-d Semantic Embedder (`host/v8-embedder.js`).
//
// Keeps `stet-vaultd` binary lean and zero-model-weight while upgrading `nodes_vec` + `search_field`
// from lexical FNV-1a hashes to true neural semantic vectors whenever an embedding provider is
// configured (`config.embedding` or `STET_EMBEDDING_URL` — OpenAI-compatible `/v1/embeddings` or
// local Ollama `/api/embed`) or injected (`embedFn`).
//
// Fail-closed invariants:
// 1. `list_unembedded_nodes` in Rust filters `effective_visibility <> 'vault_only'`, so `vault_only`
//    plaintext never crosses this host boundary.
// 2. Vectors of dimension >= 384 are Matryoshka-sliced to 384-d and L2-normalized to unit length.
// 3. Query embedding is LRU-cached and bounded by `queryTimeoutMs` (default 1500ms); any timeout or
//    error resolves to `null` so `search_field` falls back immediately to deterministic FNV-1a.

export const EMBEDDING_DIM = 384
export const DEFAULT_EMBEDDING_MODEL = 'text-embedding-3-small'
export const DEFAULT_QUERY_TIMEOUT_MS = 1500
export const DEFAULT_BATCH_TIMEOUT_MS = 15_000
export const DEFAULT_BACKFILL_BATCH_SIZE = 16
export const DEFAULT_QUERY_CACHE_MAX = 128

/**
 * Strip leading `ollama/` or `local/` routing prefixes (case-insensitive) to match Rust's
 * `normalize_embedding_model_id`, keeping `nodes_semantic_vec` homogeneous across Node & Rust.
 */
export function normalizeEmbeddingModelId(raw) {
  let trimmed = String(raw ?? '').trim()
  while (trimmed.length > 0) {
    const stripped = trimmed.replace(/^(?:ollama|local)\//i, '').trim()
    if (stripped === trimmed) break
    trimmed = stripped
  }
  return trimmed
}

function unwrapOk(envelope) {
  return envelope && envelope.ok === true ? envelope.value : null
}

/**
 * Project a raw embedding vector (`>= 384` finite numbers) to a unit-norm 384-d vector
 * (Matryoshka prefix truncation + L2 normalization). Returns `null` if invalid or zero-norm.
 */
export function projectToUnit384(raw) {
  if (!Array.isArray(raw) && !(raw instanceof Float32Array) && !(raw instanceof Float64Array)) {
    return null
  }
  if (raw.length < EMBEDDING_DIM) return null
  const sliced = new Array(EMBEDDING_DIM)
  let sumSq = 0
  for (let i = 0; i < EMBEDDING_DIM; i += 1) {
    const v = Number(raw[i])
    if (!Number.isFinite(v)) return null
    sliced[i] = v
    sumSq += v * v
  }
  if (sumSq <= 1e-18) return null
  const norm = Math.sqrt(sumSq)
  const out = new Array(EMBEDDING_DIM)
  for (let i = 0; i < EMBEDDING_DIM; i += 1) {
    out[i] = Math.fround(sliced[i] / norm)
  }
  return out
}

function isOllamaEndpoint(url) {
  return /\/api\/embed(?:dings)?\/?$/i.test(String(url ?? '').trim())
}

/**
 * True when `rawUrl` targets strictly a local loopback HTTP endpoint or `unix://` socket,
 * matching Rust's `HttpQueryEmbedder::is_remote()` (`https://` or non-loopback host => remote).
 */
export function isLoopbackEndpoint(rawUrl) {
  const trimmed = String(rawUrl ?? '').trim()
  if (!trimmed) return false
  if (trimmed.startsWith('unix://')) return true
  let parsed
  try {
    parsed = new URL(trimmed)
  } catch {
    return false
  }
  if (parsed.protocol !== 'http:') return false
  const host = parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase()
  if (host === 'localhost' || host === '::1' || host === '0:0:0:0:0:0:0:1') {
    return true
  }
  const ipv4Match = /^127\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(host)
  if (ipv4Match) {
    return ipv4Match.slice(1).every((octet) => Number(octet) <= 255)
  }
  return false
}

async function fetchHttpEmbeddings({
  texts,
  endpoint,
  apiKey,
  model,
  timeoutMs,
  fetchImpl,
  sendDimensions = true,
}) {
  const f = fetchImpl || globalThis.fetch
  if (typeof f !== 'function') return null

  const controller = typeof AbortController === 'function' ? new AbortController() : null
  const timer = controller
    ? setTimeout(() => controller.abort(new Error('embedding timeout')), timeoutMs)
    : null
  if (timer && typeof timer.unref === 'function') timer.unref()

  try {
    const headers = { 'Content-Type': 'application/json', Accept: 'application/json' }
    if (apiKey) headers.Authorization = `Bearer ${apiKey}`

    const ollama = isOllamaEndpoint(endpoint)
    const body = ollama
      ? { model, input: texts }
      : {
          model,
          input: texts,
          ...(sendDimensions ? { dimensions: EMBEDDING_DIM } : {}),
        }

    const resp = await f(endpoint, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
      ...(controller ? { signal: controller.signal } : {}),
    })
    if (!resp.ok) {
      // Retry once without `dimensions` if an OpenAI-compatible server rejects `dimensions`.
      if (!ollama && sendDimensions && (resp.status === 400 || resp.status === 422)) {
        return fetchHttpEmbeddings({
          texts,
          endpoint,
          apiKey,
          model,
          timeoutMs,
          fetchImpl: f,
          sendDimensions: false,
        })
      }
      return null
    }
    const json = await resp.json()
    if (Array.isArray(json?.embeddings)) {
      return json.embeddings
    }
    if (Array.isArray(json?.embedding)) {
      return [json.embedding]
    }
    if (Array.isArray(json?.data)) {
      const sorted = [...json.data].sort((a, b) => (Number(a?.index) || 0) - (Number(b?.index) || 0))
      return sorted.map((item) => item?.embedding)
    }
    return null
  } catch {
    return null
  } finally {
    if (timer !== null) clearTimeout(timer)
  }
}

export function createV8SemanticEmbedder({
  getHostCall,
  config = {},
  env = typeof process !== 'undefined' ? process.env : {},
  fetchImpl,
  embedFn = null,
  logger = console,
} = {}) {
  const embCfg = config && typeof config.embedding === 'object' && config.embedding
    ? config.embedding
    : {}
  const envDisabled = /^(?:0|false|no)$/i.test(String(env?.STET_EMBEDDING_ENABLED ?? '').trim())
  const hasExplicitEndpoint = typeof embCfg.endpoint === 'string' && embCfg.endpoint.trim().length > 0
  const disabled = embCfg.enabled === false
    || config?.embeddingEnabled === false
    || (!hasExplicitEndpoint && typeof embedFn !== 'function' && envDisabled)
  const endpoint = hasExplicitEndpoint
    ? embCfg.endpoint.trim()
    : (typeof env?.STET_EMBEDDING_URL === 'string' ? env.STET_EMBEDDING_URL.trim() : '')
  const apiKey = typeof embCfg.apiKey === 'string' && embCfg.apiKey.trim()
    ? embCfg.apiKey.trim()
    : (typeof env?.STET_EMBEDDING_API_KEY === 'string' ? env.STET_EMBEDDING_API_KEY.trim() : '')
  const rawModel = (typeof embCfg.model === 'string' && embCfg.model.trim())
    || (typeof env?.STET_EMBEDDING_MODEL === 'string' && env.STET_EMBEDDING_MODEL.trim())
    || DEFAULT_EMBEDDING_MODEL
  const model = normalizeEmbeddingModelId(rawModel) || DEFAULT_EMBEDDING_MODEL
  const queryTimeoutMs = Number.isFinite(embCfg.queryTimeoutMs) && embCfg.queryTimeoutMs > 0
    ? embCfg.queryTimeoutMs
    : DEFAULT_QUERY_TIMEOUT_MS
  const batchTimeoutMs = Number.isFinite(embCfg.batchTimeoutMs) && embCfg.batchTimeoutMs > 0
    ? embCfg.batchTimeoutMs
    : DEFAULT_BATCH_TIMEOUT_MS
  const batchSize = Number.isFinite(embCfg.batchSize) && embCfg.batchSize > 0
    ? Math.min(64, Math.max(1, Math.trunc(embCfg.batchSize)))
    : DEFAULT_BACKFILL_BATCH_SIZE
  const envAllowRemote = /^(?:1|true|yes)$/i.test(
    String(env?.STET_ALLOW_REMOTE_QUERY_EMBED ?? '').trim(),
  )
  const allowRemoteQueryEmbed = embCfg.allowRemoteQueryEmbed === true
    || config?.allowRemoteQueryEmbed === true
    || envAllowRemote
  const isRemoteEndpoint = typeof embedFn !== 'function' && endpoint.length > 0
    ? !isLoopbackEndpoint(endpoint)
    : embCfg.isRemote === true

  const queryCache = new Map()
  let backfillInFlight = null
  let scheduledTimer = null
  let disposed = false

  function isActive() {
    if (disabled || disposed) return false
    return typeof embedFn === 'function' || endpoint.length > 0
  }

  async function embedTextsRaw(texts, timeoutMs) {
    if (!isActive() || !Array.isArray(texts) || texts.length === 0) return null
    const cleaned = texts.map((t) => String(t ?? '').replace(/\s+/g, ' ').trim().slice(0, 6000))
    let rawList = null
    if (typeof embedFn === 'function') {
      try {
        rawList = await embedFn(cleaned, { model, timeoutMs })
      } catch {
        rawList = null
      }
    } else if (endpoint) {
      rawList = await fetchHttpEmbeddings({
        texts: cleaned,
        endpoint,
        apiKey,
        model,
        timeoutMs,
        fetchImpl,
      })
    }
    if (!Array.isArray(rawList) || rawList.length !== cleaned.length) return null
    const projected = []
    for (const vec of rawList) {
      const unit = projectToUnit384(vec)
      if (!unit) return null
      projected.push(unit)
    }
    return projected
  }

  async function embedQuery(queryText) {
    if (!isActive()) return null
    if (isRemoteEndpoint && !allowRemoteQueryEmbed) return null
    const clean = String(queryText ?? '').replace(/\s+/g, ' ').trim().slice(0, 2000)
    if (clean.length < 2) return null
    const cacheKey = `${model}:${clean}`
    if (queryCache.has(cacheKey)) {
      const hit = queryCache.get(cacheKey)
      queryCache.delete(cacheKey)
      queryCache.set(cacheKey, hit)
      return hit
    }
    const vectors = await embedTextsRaw([clean], queryTimeoutMs)
    if (!vectors || !vectors[0]) return null
    if (queryCache.size >= DEFAULT_QUERY_CACHE_MAX) {
      const oldest = queryCache.keys().next().value
      if (oldest !== undefined) queryCache.delete(oldest)
    }
    queryCache.set(cacheKey, vectors[0])
    return vectors[0]
  }

  async function backfillOnce({ limit = batchSize } = {}) {
    if (!isActive()) return { embedded: 0, skipped: 'inactive' }
    if (backfillInFlight) return backfillInFlight
    const hostCall = typeof getHostCall === 'function' ? getHostCall() : null
    if (typeof hostCall !== 'function') return { embedded: 0, skipped: 'no_host' }

    backfillInFlight = (async () => {
      try {
        const pending = unwrapOk(await hostCall('list_unembedded_nodes', { model, limit }))
        const items = Array.isArray(pending?.items) ? pending.items : []
        if (items.length === 0) return { embedded: 0, model }

        const vectors = await embedTextsRaw(
          items.map((item) => item.content),
          batchTimeoutMs,
        )
        if (!vectors) return { embedded: 0, error: 'embed_failed', model }

        let embedded = 0
        for (let i = 0; i < items.length; i += 1) {
          if (disposed) break
          const res = await hostCall('upsert_embedding', {
            node_id: items[i].node_id,
            embedding: vectors[i],
            model,
          })
          if (res && res.ok === true) embedded += 1
        }
        return { embedded, remaining_hint: items.length === limit, model }
      } catch (err) {
        logger?.warn?.('[stet-v8] semantic embedding backfill warning:', err?.message || err)
        return { embedded: 0, error: 'exception', model }
      } finally {
        backfillInFlight = null
      }
    })()

    return backfillInFlight
  }

  function scheduleBackfill(delayMs = 150) {
    if (!isActive() || scheduledTimer !== null) return false
    scheduledTimer = setTimeout(() => {
      scheduledTimer = null
      void backfillOnce().then((res) => {
        if (res && res.embedded > 0 && res.remaining_hint && !disposed) {
          scheduleBackfill(250)
        }
      })
    }, Math.max(0, delayMs))
    if (scheduledTimer && typeof scheduledTimer.unref === 'function') {
      scheduledTimer.unref()
    }
    return true
  }

  return {
    model,
    isActive,
    embedQuery,
    backfillOnce,
    scheduleBackfill,
    dispose() {
      disposed = true
      if (scheduledTimer !== null) {
        clearTimeout(scheduledTimer)
        scheduledTimer = null
      }
    },
  }
}
