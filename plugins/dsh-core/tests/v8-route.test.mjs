import assert from 'node:assert/strict'
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import * as plugin from '../index.js'
import { isKeychainSentinel, readOrCreateKey, resolveVaultSettings } from '../host/vault.js'
import {
  createStetV8Route,
  createV8ApiHandler,
  createV8HostCaller,
  projectConsoleFieldState,
  projectPaletteFieldState,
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
    'get_memome_strands',
    'get_meme_web',
    'get_chronology_findings',
    'resolve_inbox_item',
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
    const sessionListener = listeners.find((l) => l.name === 'session/event')
    const preStepListener = listeners.find((l) => l.name === 'agent/pre-step')
    assert.ok(sessionListener, 'session/event listener is registered when ctx.on is available')
    assert.ok(preStepListener, 'agent/pre-step collision listener is registered when ontologyEnabled !== false')
    assert.deepEqual(sessionListener.options, { global: true })
    assert.deepEqual(effects.map((e) => e.label), ['stet-core: /api/stet-v8 route'])
    for (const effect of effects) await effect.cleanup()
    assert.equal(sessionListener.removed, true)
  } finally {
    if (savedKey === undefined) delete process.env.STET_VAULT_KEY_HEX
    else process.env.STET_VAULT_KEY_HEX = savedKey
    if (savedDb === undefined) delete process.env.STET_VAULT_DB
    else process.env.STET_VAULT_DB = savedDb
  }
})

test('vault.js recognizes Keychain sentinel vault.key cleanly without throwing', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'stet-keychain-sentinel-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  assert.equal(isKeychainSentinel('keychain:com.stet.vault:default\n'), true)
  assert.equal(isKeychainSentinel('keychain:svc:acct:with:colon'), true)
  assert.equal(isKeychainSentinel('keychain::acct'), false)
  assert.equal(isKeychainSentinel('keychain:svc:'), false)
  assert.equal(isKeychainSentinel('keychain:svc:a\nb'), false)
  assert.equal(isKeychainSentinel('ab'.repeat(32)), false)

  const keyFile = join(dir, 'vault.key')
  writeFileSync(keyFile, 'keychain:com.stet.vault:primary\n', { mode: 0o644 })

  assert.equal(readOrCreateKey(keyFile), null)
  assert.equal(statSync(keyFile).mode & 0o777, 0o600)

  const resolved = resolveVaultSettings({
    config: { vaultPath: join(dir, 'vault.db'), keyPath: keyFile },
    env: {},
    profileDir: dir,
  })
  assert.equal(resolved.keyPath, keyFile)
  assert.equal(resolved.keyHex, null)
  assert.equal(resolved.keychainWrapped, true)

  const badKeyFile = join(dir, 'bad.key')
  writeFileSync(badKeyFile, 'keychain:missing-account:\n', { mode: 0o600 })
  assert.throws(
    () => resolveVaultSettings({ config: { vaultPath: join(dir, 'vault.db'), keyPath: badKeyFile }, env: {} }),
    /64-character hex/,
  )
})

