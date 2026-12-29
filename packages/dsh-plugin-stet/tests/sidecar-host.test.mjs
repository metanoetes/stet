import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import { createStetRoute } from '../host/route.js'
import { resolveSidecarBinary } from '../host/sidecar.js'

let binary = null
try {
  binary = resolveSidecarBinary()
} catch {
  binary = null
}
const unavailable = binary === null
  ? 'stet-vault-host is not built; run cargo build -p stet-vault --bin stet-vault-host'
  : false

function silentLogger() {
  return { error: () => {}, warn: () => {} }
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

function findPost(state, postId) {
  const post = state.posts.find((candidate) => candidate.post_id === postId)
  assert.ok(post, `post ${postId} is in state`)
  return post
}

function keydown(seq, hw) {
  return {
    session_id: 'sidecar-host-session',
    doc_id: '',
    node_id: null,
    seq,
    hw_ts_us: hw,
    kind: 'keydown',
    payload: {
      clock_source: 'event_timeStamp',
      key: 'a',
      code: 'KeyA',
      repeat: false,
      is_composing: false,
      modifiers: { alt: false, ctrl: false, meta: false, shift: false },
      typing_key: true,
      flight_us: null,
      rollover: false,
    },
  }
}

function keyup(seq, hw) {
  return {
    session_id: 'sidecar-host-session',
    doc_id: '',
    node_id: null,
    seq,
    hw_ts_us: hw,
    kind: 'keyup',
    payload: {
      clock_source: 'event_timeStamp',
      key: 'a',
      code: 'KeyA',
      is_composing: false,
      modifiers: { alt: false, ctrl: false, meta: false, shift: false },
      typing_key: true,
      dwell_us: 50_000,
    },
  }
}

test('real sidecar: host route round-trip, concurrent requests, burst persistence, dispose', { skip: unavailable }, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-sidecar-host-'))
  const database = join(directory, 'vault.sqlite')
  const keyFile = join(directory, 'vault.key')
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const webServer = fakeWebServer()
  const route = createStetRoute({
    webServer,
    config: { vaultPath: database, keyPath: keyFile, sidecarPath: binary },
    env: {},
    profileDir: directory,
    logger: silentLogger(),
  })
  t.after(() => route.dispose())

  assert.equal(webServer.registrations.length, 1)
  assert.equal(webServer.registrations[0].kind, 'exact')
  assert.equal(webServer.registrations[0].path, '/api/stet')
  assert.equal(webServer.registrations[0].auth, 'required')

  // The key file is generated before the sidecar starts (mode 0600, 32 bytes of hex), and the
  // sidecar itself is lazy: no process and no database until the first request.
  assert.equal(route.pid, null)
  assert.equal(existsSync(database), false)
  assert.equal(existsSync(keyFile), true)
  assert.equal(statSync(keyFile).mode & 0o777, 0o600)
  assert.equal(statSync(keyFile).size, 65)
  assert.equal(readFileSync(keyFile, 'utf8').trim(), route.settings.keyHex)
  assert.match(route.settings.keyHex, /^[0-9a-f]{64}$/)

  const ping = await route.call('ping', {})
  assert.deepEqual(ping, { ok: true, value: { pong: true } })
  assert.ok(Number.isInteger(route.pid), 'the first request spawned the sidecar')
  const firstPid = route.pid
  assert.equal(existsSync(database), true)

  const initial = await route.call('state', {})
  assert.equal(initial.ok, true)
  assert.match(initial.value.author_pubkey, /^[0-9a-f]{64}$/)
  assert.deepEqual(initial.value.posts, [])
  assert.deepEqual(initial.value.edges, [])
  assert.deepEqual(initial.value.bursts, [])

  // Use the registered HTTP handler (not just route.call) for the createPost call.
  const createdHttp = await invokeHttp(route.handler, {
    method: 'createPost',
    params: { parent_post_id: null, text: 'Hello from the host port.' },
  })
  assert.equal(createdHttp.status, 200)
  assert.equal(createdHttp.body.ok, true)
  const postId = createdHttp.body.value.post_id
  const txId = createdHttp.body.value.tx_id
  assert.match(postId, /^p_/)
  assert.ok(Number.isInteger(txId))

  let state = (await route.call('state', {})).value
  let post = findPost(state, postId)
  assert.equal(post.parent_post_id, null)
  assert.equal(post.board, 'stet')
  assert.equal(post.visibility, 'canon')
  assert.equal(post.vault_only, false)
  assert.equal(post.author_pubkey, state.author_pubkey)
  assert.equal(post.tx_id, txId)
  assert.equal(post.nodes.length, 1)
  assert.equal(post.nodes[0].text, 'Hello from the host port.')
  assert.equal(post.nodes[0].kind, 'paragraph')
  assert.equal(post.nodes[0].ordinal, 0)
  assert.equal(post.nodes[0].tx_id, txId)
  const nodeId = post.nodes[0].node_id
  assert.match(nodeId, /^n_/)

  const turn = await route.call('cueTurn', { post_id: postId })
  assert.equal(turn.ok, true)
  const childId = turn.value.post_id
  assert.notEqual(childId, postId)
  state = (await route.call('state', {})).value
  const child = findPost(state, childId)
  assert.equal(child.parent_post_id, postId)
  assert.deepEqual(child.nodes, [])
  assert.equal(child.tx_id, turn.value.tx_id)

  const pruned = await route.call('prunePost', { post_id: postId })
  assert.deepEqual(pruned, { ok: true, value: { post_id: postId, visibility: 'pruned' } })
  state = (await route.call('state', {})).value
  post = findPost(state, postId)
  assert.equal(post.visibility, 'pruned')
  assert.equal(post.parent_post_id, null)
  assert.equal(post.nodes.length, 1, 'prune keeps the node projection')
  assert.equal(findPost(state, childId).parent_post_id, postId)

  const first = keydown(1, 1_000_000)
  const second = keyup(2, 1_050_000)
  const third = keydown(3, 10_000_000)
  for (const event of [first, second, third]) {
    event.doc_id = postId
    event.node_id = nodeId
  }
  const batch = {
    schema: 'stet.pulse.batch.v1',
    session_id: 'sidecar-host-session',
    doc_id: postId,
    batch_seq: 1,
    adapter: 'dsh-slot',
    flushed_at_hw_us: 10_100_000,
    close_reason: 'manual',
    events: [first, second, third],
    dropped: [],
  }
  const ingested = await route.call('ingestPulse', { post_id: postId, batch })
  assert.equal(ingested.ok, true)
  assert.equal(ingested.value.accepted, true)
  assert.equal(ingested.value.burst_ids.length, 1)

  state = (await route.call('state', {})).value
  assert.equal(state.bursts.length, 1)
  const burst = state.bursts[0]
  assert.equal(burst.burst_id, ingested.value.burst_ids[0])
  assert.equal(burst.post_id, postId)
  assert.equal(burst.node_id, nodeId)
  assert.equal(burst.tx_first, txId)
  assert.equal(burst.tx_last, txId)
  assert.equal(burst.close_reason, 'pause')
  assert.equal(burst.high_friction, false)
  const snapshot = JSON.parse(burst.snapshot_json)
  assert.equal(snapshot.schema, 'stet.burst.v1')
  assert.equal(snapshot.burst_id, burst.burst_id)
  assert.equal(snapshot.node_id, nodeId)
  assert.equal(snapshot.dwell.n, 1)
  assert.equal(snapshot.dwell.p50_us, 50_000)

  // Concurrent calls share one sidecar; request ids line up with the right answers.
  const parallel = await Promise.all(
    Array.from({ length: 8 }, (_, index) =>
      route.call('createPost', { parent_post_id: null, text: `parallel ${index}` }),
    ),
  )
  assert.ok(parallel.every((result) => result.ok === true))
  assert.equal(new Set(parallel.map((result) => result.value.post_id)).size, 8)
  assert.equal(new Set(parallel.map((result) => result.value.tx_id)).size, 8)
  const stateAfterParallel = (await route.call('state', {})).value
  assert.equal(stateAfterParallel.posts.length, 2 + 8)
  for (const result of parallel) {
    findPost(stateAfterParallel, result.value.post_id)
  }

  // Nothing the browser may read contains the 32-byte vault key.
  assert.equal(JSON.stringify(stateAfterParallel).includes(route.settings.keyHex), false)
  assert.equal(JSON.stringify(ingested).includes(route.settings.keyHex), false)
  assert.equal(route.pid, firstPid)

  await route.dispose()
  assert.equal(webServer.active, null)
  assert.equal(route.pid, null)
  assert.throws(
    () => process.kill(firstPid, 0),
    (error) => error.code === 'ESRCH',
    'dispose kills the sidecar process',
  )
  await route.dispose()
})

