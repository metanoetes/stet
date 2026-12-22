import assert from 'node:assert/strict'
import { EventEmitter } from 'node:events'
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Duplex } from 'node:stream'
import test from 'node:test'

import {
  createStetV8Route,
  createV8ApiHandler,
  resolveVaultdBinary,
  STET_V8_API_PATH,
  STET_V8_METHODS,
  vaultdCandidates,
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

test('v8 route is an authenticated exact route with the full Protocol v1 UI allowlist', () => {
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

  const expectedMethods = [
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
    'set_node_visibility',
    'attest_standing',
    'census_state',
    'seed_census',
    'answer_census',
    'export_jsonl',
    'import_peer_jsonl',
    'render_credo',
    'diff_census',
  ]
  for (const method of expectedMethods) {
    assert.equal(STET_V8_METHODS.includes(method), true, `expected ${method} in STET_V8_METHODS`)
  }

  // Forbidden / internal methods stay strictly off the browser allowlist.
  assert.equal(STET_V8_METHODS.includes('export_recovery_phrase'), false)
  assert.equal(STET_V8_METHODS.includes('shutdown'), false)
  assert.equal(STET_V8_METHODS.includes('acceptMarginCard'), false)
  assert.equal(STET_V8_METHODS.includes('state'), false)
  assert.equal(STET_V8_METHODS.includes('replay_node_lineage'), false)
})

test('v8 envelope forwards allowlisted methods and refuses unknown/unlisted methods', async () => {
  const seen = []
  const route = createStetV8Route({
    ...settings(),
    request: async (method, params) => {
      seen.push({ method, params })
      return { ok: 'v8', method, params }
    },
  })
  assert.deepEqual(await route.call('field_state', {}), {
    ok: true, value: { ok: 'v8', method: 'field_state', params: {} },
  })
  assert.deepEqual(await route.call('set_node_visibility', { node_id: 'n1', visibility: 'public' }), {
    ok: true,
    value: { ok: 'v8', method: 'set_node_visibility', params: { node_id: 'n1', visibility: 'public' } },
  })
  assert.deepEqual(await route.call('attest_standing', { target_id: 'a1', standing: 'canon' }), {
    ok: true,
    value: { ok: 'v8', method: 'attest_standing', params: { target_id: 'a1', standing: 'canon' } },
  })
  assert.deepEqual(await route.call('answer_census', { prompt_id: 'p1', mode: 'vote', target_option_id: 'o1', preference: 'prefers' }), {
    ok: true,
    value: {
      ok: 'v8',
      method: 'answer_census',
      params: { prompt_id: 'p1', mode: 'vote', target_option_id: 'o1', preference: 'prefers' },
    },
  })
  assert.deepEqual(await route.call('render_credo', { format: 'markdown', include_staged: true }), {
    ok: true,
    value: { ok: 'v8', method: 'render_credo', params: { format: 'markdown', include_staged: true } },
  })
  assert.deepEqual(await route.call('diff_census', { jsonl: '{}' }), {
    ok: true,
    value: { ok: 'v8', method: 'diff_census', params: { jsonl: '{}' } },
  })
  assert.equal(seen.length, 6)

  const unknown = await route.call('drop_everything', {})
  assert.equal(unknown.ok, false)
  assert.equal(unknown.error.code, 'unknown_method')
  const phrase = await route.call('export_recovery_phrase', {})
  assert.equal(phrase.ok, false)
  assert.equal(phrase.error.code, 'unknown_method')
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

test('v8 route validates its injected request seam and preserves legacy vaultdCandidates helpers', (t) => {
  assert.throws(() => createV8ApiHandler({}), /requires a request function/)
  const base = settings()
  const route = createStetV8Route({ ...base, request: async () => ({}) })
  assert.equal(typeof route.dispose, 'function')
  assert.equal(route.settings.keyHex, undefined)

  const dir = mkdtempSync(join(tmpdir(), 'stet-vaultd-compat-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const fakeVaultd = join(dir, 'stet-vaultd')
  writeFileSync(fakeVaultd, '#!/bin/sh\n', { mode: 0o755 })
  assert.equal(vaultdCandidates({ config: { vaultdPath: fakeVaultd } })[0], fakeVaultd)
  assert.equal(resolveVaultdBinary({ config: { vaultdPath: fakeVaultd } }), fakeVaultd)
})

test('v8 route spawns unified stet daemon via resolveDaemonCommand and speaks framed JSON-RPC', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'stet-v8-spawn-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const fakeStet = join(dir, 'stet')
  writeFileSync(fakeStet, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
  chmodSync(fakeStet, 0o755)

  const vaultPath = join(dir, 'vault.db')
  const socketPath = join(dir, 'v.sock')
  let daemonStarted = false
  const spawnedCalls = []

  const spawnImpl = (command, args, options) => {
    spawnedCalls.push({ command, args, env: options.env })
    daemonStarted = true
    return new EventEmitter()
  }

  const connectImpl = (targetPath) => {
    assert.equal(targetPath, socketPath)
    const sock = new Duplex({
      read() {},
      write(chunk, _enc, cb) {
        const lines = chunk.toString('utf8').split('\n').filter(Boolean)
        for (const line of lines) {
          const msg = JSON.parse(line)
          queueMicrotask(() => {
            sock.push(
              `${JSON.stringify({
                id: msg.id,
                ok: true,
                value: { method: msg.method, params: msg.params, ready: true },
              })}\n`,
            )
          })
        }
        cb()
      },
    })
    queueMicrotask(() => {
      if (!daemonStarted) {
        sock.emit('error', Object.assign(new Error('connect ENOENT'), { code: 'ENOENT' }))
      } else {
        sock.emit('connect')
      }
    })
    return sock
  }

  const route = createStetV8Route({
    webServer: fakeWebServer(),
    config: {
      stetBin: fakeStet,
      vaultPath,
      ipcSocket: socketPath,
    },
    env: { STET_VAULT_KEY_HEX: 'cd'.repeat(32), PATH: '' },
    spawnImpl,
    connectImpl,
    logger: { error() {}, warn() {} },
  })
  t.after(() => route.dispose())

  const health = await route.call('health', {})
  assert.deepEqual(health, {
    ok: true,
    value: { method: 'health', params: {}, ready: true },
  })
  assert.equal(spawnedCalls.length, 1)
  assert.equal(spawnedCalls[0].command, fakeStet)
  assert.deepEqual(spawnedCalls[0].args, ['daemon'])
  assert.equal(spawnedCalls[0].env.STET_VAULT_DB, vaultPath)
  assert.equal(spawnedCalls[0].env.STET_VAULT_KEY_HEX, 'cd'.repeat(32))
  assert.equal(spawnedCalls[0].env.STET_IPC_SOCKET, socketPath)
})
