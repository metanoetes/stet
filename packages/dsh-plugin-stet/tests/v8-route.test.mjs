import assert from 'node:assert/strict'
import test from 'node:test'

import * as plugin from '../index.js'
import {
  createStetV8Route,
  createV8ApiHandler,
  createV8HostCaller,
  STET_V8_API_PATH,
  STET_V8_METHODS,
} from '../host/v8-route.js'

function fakeWebServer() {
  return {
    registrations: [],
    register(route) {
      this.registrations.push(route)
      return () => {}
    },
  }
}

function settings() {
  return {
    webServer: fakeWebServer(),
    config: { vaultPath: '/tmp/stet-v8-route-test.sqlite' },
    env: { STET_VAULT_KEY_HEX: 'ab'.repeat(32), STET_IPC_SOCKET: '/tmp/stet-v8-route-test.sock' },
    logger: { error() {}, warn() {} },
  }
}

test('v8 route is an authenticated exact route with a bounded allowlist', () => {
  const base = settings()
  const seen = []
  const route = createStetV8Route({
    ...base,
    request: async (method, params) => {
      seen.push({ method, params })
      return { method, params }
    },
  })
  assert.equal(route.path, '/api/stet-v8')
  assert.equal(STET_V8_API_PATH, '/api/stet-v8')
  assert.equal(base.webServer.registrations.length, 1)
  assert.equal(base.webServer.registrations[0].kind, 'exact')
  assert.equal(base.webServer.registrations[0].path, '/api/stet-v8')
  assert.equal(base.webServer.registrations[0].auth, 'required')
  assert.equal(STET_V8_METHODS.includes('field_state'), true)
  assert.equal(STET_V8_METHODS.includes('propose_arrow'), true)
  // The v8 composer's write path is on the browser allowlist; secrets and v7 methods are not.
  assert.equal(STET_V8_METHODS.includes('create_document'), true)
  assert.equal(STET_V8_METHODS.includes('upsert_live_projection'), true)
  assert.equal(STET_V8_METHODS.includes('settle_live_projections'), true)
  assert.equal(STET_V8_METHODS.includes('delete_live_projection'), true)
  assert.equal(STET_V8_METHODS.includes('export_recovery_phrase'), false)
  assert.equal(STET_V8_METHODS.includes('shutdown'), false)
  assert.equal(STET_V8_METHODS.includes('importDshTurn'), false)
  assert.equal(STET_V8_METHODS.includes('acceptMarginCard'), false)
  assert.equal(STET_V8_METHODS.includes('state'), false)
  assert.equal(route.settings.keyHex, undefined, 'the vault key is not part of the route settings')
  assert.equal(route.daemonPid, null, 'nothing is spawned before the first call')
})

test('v8 envelope returns field_state and refuses unknown/unlisted methods', async () => {
  let called = null
  const route = createStetV8Route({
    ...settings(),
    request: async (method, params) => {
      called = { method, params }
      return { ok: 'v8', method, params }
    },
  })
  assert.deepEqual(await route.call('field_state', {}), {
    ok: true, value: { ok: 'v8', method: 'field_state', params: {} },
  })
  assert.equal(called.method, 'field_state')
  const unknown = await route.call('drop_everything', {})
  assert.equal(unknown.ok, false)
  assert.equal(unknown.error.code, 'unknown_method')
  const wrong = await route.call('search_field', [])
  assert.equal(wrong.ok, false)
  assert.equal(wrong.error.code, 'invalid_request')
})

test('v8 request errors become ok:false envelopes and never throw', async () => {
  const route = createStetV8Route({
    ...settings(),
    request: async () => {
      throw Object.assign(new Error('vault closed'), { code: 'vault_unavailable' })
    },
  })
  const result = await route.call('search_field', { query: 'x' })
  assert.deepEqual(result, { ok: false, error: { code: 'vault_unavailable', message: 'vault closed' } })

  const handler = createV8ApiHandler({
    request: async () => { throw new Error('secret internal failure') },
    logger: { error() {}, warn() {} },
  })
  const internal = await handler('field_state', {})
  assert.equal(internal.ok, false)
  assert.equal(internal.error.code, 'internal')
})

