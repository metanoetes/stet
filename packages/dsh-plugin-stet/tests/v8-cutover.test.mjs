// Stage 1 cutover: v8 is the single live vault when the plugin runs in v8 mode.
//
// Host-level (no binaries needed): with `v8Field: true` the plugin registers only `/api/stet-v8`
// (plus the vault-independent essay file bridge), never starts the v7 `stet-vault-host` sidecar,
// and registers none of the v7 orchestrators/tools. With the flag off the legacy `/api/stet` route
// is back and no v8 route exists. Daemon-level (skipped when the Rust binaries are not built):
// the real `stet-vaultd` runs document → draft → settle → read over the UDS socket, a v8-mode
// `apply` serves through a shared daemon without touching the v7 sidecar, and a real v7 file is
// migrated 7 → 8 on first open — after which the v7 store refuses it, which is exactly why the
// legacy route must stay off that file.

import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createConnection } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import * as plugin from '../index.js'
import { createStetRoute } from '../host/route.js'
import { resolveSidecarBinary } from '../host/sidecar.js'
import { createStetV8Route, resolveVaultdBinary, STET_V8_METHODS } from '../host/v8-route.js'
import { isV8ProbeResponse, V8_PROBE_METHOD } from '../src/head-mode.js'

const KEY_HEX = '7e'.repeat(32)
const VAULTD_MISSING = 'stet-vaultd is not built; run cargo build -p stet-vault --bin stet-vaultd'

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

function fakeCtx(webServer, directory) {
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
  return {
    effects,
    toolDefs,
    ctx: {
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
    },
  }
}

async function invokeHttp(handler, body) {
  const req = {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    async *[Symbol.asyncIterator]() {
      yield Buffer.from(JSON.stringify(body))
    },
  }
  const response = {
    status: 0,
    headers: {},
    text: '',
    setHeader() {},
    writeHead(status, headers) {
      response.status = status
      response.headers = headers
    },
    end(text) {
      response.text = text ?? ''
    },
  }
  await handler(req, response)
  return { status: response.status, body: JSON.parse(response.text) }
}

/** A fake v7 sidecar binary that records being executed and then fails loudly. */
function sentinelSidecar(directory) {
  const marker = join(directory, 'v7-sidecar-was-started')
  const script = join(directory, 'stet-vault-host')
  writeFileSync(script, `#!/bin/sh\ntouch "${marker}"\nexit 97\n`)
  chmodSync(script, 0o755)
  return { script, marker }
}

function saveEnv(t, names) {
  const saved = Object.fromEntries(names.map((name) => [name, process.env[name]]))
  t.after(() => {
    for (const [name, value] of Object.entries(saved)) {
      if (value === undefined) delete process.env[name]
      else process.env[name] = value
    }
  })
}

test('isV8Mode is strict: only an explicit true selects the v8 head', () => {
  assert.equal(plugin.isV8Mode({ v8Field: true }), true)
  for (const value of [{}, { v8Field: false }, { v8Field: 'true' }, { v8Field: 1 }, null, undefined]) {
    assert.equal(plugin.isV8Mode(value), false, JSON.stringify(value))
  }
})

test('v8 mode: apply registers only the v8 vault route, no v7 tools, and never starts the v7 sidecar', async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v8-cutover-'))
  const sentinel = sentinelSidecar(directory)
  saveEnv(t, ['STET_VAULT_DB', 'STET_VAULT_KEY_HEX', 'STET_VAULT_HOST_BIN'])
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  process.env.STET_VAULT_DB = join(directory, 'vault.db')
  process.env.STET_VAULT_KEY_HEX = KEY_HEX
  process.env.STET_VAULT_HOST_BIN = sentinel.script

  const webServer = fakeWebServer()
  const { ctx, effects, toolDefs } = fakeCtx(webServer, directory)
  plugin.apply(ctx, { v8Field: true })

  assert.deepEqual(webServer.registrations.map((row) => row.path), ['/api/stet-v8', '/api/stet-essay', '/api/stet-cjk'])
  assert.ok(webServer.registrations.every((row) => row.kind === 'exact' && row.auth === 'required'))
  assert.equal(webServer.registrations.some((row) => row.path === '/api/stet'), false,
    'the legacy v7 route is not registered against the v8 vault file')
  assert.equal(toolDefs.length, 0, 'the v7 arrow/read tools are not registered in v8 mode')
  assert.deepEqual(effects.map((effect) => effect.label), ['stet: HTTP route'],
    'no v7 orchestrator, DSH import or taste loop effects exist in v8 mode')
  assert.equal(existsSync(sentinel.marker), false, 'apply never spawns the v7 sidecar')

  for (const effect of effects) await effect.cleanup()
  assert.equal(webServer.active, null)
  assert.equal(existsSync(sentinel.marker), false)
})

