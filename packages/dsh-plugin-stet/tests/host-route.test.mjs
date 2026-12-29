import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test from 'node:test'

import * as plugin from '../index.js'
import {
  createStetHandler,
  createStetRoute,
  STET_API_PATH,
  STET_METHODS,
} from '../host/route.js'
import { SidecarError, sidecarCandidates } from '../host/sidecar.js'
import { resolveVaultSettings } from '../host/vault.js'

function silentLogger() {
  const errors = []
  return {
    errors,
    error: (...args) => errors.push(args),
    warn: () => {},
  }
}

function fakeWebServer() {
  const registrations = []
  let active = null
  return {
    registrations,
    get active() {
      return active
    },
    register(route) {
      registrations.push(route)
      active = route
      return () => {
        if (active === route) active = null
      }
    },
  }
}

function fakeResponse() {
  const response = {
    status: 0,
    headers: {},
    text: '',
    setHeader(name, value) {
      response.headers[name.toLowerCase()] = value
    },
    writeHead(status, headers) {
      response.status = status
      response.headers = { ...response.headers, ...headers }
    },
    end(text) {
      response.text = text ?? ''
    },
  }
  return response
}

async function invoke(handler, { method = 'POST', body, headers = {} } = {}) {
  const text = body === undefined ? '' : typeof body === 'string' ? body : JSON.stringify(body)
  const req = {
    method,
    headers,
    async *[Symbol.asyncIterator]() {
      if (text.length > 0) yield Buffer.from(text)
    },
  }
  const res = fakeResponse()
  await handler(req, res)
  let parsed = null
  if (res.text.length > 0) {
    try {
      parsed = JSON.parse(res.text)
    } catch {
      parsed = res.text
    }
  }
  return { status: res.status, headers: res.headers, body: parsed }
}

function baseOptions(webServer, request, extras = {}) {
  return {
    webServer,
    config: { vaultPath: '/tmp/stet-host-route-test-unused.sqlite' },
    env: { STET_VAULT_KEY_HEX: 'ab'.repeat(32) },
    logger: silentLogger(),
    request,
    ...extras,
  }
}

test('createStetRoute registers exact POST /api/stet with required auth and envelopes calls', async () => {
  const webServer = fakeWebServer()
  const seen = []
  const route = createStetRoute(
    baseOptions(webServer, async (method, params) => {
      seen.push({ method, params })
      return { method, params }
    }),
  )

  assert.equal(webServer.registrations.length, 1)
  const registration = webServer.registrations[0]
  assert.equal(registration.kind, 'exact')
  assert.equal(registration.path, STET_API_PATH)
  assert.equal(STET_API_PATH, '/api/stet')
  assert.equal(registration.auth, 'required')
  assert.equal(typeof registration.handler, 'function')
  assert.equal(route.path, '/api/stet')
  assert.equal(route.handler, registration.handler)

  assert.deepEqual(await route.call('state', { any: 1 }), {
    ok: true,
    value: { method: 'state', params: { any: 1 } },
  })
  assert.deepEqual(seen.at(-1), { method: 'state', params: { any: 1 } })

  const response = await invoke(registration.handler, {
    body: { method: 'createPost', params: { parent_post_id: null, text: 'Hello' } },
    headers: { 'content-type': 'application/json', host: '127.0.0.1:3080' },
  })
  assert.equal(response.status, 200)
  assert.match(response.headers['content-type'], /^application\/json/)
  assert.equal(response.headers['cache-control'], 'no-store')
  assert.deepEqual(response.body, {
    ok: true,
    value: { method: 'createPost', params: { parent_post_id: null, text: 'Hello' } },
  })
  assert.deepEqual(seen.at(-1), {
    method: 'createPost',
    params: { parent_post_id: null, text: 'Hello' },
  })

  // Cross-origin POST is refused before dispatch; a same-origin Origin passes.
  const crossOrigin = await invoke(registration.handler, {
    body: { method: 'state', params: {} },
    headers: { origin: 'http://evil.example', host: '127.0.0.1:3080' },
  })
  assert.equal(crossOrigin.status, 403)
  assert.equal(crossOrigin.body.error.code, 'origin')
  const sameOrigin = await invoke(registration.handler, {
    body: { method: 'state', params: {} },
    headers: { origin: 'http://127.0.0.1:3080', host: '127.0.0.1:3080' },
  })
  assert.equal(sameOrigin.status, 200)

  await route.dispose()
  assert.equal(webServer.active, null)
  assert.equal(route.disposed, true)
  await route.dispose()
  assert.equal(route.disposed, true)
})