test('v8-route spawnDaemon passes STET_VAULT_KEY_FILE for vault.key (including Keychain) and only passes STET_VAULT_KEY_HEX when explicitly provided', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'stet-v8-spawn-env-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  const fakeVaultd = join(dir, 'fake-vaultd')
  const envOutPath = join(dir, 'spawned-env.json')
  writeFileSync(
    fakeVaultd,
    `#!/usr/bin/env node
const fs = require('node:fs');
const net = require('node:net');
const sock = process.env.STET_IPC_SOCKET;
fs.writeFileSync(${JSON.stringify(envOutPath)}, JSON.stringify({
  STET_VAULT_KEY_FILE: process.env.STET_VAULT_KEY_FILE ?? null,
  STET_VAULT_KEY_HEX: process.env.STET_VAULT_KEY_HEX ?? null,
  STET_VAULT_DB: process.env.STET_VAULT_DB ?? null,
}));
const srv = net.createServer((c) => {
  c.setEncoding('utf8');
  let buf = '';
  c.on('data', (chunk) => {
    buf += chunk;
    let idx;
    while ((idx = buf.indexOf('\\n')) !== -1) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
      if (!line.trim()) continue;
      const req = JSON.parse(line);
      c.write(JSON.stringify({ id: req.id, ok: true, value: { schema_version: 8 } }) + '\\n');
    }
  });
});
srv.listen(sock);
setTimeout(() => process.exit(0), 5000).unref();
`,
    { mode: 0o755 },
  )
  chmodSync(fakeVaultd, 0o755)

  // Case 1: Keychain-wrapped vault.key (even if parent env has STET_VAULT_KEY_HEX, config.keyPath wins and strips KEY_HEX)
  const keyFile = join(dir, 'vault.key')
  writeFileSync(keyFile, 'keychain:com.stet.vault:test\n', { mode: 0o600 })
  const sock1 = join(dir, 'vault1.sock')
  const route1 = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath: join(dir, 'v1.db'), keyPath: keyFile, ipcSocket: sock1, vaultdPath: fakeVaultd },
    env: { ...process.env, STET_VAULT_KEY_HEX: '11'.repeat(32) },
    logger: { error() {}, warn() {} },
  })
  t.after(async () => {
    await route1.dispose()
    if (route1.daemonPid) { try { process.kill(route1.daemonPid, 'SIGTERM') } catch { /* ignore */ } }
  })
  const h1 = await route1.call('health', {})
  assert.equal(h1.ok, true)
  assert.equal(existsSync(envOutPath), true)
  const env1 = JSON.parse(readFileSync(envOutPath, 'utf8'))
  assert.equal(env1.STET_VAULT_KEY_FILE, keyFile)
  assert.equal(env1.STET_VAULT_KEY_HEX, null, 'vault.key-backed daemons never receive STET_VAULT_KEY_HEX')

  // Case 2: Explicit config.vaultKeyHex passes STET_VAULT_KEY_HEX and omits STET_VAULT_KEY_FILE
  const sock2 = join(dir, 'vault2.sock')
  const route2 = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath: join(dir, 'v2.db'), vaultKeyHex: '22'.repeat(32), ipcSocket: sock2, vaultdPath: fakeVaultd },
    env: { ...process.env, STET_VAULT_KEY_FILE: '/should/not/pass' },
    logger: { error() {}, warn() {} },
  })
  t.after(async () => {
    await route2.dispose()
    if (route2.daemonPid) { try { process.kill(route2.daemonPid, 'SIGTERM') } catch { /* ignore */ } }
  })
  const h2 = await route2.call('health', {})
  assert.equal(h2.ok, true)
  const env2 = JSON.parse(readFileSync(envOutPath, 'utf8'))
  assert.equal(env2.STET_VAULT_KEY_HEX, '22'.repeat(32))
  assert.equal(env2.STET_VAULT_KEY_FILE, null)
})

test('set_model_routing rejects invalid or blocked api_key_env identifiers without echoing rejected values', async () => {
  const forwarded = []
  const route = createStetV8Route({
    ...settings(),
    request: async (method, params) => {
      forwarded.push({ method, params })
      return { ok: true }
    },
  })

  // Valid uppercase POSIX env identifier passes through
  const valid = await route.call('set_model_routing', {
    compile: { route: 'deepseek/deepseek-chat', api_key_env: 'DEEPSEEK_API_KEY' },
  })
  assert.equal(valid.ok, true)
  assert.equal(forwarded.length, 1)

  const rejectedValues = [
    'sk-super-secret-value-999',
    'lowercase_key',
    'BAD-DASH',
    'STET_VAULT_KEY_HEX',
    'STET_VAULT_KEY_FILE',
    'STET_VAULT_DB',
    'STET_IPC_SOCKET',
  ]
  for (const bad of rejectedValues) {
    const res = await route.call('set_model_routing', {
      compile: { route: 'deepseek/deepseek-chat', api_key_env: bad },
    })
    assert.equal(res.ok, false, `expected ${bad} to be rejected`)
    assert.equal(res.error.code, 'invalid_params')
    assert.equal(res.error.message.includes(bad), false, `error must never echo rejected api_key_env: ${bad}`)
  }
  assert.equal(forwarded.length, 1, 'none of the rejected set_model_routing payloads reached baseRequest')
})