test('real sidecar: absent key file is created with 0600 under profile app data and reused', { skip: unavailable }, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-sidecar-keyfile-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const options = {
    webServer: fakeWebServer(),
    config: { sidecarPath: binary },
    env: {},
    profileDir: directory,
    logger: silentLogger(),
  }
  const first = createStetRoute(options)
  const expectedDatabase = join(directory, 'stet', 'vault.db')
  const expectedKeyFile = join(directory, 'stet', 'vault.key')
  assert.equal(first.settings.vaultPath, expectedDatabase)
  assert.equal(first.settings.keyPath, expectedKeyFile)
  assert.equal(existsSync(expectedKeyFile), true)
  assert.equal(statSync(expectedKeyFile).mode & 0o777, 0o600)
  const keyHex = first.settings.keyHex
  assert.equal(readFileSync(expectedKeyFile, 'utf8').trim(), keyHex)
  await first.call('ping', {})
  const created = await first.call('createPost', { parent_post_id: null, text: 'Survives restart.' })
  assert.equal(created.ok, true)
  const author = (await first.call('state', {})).value.author_pubkey
  await first.dispose()

  const second = createStetRoute({ ...options, webServer: fakeWebServer() })
  assert.equal(second.settings.keyHex, keyHex)
  assert.equal(second.settings.vaultPath, expectedDatabase)
  assert.equal(readFileSync(expectedKeyFile, 'utf8').trim(), keyHex)
  const state = await second.call('state', {})
  assert.equal(state.ok, true)
  assert.equal(state.value.author_pubkey, author, 'the stored local author is stable')
  const restored = state.value.posts.find((post) => post.post_id === created.value.post_id)
  assert.ok(restored, 'the post reloads from the encrypted database')
  assert.equal(restored.nodes[0].text, 'Survives restart.')
  assert.equal(statSync(expectedKeyFile).mode & 0o777, 0o600)
  await second.dispose()
})