test('v8 route validates its injected request seam', () => {
  assert.throws(() => createV8ApiHandler({}), /requires a request function/)
  assert.throws(() => createV8HostCaller({}), /requires a request function/)
  const base = settings()
  const route = createStetV8Route({ ...base, request: async () => ({}) })
  assert.equal(typeof route.dispose, 'function')
  assert.equal(typeof route.hostCall, 'function')
})

test('STET_V8_METHODS exposes the unified v8 browser surface while keeping import_dsh_turn host-only via hostCall', async () => {
  const expectedBrowserMethods = [
    'health',
    'field_state',
    'search_field',
    'walk_arrows',
    'get_node_subgraph',
    'propose_arrow',
    'create_document',
    'upsert_live_projection',
    'settle_live_projections',
    'delete_live_projection',
    'save_essay_draft',
    'settle_edition',
    'ingest_trace',
    'ingest_v8_pulse',
    'set_visibility',
    'update_local_meta',
    'create_arrow',
    'attest_arrow',
    'vote_arrow',
    'resolve_margin_card',
    'export_jsonl',
    'import_jsonl',
  ]
  for (const method of expectedBrowserMethods) {
    assert.equal(STET_V8_METHODS.includes(method), true, `expected ${method} in STET_V8_METHODS`)
  }
  for (const forbidden of ['importDshTurn', 'import_dsh_turn', 'export_recovery_phrase', 'shutdown', 'propose_margin_card']) {
    assert.equal(STET_V8_METHODS.includes(forbidden), false, `expected ${forbidden} NOT in STET_V8_METHODS`)
  }

  const seen = []
  const route = createStetV8Route({
    ...settings(),
    request: async (method, params) => {
      seen.push({ method, params })
      return { imported: true, method, params }
    },
  })

  // Browser call blocks importDshTurn and import_dsh_turn
  assert.equal((await route.call('importDshTurn', {})).error.code, 'unknown_method')
  assert.equal((await route.call('import_dsh_turn', {})).error.code, 'unknown_method')
  assert.equal(seen.length, 0)

  // Host call aliases importDshTurn -> import_dsh_turn
  const imported = await route.hostCall('importDshTurn', { session_id: 's1', turn: 0 })
  assert.equal(imported.ok, true)
  assert.equal(seen.length, 1)
  assert.deepEqual(seen[0], { method: 'import_dsh_turn', params: { session_id: 's1', turn: 0 } })
})

test('index.js apply in v8 mode wires registerDshImportHook onto v8Route.hostCall', async () => {
  const listeners = []
  const effects = []
  const webServer = fakeWebServer()
  const ctx = {
    get(name) {
      if (name === 'webServer') return webServer
      return undefined
    },
    on(name, listener, options) {
      const entry = { name, listener, options, removed: false }
      listeners.push(entry)
      return () => { entry.removed = true; return true }
    },
    effect(execute, label) {
      const cleanup = execute()
      effects.push({ cleanup, label })
      return () => cleanup?.()
    },
  }

  const savedKey = process.env.STET_VAULT_KEY_HEX
  const savedDb = process.env.STET_VAULT_DB
  process.env.STET_VAULT_KEY_HEX = 'cd'.repeat(32)
  process.env.STET_VAULT_DB = '/tmp/stet-v8-dsh-import-wiring.sqlite'
  try {
    plugin.apply(ctx, { v8Field: true })
    assert.equal(listeners.length, 1, 'session/event listener is registered in v8 mode when ctx.on is available')
    assert.equal(listeners[0].name, 'session/event')
    assert.deepEqual(listeners[0].options, { global: true })
    assert.deepEqual(effects.map((e) => e.label), ['stet: HTTP route'])
    for (const effect of effects) await effect.cleanup()
    assert.equal(listeners[0].removed, true)
  } finally {
    if (savedKey === undefined) delete process.env.STET_VAULT_KEY_HEX
    else process.env.STET_VAULT_KEY_HEX = savedKey
    if (savedDb === undefined) delete process.env.STET_VAULT_DB
    else process.env.STET_VAULT_DB = savedDb
  }
})