test('v7 mode: apply keeps the legacy route and registers no v8 route', async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v7-mode-'))
  const sentinel = sentinelSidecar(directory)
  saveEnv(t, ['STET_VAULT_HOST_BIN'])
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  process.env.STET_VAULT_HOST_BIN = sentinel.script

  const webServer = fakeWebServer()
  const { ctx, effects, toolDefs } = fakeCtx(webServer, directory)
  plugin.apply(ctx, { v8Field: false })

  assert.deepEqual(webServer.registrations.map((row) => row.path), ['/api/stet', '/api/stet-essay', '/api/stet-cjk'])
  assert.equal(webServer.registrations.some((row) => row.path === '/api/stet-v8'), false)
  assert.deepEqual(toolDefs.map((tool) => tool.name), [
    'stet_link', 'stet_posts', 'stet_arrows', 'stet_search', 'stet_walk', 'stet_context',
  ])
  assert.equal(effects.length, 8)
  assert.equal(existsSync(sentinel.marker), false, 'the v7 sidecar is lazy: nothing spawns before a call')
  for (const effect of effects) await effect.cleanup()
  assert.equal(toolDefs.length, 0)
})

test('the v8 browser allowlist carries the composer writes and nothing secret', () => {
  for (const method of ['create_document', 'upsert_live_projection', 'settle_live_projections', 'delete_live_projection']) {
    assert.equal(STET_V8_METHODS.includes(method), true, method)
  }
  for (const method of ['export_recovery_phrase', 'shutdown', 'importDshTurn', 'createPost', 'updatePost', 'state', 'propose_margin_card']) {
    assert.equal(STET_V8_METHODS.includes(method), false, method)
  }
})

// ---- real daemon ---------------------------------------------------------------------------

const vaultd = resolveVaultdBinary()
let vaultHost = null
try {
  vaultHost = resolveSidecarBinary()
} catch {
  vaultHost = null
}
const skipVaultd = vaultd === null ? VAULTD_MISSING : false
const skipBoth = vaultd === null
  ? VAULTD_MISSING
  : vaultHost === null ? 'stet-vault-host is not built; run cargo build -p stet-vault --bin stet-vault-host' : false

async function stopDaemon(route) {
  await route.dispose()
  const pid = route.daemonPid
  if (pid !== null) {
    try { process.kill(pid, 'SIGTERM') } catch { /* already gone */ }
  }
}

/** Start a shared daemon the way stet-mcp's operator would, and wait for its socket. */
async function startSharedDaemon(vaultPath, socketPath) {
  const child = spawn(vaultd, [], {
    env: { ...process.env, STET_VAULT_DB: vaultPath, STET_VAULT_KEY_HEX: KEY_HEX, STET_IPC_SOCKET: socketPath },
    stdio: 'ignore',
  })
  const started = Date.now()
  while (Date.now() - started < 10_000) {
    const up = await new Promise((resolvePromise) => {
      const probe = createConnection(socketPath)
      probe.once('connect', () => { probe.end(); resolvePromise(true) })
      probe.once('error', () => resolvePromise(false))
    })
    if (up) return child
    await new Promise((resolvePromise) => setTimeout(resolvePromise, 50))
  }
  child.kill('SIGTERM')
  throw new Error('shared stet-vaultd did not start within 10 seconds')
}