test('V8SocketClient clears partial JSON buffer on socket close so reconnect parses cleanly', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'stet-v8-sock-reset-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const sockPath = join(dir, 'vault.sock')
  const noopVaultd = join(dir, 'noop-vaultd')
  writeFileSync(noopVaultd, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
  chmodSync(noopVaultd, 0o755)

  let reqCount = 0
  const sockets = new Set()
  const server = createServer((socket) => {
    sockets.add(socket)
    socket.on('close', () => sockets.delete(socket))
    socket.setEncoding('utf8')
    let buf = ''
    socket.on('data', (chunk) => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl === -1) return
      const req = JSON.parse(buf.slice(0, nl))
      buf = buf.slice(nl + 1)
      reqCount += 1
      if (reqCount === 1) {
        // Write a partial JSON line with no newline and drop the connection (simulating daemon crash)
        socket.write('{"id":1,"ok":true,"value":{"partial":')
        socket.destroy()
      } else {
        socket.write(`${JSON.stringify({ id: req.id, ok: true, value: { recovered: true } })}\n`)
      }
    })
  })
  await new Promise((resolve) => server.listen(sockPath, resolve))
  t.after(() => {
    for (const s of sockets) s.destroy()
    server.close()
  })

  const route = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath: join(dir, 'vault.db'), vaultKeyHex: 'ab'.repeat(32), ipcSocket: sockPath, vaultdPath: noopVaultd },
    env: {},
    logger: { error() {}, warn() {} },
  })
  t.after(() => route.dispose())

  // First request hits conn #1 (partial JSON + abrupt close), clears buffer on close, reconnects, and parses cleanly!
  const res = await route.call('health', {})
  assert.equal(reqCount, 2, 'client reconnected and retried after abrupt close')
  assert.equal(res.ok, true, JSON.stringify(res))
  assert.deepEqual(res.value, { recovered: true })
})

test('V8SocketClient reads multi-megabyte chunked JSON lines in linear O(N) time without timing out', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'stet-v8-large-line-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const sockPath = join(dir, 'vault.sock')
  const noopVaultd = join(dir, 'noop-vaultd')
  writeFileSync(noopVaultd, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
  chmodSync(noopVaultd, 0o755)

  // ~16 MB payload with multibyte UTF-8 characters split across ~2,000 8 KB chunks.
  const bigBlob = 'αβγ—essay—'.repeat(1_200_000)
  const server = createServer((socket) => {
    socket.on('data', (chunk) => {
      const nl = chunk.indexOf(0x0a)
      if (nl === -1) return
      const req = JSON.parse(chunk.subarray(0, nl).toString('utf8'))
      const payload = Buffer.from(`${JSON.stringify({ id: req.id, ok: true, value: { size: bigBlob.length, blob: bigBlob } })}\n`, 'utf8')
      const chunkSize = 8192
      let off = 0
      const pump = () => {
        while (off < payload.length) {
          const end = Math.min(off + chunkSize, payload.length)
          const ok = socket.write(payload.subarray(off, end))
          off = end
          if (!ok) {
            socket.once('drain', pump)
            return
          }
        }
      }
      pump()
    })
  })
  await new Promise((resolve) => server.listen(sockPath, resolve))
  t.after(() => server.close())

  const route = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath: join(dir, 'vault.db'), vaultKeyHex: 'ab'.repeat(32), ipcSocket: sockPath, vaultdPath: noopVaultd },
    env: {},
    logger: { error() {}, warn() {} },
  })
  t.after(() => route.dispose())

  const started = Date.now()
  const res = await route.call('field_state', {})
  const elapsedMs = Date.now() - started
  assert.equal(res.ok, true, JSON.stringify(res.error))
  assert.equal(res.value.size, bigBlob.length)
  assert.equal(res.value.blob.length, bigBlob.length)
  assert.ok(elapsedMs < 5000, `expected linear-time parse (<5000ms), got ${elapsedMs}ms`)
})