test('real sidecar: a wrong key produces an ok:false envelope rather than crashing the host', { skip: unavailable }, async (t) => {
  const directory = mkdtempSync(join(tmpdir(), 'stet-sidecar-wrongkey-'))
  const database = join(directory, 'vault.sqlite')
  const keyFile = join(directory, 'vault.key')
  t.after(() => rmSync(directory, { recursive: true, force: true }))

  const first = createStetRoute({
    webServer: fakeWebServer(),
    config: { vaultPath: database, keyPath: keyFile, sidecarPath: binary },
    env: {},
    profileDir: directory,
    logger: silentLogger(),
  })
  assert.equal((await first.call('ping', {})).ok, true)
  assert.equal((await first.call('createPost', { parent_post_id: null, text: 'private' })).ok, true)
  await first.dispose()

  const second = createStetRoute({
    webServer: fakeWebServer(),
    config: { vaultPath: database, vaultKeyHex: '12'.repeat(32), sidecarPath: binary },
    env: {},
    profileDir: directory,
    logger: silentLogger(),
  })
  t.after(() => second.dispose())
  const result = await second.call('ping', {})
  assert.equal(result.ok, false)
  assert.ok(
    result.error.code === 'sidecar_closed' || result.error.code === 'sidecar_spawn_failed',
    `unexpected bad-key error code: ${result.error.code}`,
  )
  assert.match(result.error.message, /wrong vault key|cannot open vault|terminated|exited/i)
  assert.equal(JSON.stringify(result).includes('12'.repeat(32)), false)
  await second.dispose()
})