test('real daemon: document → draft → settle → read through the v8 route', { skip: skipVaultd }, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v8-daemon-'))
  const route = createStetV8Route({
    webServer: fakeWebServer(),
    config: {
      vaultPath: join(directory, 'vault.db'),
      vaultKeyHex: KEY_HEX,
      ipcSocket: join(directory, 'vault.sock'),
      vaultdPath: vaultd,
    },
    env: { STET_VAULT_KEY_HEX: KEY_HEX },
    logger: { error() {}, warn() {} },
  })
  t.after(async () => {
    await stopDaemon(route)
    rmSync(directory, { recursive: true, force: true })
  })

  const health = await invokeHttp(route.handler, { method: 'health', params: {} })
  assert.equal(health.status, 200)
  assert.equal(health.body.ok, true, JSON.stringify(health.body))
  assert.equal(health.body.value.schema_version, 8)
  assert.equal(route.settings.keyHex, undefined, 'the key never rides along in route settings')
  assert.notEqual(route.daemonPid, null, 'the Host started the daemon itself')

  const created = await invokeHttp(route.handler, { method: 'create_document', params: { text: 'Cutover document about orthogonal drafting' } })
  assert.equal(created.body.ok, true, JSON.stringify(created.body))
  const docId = created.body.value.id
  assert.equal(created.body.value.author_role, 'human')
  assert.equal(created.body.value.visibility, 'staged')

  const blank = await invokeHttp(route.handler, { method: 'create_document', params: { text: '   ' } })
  assert.equal(blank.body.ok, false)
  assert.equal(blank.body.error.code, 'invalid_params')

  const DRAFT_TEXT = 'A paragraph drafted in the v8 Field about orthogonal drafting.'
  const draft = await invokeHttp(route.handler, {
    method: 'upsert_live_projection',
    params: { doc_id: docId, block_id: 'draft', content: DRAFT_TEXT },
  })
  assert.equal(draft.body.ok, true, JSON.stringify(draft.body))
  assert.match(draft.body.value.head_hash, /^[0-9a-f]{64}$/, 'an absent head is a content digest')

  let state = await invokeHttp(route.handler, { method: 'field_state', params: {} })
  assert.equal(state.body.value.live_projections.length, 1)
  assert.equal(state.body.value.live_projections[0].doc_id, docId)
  assert.equal(state.body.value.nodes.length, 1, 'a draft mints nothing until settle')

  const settled = await invokeHttp(route.handler, { method: 'settle_live_projections', params: { doc_id: docId, block_ids: ['draft'] } })
  assert.equal(settled.body.ok, true, JSON.stringify(settled.body))
  assert.equal(settled.body.value.settled.length, 1)
  assert.equal(settled.body.value.remaining, 0)

  state = await invokeHttp(route.handler, { method: 'field_state', params: {} })
  assert.equal(state.body.value.live_projections.length, 0, 'the scratchpad is cleared')
  const minted = state.body.value.nodes.find((node) => node.id === settled.body.value.settled[0].node_id)
  assert.ok(minted, 'the settled block is an immutable node')
  assert.equal(minted.parent_id, docId)
  assert.equal(minted.content, DRAFT_TEXT)
  const meta = JSON.parse(minted.meta_json)
  assert.equal(meta.head_hash, settled.body.value.settled[0].head_hash)
  assert.equal(meta.settled_from.block_id, 'draft')
  const contains = state.body.value.arrows.find((arrow) => arrow.id === settled.body.value.settled[0].arrow_id)
  assert.equal(contains.role, 'structural')
  assert.equal(contains.type, 'contains')
  assert.equal(contains.status, 'canon')
  assert.equal(contains.source_id, docId)
  assert.equal(contains.target_id, minted.id)

  // FTS was written in the settle transaction; the floor is lowered because RRF over a
  // two-node corpus scores every single-route hit under the default 0.20.
  const found = await invokeHttp(route.handler, { method: 'search_field', params: { query: 'paragraph', limit: 10, min_score: 0.01 } })
  assert.equal(found.body.ok, true, JSON.stringify(found.body))
  assert.deepEqual(found.body.value.items.map((hit) => hit.node.id), [minted.id],
    'the settled node is readable through search')

  // A second draft can be discarded without minting anything.
  await invokeHttp(route.handler, { method: 'upsert_live_projection', params: { doc_id: minted.id, block_id: 'reply', content: 'throwaway' } })
  const discarded = await invokeHttp(route.handler, { method: 'delete_live_projection', params: { doc_id: minted.id, block_id: 'reply' } })
  assert.equal(discarded.body.value.deleted, true)
  state = await invokeHttp(route.handler, { method: 'field_state', params: {} })
  assert.equal(state.body.value.nodes.length, 2)
  assert.equal(state.body.value.live_projections.length, 0)

  // The browser boundary refuses methods outside the allowlist, even real daemon ones.
  const secret = await invokeHttp(route.handler, { method: 'export_recovery_phrase', params: {} })
  assert.equal(secret.body.ok, false)
  assert.equal(secret.body.error.code, 'unknown_method')

  // The client's head-mode probe is exactly that refusal: an unknown method is answered by the
  // route's own allowlist (HTTP 200, ok:false, unknown_method) before any daemon call.
  const probe = await invokeHttp(route.handler, { method: V8_PROBE_METHOD, params: {} })
  assert.equal(probe.status, 200)
  assert.equal(isV8ProbeResponse({ ok: probe.status === 200 }, probe.body), true,
    'the client recognises this Host as serving the v8 route')
})