test('v8 route coalesces concurrent identical field_state calls and projects scope:palette fallback cleanly', async () => {
  let baseCalls = 0
  let releaseFirst
  const fullState = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [
      { id: 'essay_1', kind: 'block', parent_id: null, visibility: 'public', content: '# Essay', meta_json: '{}', local_meta_json: '{"essay":true}' },
      { id: 'block_1', kind: 'block', parent_id: 'essay_1', visibility: 'public', content: 'Body paragraph', meta_json: '{}', local_meta_json: '{}' },
      { id: 'turn_1', kind: 'turn_user', parent_id: null, visibility: 'public', content: 'Imported chat prompt', meta_json: '{}', local_meta_json: '{}' },
      { id: 'meme_1', kind: 'meme', parent_id: null, visibility: 'public', content: 'logos', meta_json: '{}', local_meta_json: '{}' },
    ],
    arrows: [
      { id: 'a1', source_id: 'block_1', target_id: 'meme_1', role: 'associative', type: 'tagged_with', status: 'canon' },
      { id: 'a2', source_id: 'turn_1', target_id: 'meme_1', role: 'associative', type: 'tagged_with', status: 'proposed' },
    ],
    live_projections: [{ doc_id: 'essay_1', block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Essay', head_hash: 'h', updated_at: 1 }],
    margin_cards: [],
    delegations: [],
    attestations: [{ id: 'att_1' }],
  }

  const route = createStetV8Route({
    ...settings(),
    request: async (method) => {
      if (method === 'field_state') {
        baseCalls += 1
        if (baseCalls === 1) {
          await new Promise((resolve) => { releaseFirst = resolve })
        }
        return JSON.parse(JSON.stringify(fullState))
      }
      return { ok: true }
    },
  })

  // Two concurrent identical palette field_state calls share ONE underlying daemon request
  const p1 = route.call('field_state', { scope: 'palette', active_doc_id: 'essay_1' })
  const p2 = route.call('field_state', { scope: 'palette', active_doc_id: 'essay_1' })
  await new Promise((resolve) => setTimeout(resolve, 10))
  releaseFirst()
  const [r1, r2] = await Promise.all([p1, p2])
  assert.equal(baseCalls, 1)
  assert.equal(r1.ok, true)
  assert.equal(r2.ok, true)
  assert.equal(r1.value.scoped, 'palette')
  assert.deepEqual(r1.value.nodes.map((n) => n.id).sort(), ['block_1', 'essay_1', 'meme_1'])
  assert.deepEqual(r1.value.arrows.map((a) => a.id), ['a1'])
  assert.deepEqual(r1.value.attestations, [])

  // Direct projection preserves fail-closed vault_only links
  const projected = projectPaletteFieldState(fullState, 'essay_1')
  assert.equal(projected.nodes.some((n) => n.id === 'turn_1'), false)
})

test('v8 route projects scope:console fallback cleanly, strips turns/bursts, bounds counts, and preserves proposed arrows', async () => {
  const fullState = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [
      { id: 'essay_1', kind: 'motif', parent_id: null, visibility: 'public', content: '# Essay', meta_json: '{}', local_meta_json: '{"essay":true}', created_at: 10 },
      { id: 'blk_1', kind: 'block', parent_id: 'essay_1', visibility: 'public', content: 'Child claim', meta_json: '{}', local_meta_json: '{}', created_at: 20 },
      { id: 'blk_2', kind: 'block', parent_id: null, visibility: 'public', content: 'Second root claim', meta_json: '{}', local_meta_json: '{}', created_at: 30 },
      { id: 'turn_cli', kind: 'turn_user', parent_id: null, visibility: 'vault_only', content: 'Captured CLI prompt', meta_json: '{}', local_meta_json: '{}', created_at: 40 },
      { id: 'burst_1', kind: 'snapshot', parent_id: 'essay_1', visibility: 'vault_only', content: 'burst', meta_json: '{"snapshot_role":"l2_burst"}', local_meta_json: '{}', created_at: 50 },
    ],
    arrows: [
      { id: 'arr_prop', source_id: 'blk_2', target_id: 'essay_1', role: 'associative', type: 'supports', status: 'proposed', created_at: 60 },
      { id: 'arr_canon', source_id: 'blk_1', target_id: 'essay_1', role: 'causal', type: 'replies_to', status: 'canon', created_at: 55 },
      { id: 'arr_turn', source_id: 'turn_cli', target_id: 'essay_1', role: 'associative', type: 'tagged_with', status: 'canon', created_at: 65 },
    ],
    live_projections: [],
    margin_cards: [],
    delegations: [],
    attestations: [{ id: 'att_heavy' }],
  }

  let calls = 0
  const route = createStetV8Route({
    ...settings(),
    request: async (method) => {
      if (method === 'field_state') {
        calls += 1
        return JSON.parse(JSON.stringify(fullState))
      }
      return { ok: true }
    },
  })

  const res = await route.call('field_state', { scope: 'console', node_limit: 3, arrow_limit: 1 })
  assert.equal(calls, 1)
  assert.equal(res.ok, true)
  assert.equal(res.value.scoped, 'console')
  assert.deepEqual(res.value.attestations, [])
  assert.equal(res.value.counts.dsh_turn_count, 1)
  assert.equal(res.value.counts.burst_count, 1)
  assert.equal(res.value.counts.total_matching_nodes, 3)
  assert.equal(res.value.nodes.some((n) => n.id === 'turn_cli'), false)
  assert.equal(res.value.nodes.some((n) => n.id === 'burst_1'), false)
  // Proposed arrow is prioritized over canon arrows under arrow_limit: 1
  assert.deepEqual(res.value.arrows.map((a) => a.id), ['arr_prop'])
  assert.equal(res.value.counts.truncated_arrows, true)

  // Tight node_limit truncates non-priority nodes cleanly
  const tightNodes = projectConsoleFieldState(fullState, { node_limit: 2, arrow_limit: 10 })
  assert.equal(tightNodes.counts.truncated_nodes, true)
  assert.equal(tightNodes.nodes.length, 2)

  // Direct helper with include_dsh_turns: true includes captured turns
  const withTurns = projectConsoleFieldState(fullState, { include_dsh_turns: true, node_limit: 20, arrow_limit: 20 })
  assert.equal(withTurns.nodes.some((n) => n.id === 'turn_cli'), true)
  assert.equal(withTurns.nodes.some((n) => n.id === 'burst_1'), false)
})