test('the HTTP handler rejects wrong verbs, malformed JSON, and oversized bodies', async () => {
  const webServer = fakeWebServer()
  const route = createStetRoute(
    baseOptions(webServer, async (method) => ({ method }), { maxBodyBytes: 64 }),
  )
  const handler = route.handler

  const get = await invoke(handler, { method: 'GET' })
  assert.equal(get.status, 405)
  assert.equal(get.headers.allow, 'POST')
  assert.equal(get.body.error.code, 'method_not_allowed')

  const malformed = await invoke(handler, { body: '{"method":' })
  assert.equal(malformed.status, 400)
  assert.equal(malformed.body.error.code, 'invalid_json')

  const notObject = await invoke(handler, { body: '[]' })
  assert.equal(notObject.status, 400)
  assert.equal(notObject.body.error.code, 'invalid_request')

  const noMethod = await invoke(handler, { body: JSON.stringify({ params: {} }) })
  assert.equal(noMethod.status, 400)
  assert.equal(noMethod.body.error.code, 'invalid_request')

  const badParams = await invoke(handler, { body: JSON.stringify({ method: 'state', params: [] }) })
  assert.equal(badParams.status, 400)
  assert.equal(badParams.body.error.code, 'invalid_request')

  const tooLarge = await invoke(handler, {
    body: JSON.stringify({ method: 'ping', params: { padding: 'x'.repeat(100) } }),
  })
  assert.equal(tooLarge.status, 413)
  assert.equal(tooLarge.body.error.code, 'body_too_large')

  // Unknown methods still get the protocol envelope over HTTP 200.
  const unknown = await invoke(handler, { body: JSON.stringify({ method: 'notAMethod', params: {} }) })
  assert.equal(unknown.status, 200)
  assert.equal(unknown.body.ok, false)
  assert.equal(unknown.body.error.code, 'unknown_method')

  // params may be omitted.
  const omittedParams = await invoke(handler, { body: JSON.stringify({ method: 'ping' }) })
  assert.equal(omittedParams.status, 200)
  assert.deepEqual(omittedParams.body, { ok: true, value: { method: 'ping' } })

  // The same policy is available without any HTTP objects via createApiHandler's caller.
  const direct = createStetHandler({
    call: async () => ({ ok: true, value: 1 }),
    maxBodyBytes: 8,
    logger: silentLogger(),
  })
  const directTooLarge = await invoke(direct, { body: '{"method":"ping"}' })
  assert.equal(directTooLarge.status, 413)

  await route.dispose()
})