test('real daemon: v8-mode apply serves through a shared daemon and still never starts the v7 sidecar', { skip: skipVaultd }, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v8-apply-'))
  const sentinel = sentinelSidecar(directory)
  saveEnv(t, ['STET_VAULT_DB', 'STET_VAULT_KEY_HEX', 'STET_VAULT_HOST_BIN', 'STET_IPC_SOCKET'])
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const vaultPath = join(directory, 'vault.db')
  const socketPath = join(directory, 'vault.sock')
  process.env.STET_VAULT_DB = vaultPath
  process.env.STET_VAULT_KEY_HEX = KEY_HEX
  process.env.STET_VAULT_HOST_BIN = sentinel.script
  process.env.STET_IPC_SOCKET = socketPath
  const daemon = await startSharedDaemon(vaultPath, socketPath)
  t.after(() => { try { daemon.kill('SIGTERM') } catch { /* already gone */ } })

  const webServer = fakeWebServer()
  const { ctx, effects } = fakeCtx(webServer, directory)
  plugin.apply(ctx, { v8Field: true })
  const v8 = webServer.registrations.find((row) => row.path === '/api/stet-v8')
  assert.ok(v8, 'the v8 route is registered')

  const health = await invokeHttp(v8.handler, { method: 'health', params: {} })
  assert.equal(health.body.ok, true, JSON.stringify(health.body))
  assert.equal(health.body.value.schema_version, 8)
  assert.equal(existsSync(sentinel.marker), false, 'a served v8 call never touches the v7 sidecar')
  assert.equal(existsSync(vaultPath), true, 'the shared daemon opened the configured vault file')

  for (const effect of effects) await effect.cleanup()
  assert.equal(webServer.active, null)
  assert.equal(existsSync(sentinel.marker), false)
})

