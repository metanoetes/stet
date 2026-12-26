// Which vault head the browser plugin should show: the v8 Field or the legacy v7 Stet panel.
//
// The Host decides the mode (`config.v8Field`, see `index.js`); the browser bundle is the same
// file in both modes, so it has to learn the mode at runtime. Two sources, in order:
//
// 1. the plugin's synced Config, when DSH delivers `v8Field` to the browser half (explicit true
//    or false decides immediately, with no network);
// 2. otherwise a daemon-free probe of `/api/stet-v8`: the v8 route answers an unknown method
//    with `{ ok: false, error: { code: 'unknown_method' } }` from its own allowlist before it
//    touches stet-vaultd, while a Host without the route answers 404 (or a non-JSON page).
//
// The probe is lazy: it runs once, when the Stet panel first mounts, never at plugin activation.
// Until the mode is known the panel renders a neutral shell, so the legacy page never fires a
// `/api/stet` request against a v8 vault and vice versa. Pure: no DOM, no React, fetch injected.

export const HEAD_MODE_UNKNOWN = 'unknown'
export const HEAD_MODE_V8 = 'v8'
export const HEAD_MODE_V7 = 'v7'

export const V8_PROBE_METHOD = '__stet_head_probe'
export const V8_API_PATH = '/api/stet-v8'

/** The mode the synced Config decides, or `null` when it says nothing. */
export function resolveHeadMode(config) {
  if (config && config.v8Field === true) return HEAD_MODE_V8
  if (config && config.v8Field === false) return HEAD_MODE_V7
  return null
}

/** True when a `/api/stet-v8` response proves the v8 route is installed on this Host. */
export function isV8ProbeResponse(response, payload) {
  if (!response || response.ok !== true) return false
  return Boolean(
    payload
    && typeof payload === 'object'
    && payload.ok === false
    && payload.error
    && payload.error.code === 'unknown_method',
  )
}

/**
 * Probe the Host for the v8 route. Resolves to `HEAD_MODE_V8` or `HEAD_MODE_V7`; it never
 * rejects, because an unreachable Host is the legacy panel's problem to report, not a crash.
 */
export async function probeHeadMode(fetchImpl = globalThis.fetch, apiPath = V8_API_PATH) {
  if (typeof fetchImpl !== 'function') return HEAD_MODE_V7
  try {
    const response = await fetchImpl(apiPath, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
      credentials: 'same-origin',
      body: JSON.stringify({ method: V8_PROBE_METHOD, params: {} }),
    })
    // Auth handshakes (`/?token=...` redirect) can transiently answer 401/403 before the
    // owner session cookie settles; leave mode undecided so a subsequent mount can retry.
    if (response && (response.status === 401 || response.status === 403)) {
      return HEAD_MODE_UNKNOWN
    }
    let payload = null
    try { payload = await response.json() } catch { payload = null }
    return isV8ProbeResponse(response, payload) ? HEAD_MODE_V8 : HEAD_MODE_V7
  } catch (err) {
    if (err && typeof err === 'object' && err.name === 'AbortError') {
      return HEAD_MODE_UNKNOWN
    }
    return HEAD_MODE_V7
  }
}

/**
 * A tiny observable for the current head mode. `configure` applies the synced Config (deciding
 * immediately when it speaks); `decide` probes the Host once, only while the Config was silent.
 */
export function createHeadModeStore({ config, fetchImpl = globalThis.fetch } = {}) {
  let mode = resolveHeadMode(config) ?? HEAD_MODE_UNKNOWN
  let deciding = null
  const listeners = new Set()

  const store = {
    get mode() {
      return mode
    },
    /** Record the synced Config; it decides only while nothing has decided yet. */
    configure(nextConfig) {
      const decided = resolveHeadMode(nextConfig)
      if (decided !== null && mode === HEAD_MODE_UNKNOWN) store.set(decided)
      return mode
    },
    set(next) {
      if (next !== HEAD_MODE_V8 && next !== HEAD_MODE_V7) return mode
      if (next === mode) return mode
      mode = next
      for (const listener of [...listeners]) listener(mode)
      return mode
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    /** Resolve with the decided mode, probing at most once per undecided store. */
    decide(probeFetch = fetchImpl) {
      if (mode !== HEAD_MODE_UNKNOWN) return Promise.resolve(mode)
      if (deciding !== null) return deciding
      deciding = probeHeadMode(probeFetch)
        // A Config that decided while the probe was in flight outranks its answer.
        .then((probed) => (mode === HEAD_MODE_UNKNOWN ? store.set(probed) : mode))
        .finally(() => { deciding = null })
      return deciding
    },
  }
  return store
}