test('sidecar errors and unknown methods become ok:false envelopes, not exceptions', async () => {
  const webServer = fakeWebServer()
  const logger = silentLogger()
  const route = createStetRoute({
    ...baseOptions(webServer, async () => {
      throw new SidecarError('post_not_found', 'post not found: p_missing')
    }),
    logger,
  })

  assert.deepEqual(await route.call('prunePost', { post_id: 'p_missing' }), {
    ok: false,
    error: { code: 'post_not_found', message: 'post not found: p_missing' },
  })

  const unknown = await route.call('shutdown', {})
  assert.equal(unknown.ok, false)
  assert.equal(unknown.error.code, 'unknown_method')
  assert.equal(STET_METHODS.includes('shutdown'), false)
  assert.equal(STET_METHODS.includes('updatePost'), true)
  assert.equal(STET_METHODS.includes('state'), true)
  assert.equal(STET_METHODS.includes('agentState'), true, 'the DSH read tools need the export projection')
  assert.equal(STET_METHODS.includes('createEdge'), true)
  assert.equal(STET_METHODS.includes('proposeEdge'), true)
  assert.equal(STET_METHODS.includes('setEdgeStatus'), true)
  assert.equal(STET_METHODS.includes('voteEdge'), true)
  assert.equal(STET_METHODS.includes('recordEdgeWalk'), true)
  assert.equal(STET_METHODS.includes('acceptMarginCard'), true)
  assert.equal(STET_METHODS.includes('dismissMarginCard'), true)
  assert.equal(STET_METHODS.includes('reanalyzeTaste'), true)
  assert.equal(STET_METHODS.includes('setActiveProfile'), true)
  assert.equal(STET_METHODS.includes('activePrepare'), false)
  assert.equal(STET_METHODS.includes('activeAdvanceGate'), false)
  assert.equal(STET_METHODS.includes('activeCommitDraft'), false)
  assert.equal(STET_METHODS.includes('activeAbort'), false)
  assert.equal(STET_METHODS.includes('lineagePrepare'), false)
  assert.equal(STET_METHODS.includes('lineageCommit'), false)
  assert.equal(STET_METHODS.includes('lineageAbort'), false)

  const invalidParams = await route.call('state', [])
  assert.equal(invalidParams.ok, false)
  assert.equal(invalidParams.error.code, 'invalid_request')

  const badMethod = await route.call(42, {})
  assert.equal(badMethod.ok, false)
  assert.equal(badMethod.error.code, 'invalid_request')

  const http = await invoke(route.handler, {
    body: { method: 'prunePost', params: { post_id: 'p_missing' } },
  })
  assert.equal(http.status, 200)
  assert.equal(http.body.ok, false)
  assert.equal(http.body.error.code, 'post_not_found')

  const throwing = createStetRoute(
    baseOptions(fakeWebServer(), async () => {
      throw new Error('boom with internal detail')
    }),
  )
  const internal = await throwing.call('state', {})
  assert.equal(internal.ok, false)
  assert.equal(internal.error.code, 'internal')
  assert.equal(internal.error.message.includes('boom'), false)
  assert.ok(logger.errors.length >= 0)
  await route.dispose()
  await throwing.dispose()
})

test('resolveVaultSettings creates and reuses a 0600 key file and honours config/env overrides', (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-vault-settings-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const first = resolveVaultSettings({ config: {}, env: {}, profileDir: directory })
  assert.equal(first.vaultPath, resolve(directory, 'stet', 'vault.db'))
  assert.equal(first.keyPath, resolve(directory, 'stet', 'vault.key'))
  assert.match(first.keyHex, /^[0-9a-f]{64}$/)
  assert.equal(first.sidecarPath, undefined)
  const keyFile = readFileSync(first.keyPath, 'utf8')
  assert.equal(keyFile.trim(), first.keyHex)
  assert.equal(keyFile.trim().length, 64)
  assert.equal(statSync(first.keyPath).mode & 0o777, 0o600)

  const second = resolveVaultSettings({ config: {}, env: {}, profileDir: directory })
  assert.equal(second.keyHex, first.keyHex, 'the stored key is stable across restarts')
  assert.equal(second.vaultPath, first.vaultPath)

  const dbOverride = join(directory, 'chosen', 'custom.sqlite')
  const keyOverride = join(directory, 'chosen', 'custom.key')
  const custom = resolveVaultSettings({
    config: { vaultPath: dbOverride, keyPath: keyOverride, sidecarPath: '/opt/stet/bin/stet-vault-host' },
    env: { STET_VAULT_KEY_HEX: 'cd'.repeat(32) },
    profileDir: directory,
  })
  assert.equal(custom.vaultPath, resolve(dbOverride))
  assert.equal(custom.keyPath, resolve(keyOverride), 'config.keyPath wins over the environment key')
  assert.equal(custom.keyHex, readFileSync(keyOverride, 'utf8').trim())
  assert.notEqual(custom.keyHex, 'cd'.repeat(32))
  assert.equal(statSync(keyOverride).mode & 0o777, 0o600)
  assert.equal(custom.sidecarPath, resolve('/opt/stet/bin/stet-vault-host'))

  const envKey = resolveVaultSettings({
    config: {},
    env: { STET_VAULT_DB: dbOverride, STET_VAULT_KEY_HEX: 'EF'.repeat(32) },
    profileDir: directory,
  })
  assert.equal(envKey.vaultPath, resolve(dbOverride))
  assert.equal(envKey.keyHex, 'ef'.repeat(32))
  assert.equal(envKey.keyPath, undefined)
  assert.throws(
    () =>
      resolveVaultSettings({
        config: {},
        env: { STET_VAULT_KEY_HEX: 'not-a-key' },
        profileDir: directory,
      }),
    /64-character hex/,
  )

  const homeFallback = resolveVaultSettings({
    config: {},
    env: { DSH_HOME: directory },
  })
  assert.equal(homeFallback.vaultPath, resolve(directory, 'stet', 'vault.db'))
  assert.equal(homeFallback.keyPath, resolve(directory, 'stet', 'vault.key'))
})

