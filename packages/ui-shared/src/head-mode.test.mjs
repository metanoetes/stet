import { describe, expect, it } from 'vitest'
import {
  createHeadModeStore,
  HEAD_MODE_UNKNOWN,
  HEAD_MODE_V7,
  HEAD_MODE_V8,
  isV8ProbeResponse,
  probeHeadMode,
  resolveHeadMode,
  V8_API_PATH,
  V8_PROBE_METHOD,
} from './head-mode.js'

/** A fetch double that answers each call from a queue of `(response, payload)` pairs. */
function fetchQueue(answers) {
  const calls = []
  const impl = async (url, init) => {
    const body = JSON.parse(init.body)
    calls.push({ url, init, body })
    const answer = answers.shift()
    if (answer instanceof Error) throw answer
    const [ok, payload] = answer
    return { ok, json: async () => JSON.parse(JSON.stringify(payload)) }
  }
  return { impl, calls }
}

const unknownMethod = { ok: false, error: { code: 'unknown_method', message: `Unknown v8 Field method: ${V8_PROBE_METHOD}` } }

describe('head mode', () => {
  it('is decided by a synced Config only when it speaks explicitly', () => {
    expect(resolveHeadMode({ v8Field: true })).toBe(HEAD_MODE_V8)
    expect(resolveHeadMode({ v8Field: false })).toBe(HEAD_MODE_V7)
    for (const silent of [{}, { v8Field: 'true' }, { v8Field: 1 }, null, undefined]) {
      expect(resolveHeadMode(silent)).toBeNull()
    }
  })

  it('recognises exactly the v8 route allowlist refusal as proof of the v8 route', () => {
    expect(isV8ProbeResponse({ ok: true }, unknownMethod)).toBe(true)
    expect(isV8ProbeResponse({ ok: false }, unknownMethod)).toBe(false)
    expect(isV8ProbeResponse({ ok: true }, { ok: false, error: { code: 'vault_unavailable' } })).toBe(false)
    expect(isV8ProbeResponse({ ok: true }, { ok: true, value: {} })).toBe(false)
    expect(isV8ProbeResponse({ ok: true }, null)).toBe(false)
    expect(isV8ProbeResponse(null, unknownMethod)).toBe(false)
  })

  it('probes /api/stet-v8 with an allowlist-unknown method, which never reaches the daemon', async () => {
    const fetch = fetchQueue([[true, unknownMethod]])
    await expect(probeHeadMode(fetch.impl)).resolves.toBe(HEAD_MODE_V8)
    expect(fetch.calls).toHaveLength(1)
    const [{ url, init, body }] = fetch.calls
    expect(url).toBe(V8_API_PATH)
    expect(init.method).toBe('POST')
    expect(init.credentials).toBe('same-origin')
    expect(body).toEqual({ method: V8_PROBE_METHOD, params: {} })
    expect(V8_PROBE_METHOD).not.toBe('health')
  })

  it('falls back to the legacy head on 404, a non-JSON page, a vault error, or a network failure', async () => {
    await expect(probeHeadMode(fetchQueue([[false, { error: 'nope' }]]).impl)).resolves.toBe(HEAD_MODE_V7)
    const html = { ok: true, json: async () => { throw new SyntaxError('Unexpected token <') } }
    await expect(probeHeadMode(async () => html)).resolves.toBe(HEAD_MODE_V7)
    await expect(probeHeadMode(fetchQueue([[true, { ok: false, error: { code: 'vault_unavailable' } }]]).impl)).resolves.toBe(HEAD_MODE_V7)
    await expect(probeHeadMode(fetchQueue([new TypeError('Failed to fetch')]).impl)).resolves.toBe(HEAD_MODE_V7)
    await expect(probeHeadMode(undefined)).resolves.toBe(HEAD_MODE_V7)
  })

  it('decides immediately from the Config and never probes', async () => {
    const fetch = fetchQueue([[true, unknownMethod]])
    const store = createHeadModeStore({ config: { v8Field: true }, fetchImpl: fetch.impl })
    expect(store.mode).toBe(HEAD_MODE_V8)
    await expect(store.decide()).resolves.toBe(HEAD_MODE_V8)
    expect(fetch.calls).toHaveLength(0)

    const legacy = createHeadModeStore({ fetchImpl: fetch.impl })
    expect(legacy.mode).toBe(HEAD_MODE_UNKNOWN)
    expect(legacy.configure({ v8Field: false })).toBe(HEAD_MODE_V7)
    await expect(legacy.decide()).resolves.toBe(HEAD_MODE_V7)
    expect(fetch.calls).toHaveLength(0)
  })

  it('probes at most once for a silent Config and notifies subscribers of the decision', async () => {
    const fetch = fetchQueue([[true, unknownMethod]])
    const store = createHeadModeStore({ fetchImpl: fetch.impl })
    expect(store.configure({})).toBe(HEAD_MODE_UNKNOWN)
    const seen = []
    const unsubscribe = store.subscribe((mode) => seen.push(mode))
    const first = store.decide()
    const second = store.decide()
    expect(first).toBe(second)
    await expect(first).resolves.toBe(HEAD_MODE_V8)
    expect(fetch.calls).toHaveLength(1)
    expect(seen).toEqual([HEAD_MODE_V8])
    expect(store.mode).toBe(HEAD_MODE_V8)

    // A decided store is final for the plugin's own inputs: no re-probe, no later Config flip,
    // and an invalid value is ignored. (`set` stays the low-level switch the tests drive.)
    await expect(store.decide()).resolves.toBe(HEAD_MODE_V8)
    expect(store.configure({ v8Field: false })).toBe(HEAD_MODE_V8)
    expect(store.set('nonsense')).toBe(HEAD_MODE_V8)
    expect(fetch.calls).toHaveLength(1)
    expect(seen).toEqual([HEAD_MODE_V8])

    // A Config that decides mid-flight wins over the probe's answer, and the in-flight promise
    // still resolves to the store's final mode.
    const racing = createHeadModeStore({ fetchImpl: (async () => ({ ok: false, json: async () => ({}) })) })
    const pending = racing.decide()
    expect(racing.configure({ v8Field: true })).toBe(HEAD_MODE_V8)
    await expect(pending).resolves.toBe(HEAD_MODE_V8)
    expect(racing.mode, 'the explicit Config is never overwritten by a probe').toBe(HEAD_MODE_V8)

    unsubscribe()
    expect(seen).toEqual([HEAD_MODE_V8])
  })
})