test('real daemon: a v7 file migrates 7 → 8 on first open, settles migrated blocks, and the v7 store then refuses it', {
  skip: skipBoth,
}, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v8-migrate-'))
  const vaultPath = join(directory, 'vault.db')
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  // A real v7 vault with one post of two paragraphs, written by the v7 sidecar.
  const v7 = createStetRoute({
    webServer: fakeWebServer(),
    config: { vaultPath, vaultKeyHex: KEY_HEX, sidecarPath: vaultHost },
    env: { STET_VAULT_KEY_HEX: KEY_HEX },
    logger: { error() {}, warn() {} },
  })
  const post = await v7.call('createPost', { parent_post_id: null, text: 'First migrated paragraph.\n\nSecond migrated paragraph.' })
  assert.equal(post.ok, true, JSON.stringify(post))
  const postId = post.value.post_id
  assert.match(postId, /^p_/)
  await v7.dispose()

  const v8 = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath, vaultKeyHex: KEY_HEX, ipcSocket: join(directory, 'vault.sock'), vaultdPath: vaultd },
    env: { STET_VAULT_KEY_HEX: KEY_HEX },
    logger: { error() {}, warn() {} },
  })
  t.after(() => stopDaemon(v8))

  const health = await invokeHttp(v8.handler, { method: 'health', params: {} })
  assert.equal(health.body.ok, true, JSON.stringify(health.body))
  assert.equal(health.body.value.schema_version, 8, 'the same file is now v8')

  let state = await invokeHttp(v8.handler, { method: 'field_state', params: {} })
  const migrated = state.body.value.nodes.find((node) => node.id === postId)
  assert.ok(migrated, 'the v7 post is a v8 node')
  const blocks = state.body.value.live_projections.length
  assert.ok(blocks >= 1, 'the migration landed the post\'s block(s) on the scratchpad')
  assert.ok(state.body.value.live_projections.every((row) => row.doc_id === postId))

  const settled = await invokeHttp(v8.handler, { method: 'settle_live_projections', params: { doc_id: postId } })
  assert.equal(settled.body.ok, true, JSON.stringify(settled.body))
  assert.equal(settled.body.value.settled.length, blocks)
  state = await invokeHttp(v8.handler, { method: 'field_state', params: {} })
  assert.equal(state.body.value.live_projections.length, 0)
  assert.equal(state.body.value.nodes.filter((node) => node.parent_id === postId).length, blocks)
  await stopDaemon(v8)

  // The collision the cutover removes: the v7 store can no longer open this file.
  const v7Again = createStetRoute({
    webServer: fakeWebServer(),
    config: { vaultPath, vaultKeyHex: KEY_HEX, sidecarPath: vaultHost },
    env: { STET_VAULT_KEY_HEX: KEY_HEX },
    logger: { error() {}, warn() {} },
  })
  t.after(() => v7Again.dispose())
  const refused = await v7Again.call('state', {})
  assert.equal(refused.ok, false)
  assert.match(refused.error.message, /schema version mismatch/i)
})

test('apply mounts /api/stet-v8 when Cordis provides webServer asynchronously via ctx.inject', (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-v8-inject-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const ws = fakeWebServer()
  let injectedCallback = null
  const injectedDeps = []
  const effects = []
  t.after(async () => {
    for (const eff of effects.splice(0)) {
      await eff.cleanup?.()
    }
  })
  const cordisCtx = {
    get(name) {
      if (name === 'profileContext') return { dir: directory }
      return undefined // webServer is NOT yet available synchronously during apply()!
    },
    inject(deps, callback) {
      injectedDeps.push(deps)
      if (Array.isArray(deps) && deps[0] === 'webServer') {
        injectedCallback = callback
      }
    },
    effect(execute, label) {
      const cleanup = execute()
      effects.push({ cleanup, label })
      return () => cleanup?.()
    },
  }

  plugin.apply(cordisCtx, { v8Field: true, vaultKeyHex: KEY_HEX })
  assert.deepEqual(injectedDeps, [['tools'], ['systemPrompt'], ['webServer']])
  assert.equal(ws.registrations.length, 0, 'nothing registered before webServer settles')
  assert.equal(typeof injectedCallback, 'function')

  // Simulate @deepseek-ai/dsh-host-webserver providing webServer asynchronously
  injectedCallback({
    ...cordisCtx,
    webServer: ws,
    get(name) {
      if (name === 'webServer') return ws
      return cordisCtx.get(name)
    },
  })

  const paths = ws.registrations.map((r) => r.path)
  assert.ok(paths.includes('/api/stet-v8'), 'must register /api/stet-v8 once webServer settles')
  assert.ok(paths.includes('/api/stet-essay'), 'must register /api/stet-essay once webServer settles')

  for (const eff of effects) {
    eff.cleanup?.()
  }
})