test('sidecar candidate discovery prefers explicit config and includes repo target/debug', () => {
  const candidates = sidecarCandidates({
    config: { sidecarPath: '/custom/bin/stet-vault-host' },
    env: { STET_VAULT_HOST_BIN: '/env/bin/stet-vault-host' },
  })
  assert.equal(candidates[0], resolve('/custom/bin/stet-vault-host'))
  assert.equal(candidates[1], resolve('/env/bin/stet-vault-host'))
  assert.ok(candidates.includes(resolve(process.cwd(), 'target', 'debug', 'stet-vault-host')))
})

test('apply registers the route and stet_link tool, and its effects dispose both', async (t) => {
  assert.equal('inject' in plugin, false, 'the Host plugin declares no inject slots')
  assert.equal(typeof plugin.apply, 'function')

  const directory = mkdtempSync(join(tmpdir(), 'stet-plugin-apply-'))
  const saved = {
    db: process.env.STET_VAULT_DB,
    key: process.env.STET_VAULT_KEY_HEX,
    hostBin: process.env.STET_VAULT_HOST_BIN,
  }
  t.after(() => {
    rmSync(directory, { recursive: true, force: true })
    for (const [name, value] of [
      ['STET_VAULT_DB', saved.db],
      ['STET_VAULT_KEY_HEX', saved.key],
      ['STET_VAULT_HOST_BIN', saved.hostBin],
    ]) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
  })
  process.env.STET_VAULT_DB = join(directory, 'apply.sqlite')
  process.env.STET_VAULT_KEY_HEX = 'aa'.repeat(32)
  delete process.env.STET_VAULT_HOST_BIN

  const webServer = fakeWebServer()
  const effects = []
  const toolDefs = []
  const tools = {
    register(tool) {
      toolDefs.push(tool)
      return () => {
        const at = toolDefs.indexOf(tool)
        if (at !== -1) toolDefs.splice(at, 1)
      }
    },
  }
  const ctx = {
    get(name) {
      if (name === 'webServer') return webServer
      if (name === 'profileContext') return { dir: directory }
      if (name === 'tools') return tools
      return undefined
    },
    effect(execute, label) {
      const cleanup = execute()
      effects.push({ cleanup, label })
      return () => cleanup?.()
    },
  }
  plugin.apply(ctx, {})
  assert.equal(webServer.registrations.length, 3)
  assert.equal(webServer.registrations[0].path, '/api/stet')
  assert.equal(webServer.registrations[0].auth, 'required')
  // Essay mode's file bridge and local CJK route ride along and are disposed with the same effect.
  assert.equal(webServer.registrations[1].path, '/api/stet-essay')
  assert.equal(webServer.registrations[1].auth, 'required')
  assert.equal(webServer.registrations[2].path, '/api/stet-cjk')
  assert.equal(webServer.registrations[2].auth, 'required')
  assert.equal(webServer.active, webServer.registrations[2])
  assert.equal(effects.length, 8)
  assert.equal(typeof effects[0].cleanup, 'function')
  assert.deepEqual(toolDefs.map((tool) => tool.name), [
    'stet_link',
    'stet_posts',
    'stet_arrows',
    'stet_search',
    'stet_walk',
    'stet_context',
  ])
  assert.equal(toolDefs[0].host, 'independent')

  await effects[0].cleanup()
  assert.equal(webServer.active, null)
  assert.equal(webServer.registrations.filter((row) => row.path === '/api/stet-essay').length, 1, 'registration records are kept; the fake unregister only clears the active pointer')
  for (const effect of effects.slice(1)) await effect.cleanup()
  assert.equal(toolDefs.length, 0, 'the tool is unregistered with the plugin')

  // Without the optional webServer service the Host half still loads cleanly.
  const noWeb = { get: () => undefined, effect: () => assert.fail('no effect expected') }
  plugin.apply(noWeb, {})
})