test('v8 route exposes list_available_models from DSH llm service and compile_meme_graph manual trigger', async () => {
  const compileCalls = []
  const fakeLlm = {
    listProviders: () => [
      { id: 'deepseek', name: 'DeepSeek' },
      { id: 'google', name: 'Google Gemini' },
    ],
    listModels: async (provider) => (
      provider === 'deepseek'
        ? [{ id: 'deepseek-chat', name: 'DeepSeek Chat' }]
        : [{ id: 'gemini-2.5-flash', name: 'Gemini 2.5 Flash' }]
    ),
  }
  const route = createStetV8Route({
    ...settings(),
    getLlm: () => fakeLlm,
    getAgentDefaultModel: () => ({ provider: 'deepseek', model: 'deepseek-reasoner' }),
    ontologyCompiler: {
      compileMemeGraphNow: async (opts) => {
        compileCalls.push(opts)
        return { action: 'COMPILE', wrote: 3, model: 'deepseek/deepseek-chat' }
      },
    },
    request: async (method) => {
      if (method === 'get_model_routing') {
        return {
          config: { compile: { route: 'deepseek/deepseek-chat', enabled: true } },
          effective: { compile: { role: 'compile', route: 'deepseek/deepseek-chat', enabled: true, source: 'vault' } },
        }
      }
      return { ok: true }
    },
  })

  const listed = await route.call('list_available_models', {})
  assert.equal(listed.ok, true)
  assert.equal(listed.value.providers.length, 2)
  assert.ok(listed.value.models.some((m) => m.route === 'deepseek/deepseek-chat'))
  assert.ok(listed.value.models.some((m) => m.route === 'google/gemini-2.5-flash'))
  assert.equal(listed.value.agent_default_model, 'deepseek/deepseek-reasoner')
  assert.equal(listed.value.model_routing.effective.compile.route, 'deepseek/deepseek-chat')

  const compiled = await route.call('compile_meme_graph', { doc_id: 'doc_1', session_id: 'sess_1' })
  assert.equal(compiled.ok, true)
  assert.equal(compiled.value.action, 'COMPILE')
  assert.equal(compiled.value.wrote, 3)
  assert.deepEqual(compileCalls, [{ docId: 'doc_1', sessionId: 'sess_1', force: true }])
})