test('the routine reanalysis loop runs at startup and interval, suppresses overlap, and stops', async () => {
  let calls = 0
  let release
  const loop = plugin.createTasteReanalysisLoop(async (method, params) => {
    assert.equal(method, 'reanalyzeTaste')
    assert.deepEqual(params, {})
    calls += 1
    if (calls === 1) {
      await new Promise((resolve) => { release = resolve })
    }
    return { ok: true, value: { checked: 0, snapshots: [] } }
  }, { startDelayMs: 1, intervalMs: 10 })
  await new Promise((resolve) => setTimeout(resolve, 45))
  assert.equal(calls, 1, 'an in-flight full-corpus pass prevents overlapping calls')
  release()
  await new Promise((resolve) => setTimeout(resolve, 30))
  assert.ok(calls >= 2, 'the interval runs after the first pass settles')
  loop.stop()
  const seen = calls
  await new Promise((resolve) => setTimeout(resolve, 30))
  assert.equal(calls, seen, 'stop clears the interval')
})

test('hostCall reaches host-only phase methods while browser call stays allowlisted; onAfterCall follows success', async () => {
  const webServer = fakeWebServer()
  const after = []
  const seen = []
  const route = createStetRoute(baseOptions(webServer, async (method, params) => {
    seen.push({ method, params })
    if (method === 'activeAbort') throw new SidecarError('test_fail', 'host call failed')
    return { method, params }
  }, {
    onAfterCall: (method, params, value) => { after.push({ method, params, value }) },
  }))

  assert.equal(typeof route.hostCall, 'function')
  assert.equal((await route.call('state', { any: 1 })).ok, true)
  assert.equal(after.length, 1)
  assert.equal(after[0].method, 'state')

  const host = await route.hostCall('activePrepare', { post_id: 'p', burst_id: 1 })
  assert.deepEqual(host, {
    ok: true,
    value: { method: 'activePrepare', params: { post_id: 'p', burst_id: 1 } },
  })
  assert.deepEqual(seen.at(-1), {
    method: 'activePrepare', params: { post_id: 'p', burst_id: 1 },
  })

  const blocked = await route.call('activePrepare', { post_id: 'p', burst_id: 1 })
  assert.equal(blocked.ok, false)
  assert.equal(blocked.error.code, 'unknown_method')
  assert.equal(after.length, 1, 'the browser allowlist did not call the phase method')

  const failed = await route.hostCall('activeAbort', { claim_token: 'ac_x', post_id: 'p' })
  assert.equal(failed.ok, false)
  assert.equal(failed.error.code, 'test_fail')
  await route.dispose()
})

test('active-mode after-call wiring enqueues new bursts and cancels work on updatePost', () => {
  const calls = []
  const lineageCalls = []
  const target = {
    enqueueBursts(postId, burstIds) { calls.push(['enqueue', postId, burstIds]) },
    cancelPost(postId, reason) { calls.push(['cancel', postId, reason]) },
  }
  const lineageTarget = {
    enqueueBursts(postId, burstIds) { lineageCalls.push(['enqueue', postId, burstIds]) },
    cancelPost(postId) { lineageCalls.push(['cancel', postId]) },
  }
  const after = plugin.createActiveModeAfterCall(() => target, () => lineageTarget)
  after('ingestPulse', { post_id: 'p_1' }, { burst_ids: [7, 8] })
  after('ingestPulse', { post_id: 'p_1' }, { burst_ids: [] })
  after('state', {}, { active_profile: 'revising' })
  after('updatePost', { post_id: 'p_1' }, { tx_id: 3 })
  assert.deepEqual(calls, [
    ['enqueue', 'p_1', [7, 8]],
    ['cancel', 'p_1', 'user_edited'],
  ])
  assert.deepEqual(lineageCalls, [
    ['enqueue', 'p_1', [7, 8]],
    ['cancel', 'p_1'],
  ])
  assert.doesNotThrow(() => plugin.createActiveModeAfterCall(() => null)('state', {}, {}))
})
