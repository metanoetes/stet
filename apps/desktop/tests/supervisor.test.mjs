import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { createConnection, createServer as createNetServer } from 'node:net'
import { Duplex } from 'node:stream'
import { join } from 'node:path'
import test from 'node:test'

import { bundleDesktop } from '../scripts/bundle-desktop.mjs'
import { parseCliArgs } from '../src/cli.mjs'
import {
  canonicalizeJcs,
  GENESIS_CENSUS_PROMPTS,
} from '../src/genesis-census.mjs'
import {
  createDesktopV8Dispatcher,
  DESKTOP_V8_METHODS,
  normalizeCensusState,
  normalizeCredoDiff,
  SESSION_COOKIE_NAME,
} from '../src/local-web-host.mjs'
import { createNativeBridge, sha256Hex } from '../src/native-bridge.mjs'
import {
  bootstrapDesktopVault,
  DesktopSupervisor,
  resolveAppDataDir,
  resolveStetBinary,
} from '../src/supervisor.mjs'

// Keep AF_UNIX socket paths well under macOS 104-byte `sun_path` limit.
function makeShortTempDir(prefix = 'stet-dt-') {
  return mkdtempSync(join('/tmp', prefix))
}

/**
 * Probe whether the current OS environment permits kernel loopback `AF_UNIX` connect() (Seatbelt
 * sandboxes deny `network-outbound` with `EPERM`, whereas normal developer machines/CI allow it).
 */
async function detectKernelSocketConnectAllowed() {
  const probeDir = makeShortTempDir('stet-prb-')
  const sockPath = join(probeDir, 'p.sock')
  try {
    return await new Promise((resolvePromise) => {
      const srv = createNetServer()
      srv.once('error', () => resolvePromise(false))
      srv.listen(sockPath, () => {
        const client = createConnection(sockPath)
        client.once('error', () => {
          srv.close(() => resolvePromise(false))
        })
        client.once('connect', () => {
          client.end()
          srv.close(() => resolvePromise(true))
        })
      })
    })
  } finally {
    rmSync(probeDir, { recursive: true, force: true })
  }
}

/**
 * Build a transport harness that uses real kernel `AF_UNIX` + `127.0.0.1` TCP sockets when the OS
 * permits them, and transparently bridges `Duplex` sockets over real spawned child `stdio` pipes +
 * in-process HTTP request dispatch when running inside a `deny network*` sandbox.
 */
function createTestTransport(useKernelSockets) {
  if (useKernelSockets) {
    return {
      mode: 'kernel',
      supervisorOptions: {},
      fetch: globalThis.fetch,
    }
  }

  let nextVirtualPort = 43100
  const httpHandlersByPort = new Map()
  const daemonProcessesBySocket = new Map()

  function connectVirtualUnixSocket(socketPath) {
    const duplex = new Duplex({
      read() {},
      write(chunk, _enc, cb) {
        const active = daemonProcessesBySocket.get(socketPath)
        if (!active || active.child.exitCode !== null || !active.child.stdin?.writable) {
          cb(Object.assign(new Error('ECONNREFUSED'), { code: 'ECONNREFUSED' }))
          return
        }
        active.child.stdin.write(chunk, cb)
      },
    })

    queueMicrotask(() => {
      const active = daemonProcessesBySocket.get(socketPath)
      if (!active || !active.ready || active.child.exitCode !== null) {
        duplex.emit('error', Object.assign(new Error('ENOENT'), { code: 'ENOENT' }))
        return
      }
      active.clients.add(duplex)
      duplex.on('close', () => active.clients.delete(duplex))
      duplex.emit('connect')
    })

    return duplex
  }

  async function virtualFetch(urlInput, init = {}) {
    const parsed = new URL(String(urlInput))
    const port = Number(parsed.port)
    const handler = httpHandlersByPort.get(port)
    if (!handler) {
      throw Object.assign(new Error(`connect ECONNREFUSED 127.0.0.1:${port}`), {
        code: 'ECONNREFUSED',
      })
    }

    const rawHeaders = Object.create(null)
    rawHeaders.host = parsed.host
    if (init.headers) {
      const entries =
        init.headers instanceof Headers
          ? init.headers.entries()
          : Array.isArray(init.headers)
            ? init.headers
            : Object.entries(init.headers)
      for (const [k, v] of entries) {
        rawHeaders[String(k).toLowerCase()] = String(v)
      }
    }

    const bodyText = init.body !== undefined && init.body !== null ? String(init.body) : ''
    const req = {
      method: init.method || 'GET',
      url: parsed.pathname + parsed.search,
      headers: rawHeaders,
      async *[Symbol.asyncIterator]() {
        if (bodyText.length > 0) yield Buffer.from(bodyText, 'utf8')
      },
    }

    let status = 200
    const resHeaders = new Headers()
    const chunks = []
    let headersSent = false
    const res = {
      get headersSent() {
        return headersSent
      },
      setHeader(k, v) {
        resHeaders.set(k, String(v))
      },
      writeHead(code, hdrs = {}) {
        headersSent = true
        status = code
        for (const [k, v] of Object.entries(hdrs)) {
          resHeaders.set(k, String(v))
        }
      },
      end(payload) {
        headersSent = true
        if (payload !== undefined && payload !== null) {
          chunks.push(Buffer.isBuffer(payload) ? payload : Buffer.from(String(payload), 'utf8'))
        }
      },
    }

    await handler(req, res)
    const fullText = Buffer.concat(chunks).toString('utf8')
    return {
      ok: status >= 200 && status < 300,
      status,
      headers: resHeaders,
      async text() {
        return fullText
      },
      async json() {
        return JSON.parse(fullText)
      },
    }
  }

  return {
    mode: 'stdio-sandbox-bridge',
    fetch: virtualFetch,
    supervisorOptions: {
      connectSocket: connectVirtualUnixSocket,
      daemonStdio: ['pipe', 'pipe', 'pipe'],
      dshStdio: ['pipe', 'pipe', 'pipe'],
      allocatePort: async () => nextVirtualPort++,
      httpListen: async ({ port, handler }) => {
        const assigned = port > 0 ? port : nextVirtualPort++
        httpHandlersByPort.set(assigned, handler)
        return {
          port: assigned,
          async close() {
            httpHandlersByPort.delete(assigned)
          },
        }
      },
      fetchImpl: virtualFetch,
      onDaemonSpawned(child, socketPath) {
        const state = { child, ready: false, clients: new Set() }
        daemonProcessesBySocket.set(socketPath, state)
        child.stdout?.on('data', (chunk) => {
          const text = chunk.toString('utf8')
          for (const line of text.split('\n')) {
            if (!line.trim()) continue
            if (line.trim() === '__READY__') {
              state.ready = true
              continue
            }
            for (const client of state.clients) {
              client.push(`${line}\n`)
            }
          }
        })
        child.on('exit', () => {
          for (const client of state.clients) {
            client.destroy()
          }
          state.clients.clear()
          if (daemonProcessesBySocket.get(socketPath) === state) {
            daemonProcessesBySocket.delete(socketPath)
          }
        })
      },
      onDshSpawned(child, port) {
        let ready = false
        const expectedToken = child.spawnargs ? null : null
        void expectedToken
        child.stdout?.setEncoding('utf8')
        child.stdout?.on('data', (chunk) => {
          for (const line of chunk.split('\n')) {
            if (line.startsWith('__DSH_READY__:')) {
              const token = line.slice('__DSH_READY__:'.length).trim()
              ready = true
              httpHandlersByPort.set(port, async (req, res) => {
                if (req.headers.authorization !== `Bearer ${token}`) {
                  res.writeHead(401, { 'content-type': 'application/json' })
                  res.end(JSON.stringify({ ok: false, error: { code: 'unauthorized', message: '401' } }))
                  return
                }
                res.writeHead(200, { 'content-type': 'application/json' })
                res.end(JSON.stringify({ ok: true, value: { schema_version: 8, runtime: 'mock-dsh' } }))
              })
            }
          }
        })
        child.on('exit', () => {
          if (ready) httpHandlersByPort.delete(port)
        })
      },
    },
  }
}

/**
 * Create an executable mock `stet` / `stet-vaultd` script implementing Stage 1 `stet-vaultd` RPCs
 * over either real `AF_UNIX` `STET_IPC_SOCKET` or stdio newline-JSON (when `useKernelSockets` is false).
 */
function createMockVaultdScript(dir, name = 'stet-vaultd', useKernelSockets = true) {
  const scriptPath = join(dir, name)
  const implPath = join(dir, `${name}.impl.mjs`)
  const auditPath = join(dir, `${name}-audit.json`)
  const implCode = `import { chmodSync, existsSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'

const sock = process.env.STET_IPC_SOCKET
const keyHex = process.env.STET_VAULT_KEY_HEX || ''
const dbPath = process.env.STET_VAULT_DB || ''
const useKernel = ${JSON.stringify(useKernelSockets)}

writeFileSync(${JSON.stringify(auditPath)}, JSON.stringify({
  pid: process.pid,
  argv: process.argv.slice(2),
  hasKeyEnv: /^[0-9a-f]{64}$/.test(keyHex),
  dbPath,
  sock,
}), 'utf8')

if (existsSync(sock)) rmSync(sock, { force: true })

const rootPubkey = 'a'.repeat(64)
const nodes = []
const arrows = []
const liveProjections = new Map()
let seq = 1

function handleRpcLine(line, writeReply) {
  if (!line.trim()) return
  let req
  try { req = JSON.parse(line) } catch { return }
  const id = req.id
  const method = req.method
  const params = req.params || {}

  const replyOk = (value) => writeReply(JSON.stringify({ id, ok: true, value }) + '\\n')
  const replyErr = (code, message) => writeReply(JSON.stringify({ id, ok: false, error: { code, message } }) + '\\n')

  if (method === 'ping') {
    replyOk({ pong: true })
  } else if (method === 'health') {
    replyOk({ schema_version: 8, vec_version: '0.1.6', root_pubkey: rootPubkey })
  } else if (method === 'field_state') {
    replyOk({
      author_pubkey: rootPubkey,
      schema_version: 8,
      nodes,
      arrows,
      live_projections: [...liveProjections.values()],
    })
  } else if (method === 'create_document') {
    const text = String(params.text || '').trim()
    if (!text) { replyErr('invalid_params', 'text required'); return }
    const node = {
      id: 'n_mock_' + (seq++),
      kind: 'block',
      author_pubkey: rootPubkey,
      author_role: 'human',
      parent_id: null,
      span: null,
      content: text,
      visibility: 'staged',
      meta_json: JSON.stringify({ ui_state: 'canon' }),
      created_at: Date.now(),
    }
    nodes.push(node)
    replyOk(node)
  } else if (method === 'upsert_live_projection') {
    const key = params.doc_id + ':' + params.block_id
    const row = {
      doc_id: params.doc_id,
      block_id: params.block_id,
      kind: params.kind || 'paragraph',
      content: String(params.content || ''),
      head_hash: 'b'.repeat(64),
      updated_at: Date.now(),
    }
    liveProjections.set(key, row)
    replyOk(row)
  } else if (method === 'settle_live_projections') {
    const docId = params.doc_id
    const blockIds = Array.isArray(params.block_ids) ? params.block_ids : []
    const settled = []
    for (const [k, row] of [...liveProjections.entries()]) {
      if (row.doc_id === docId && (blockIds.length === 0 || blockIds.includes(row.block_id))) {
        liveProjections.delete(k)
        const nodeId = 'n_settled_' + (seq++)
        const arrowId = 'a_contains_' + (seq++)
        nodes.push({
          id: nodeId,
          kind: 'block',
          author_pubkey: rootPubkey,
          author_role: 'human',
          parent_id: docId,
          span: null,
          content: row.content,
          visibility: 'staged',
          meta_json: JSON.stringify({ ui_state: 'canon' }),
          created_at: Date.now(),
        })
        arrows.push({
          id: arrowId,
          source_id: docId,
          target_id: nodeId,
          role: 'structural',
          type: 'contains',
          author_pubkey: rootPubkey,
          status: 'canon',
          weight: 1,
          created_at: Date.now(),
        })
        settled.push({
          block_id: row.block_id,
          node_id: nodeId,
          arrow_id: arrowId,
          projection_head_hash: row.head_hash,
          head_hash: row.head_hash,
          heads: [row.head_hash],
        })
      }
    }
    replyOk({ doc_id: docId, settled, remaining: 0 })
  } else if (method === 'delete_live_projection') {
    const deleted = liveProjections.delete(params.doc_id + ':' + params.block_id)
    replyOk({ doc_id: params.doc_id, block_id: params.block_id, deleted })
  } else if (method === 'propose_arrow') {
    const arrow = {
      id: 'a_prop_' + (seq++),
      source_id: params.source_id,
      target_id: params.target_id,
      role: params.role,
      type: params.type,
      author_pubkey: 'c'.repeat(64),
      status: 'proposed',
      weight: 0.5,
      meta_json: JSON.stringify({ rationale: params.rationale || '' }),
      created_at: Date.now(),
    }
    arrows.push(arrow)
    replyOk(arrow)
  } else if (method === 'export_recovery_phrase') {
    replyOk({ mnemonic: 'should never be reachable through desktop HTTP allowlist' })
  } else {
    replyErr('unknown_method', 'unknown method ' + method)
  }
}

if (useKernel) {
  const server = createServer((conn) => {
    conn.setEncoding('utf8')
    let buf = ''
    conn.on('data', (chunk) => {
      buf += chunk
      let nl
      while ((nl = buf.indexOf('\\n')) !== -1) {
        const line = buf.slice(0, nl)
        buf = buf.slice(nl + 1)
        handleRpcLine(line, (out) => conn.write(out))
      }
    })
  })
  server.listen(sock, () => {
    try { chmodSync(sock, 0o600) } catch {}
  })
  const cleanExit = () => {
    try { server.close() } catch {}
    try { if (existsSync(sock)) rmSync(sock, { force: true }) } catch {}
    process.exit(0)
  }
  process.on('SIGTERM', cleanExit)
  process.on('SIGINT', cleanExit)
} else {
  writeFileSync(sock, '', { mode: 0o600 })
  process.stdin.setEncoding('utf8')
  let buf = ''
  process.stdin.on('data', (chunk) => {
    buf += chunk
    let nl
    while ((nl = buf.indexOf('\\n')) !== -1) {
      const line = buf.slice(0, nl)
      buf = buf.slice(nl + 1)
      handleRpcLine(line, (out) => process.stdout.write(out))
    }
  })
  process.stdout.write('__READY__\\n')
  const cleanExit = () => {
    try { if (existsSync(sock)) rmSync(sock, { force: true }) } catch {}
    process.exit(0)
  }
  process.on('SIGTERM', cleanExit)
  process.on('SIGINT', cleanExit)
}
`
  writeFileSync(implPath, implCode, { encoding: 'utf8', mode: 0o644 })
  const wrapper = `#!/bin/sh\nexec "${process.execPath}" "${implPath}" "$@"\n`
  writeFileSync(scriptPath, wrapper, { encoding: 'utf8', mode: 0o755 })
  chmodSync(scriptPath, 0o755)
  return { scriptPath, auditPath }
}

test('resolveAppDataDir & bootstrapDesktopVault enforce 0700 vault dir and 0600 32-byte hex key', () => {
  assert.equal(
    resolveAppDataDir({ platform: 'darwin', homeDir: '/Users/alice', env: {} }),
    '/Users/alice/Library/Application Support/Stet',
  )
  assert.equal(
    resolveAppDataDir({ platform: 'win32', homeDir: 'C:/Users/alice', env: { APPDATA: 'C:/Users/alice/AppData/Roaming' } }),
    'C:/Users/alice/AppData/Roaming/Stet',
  )
  assert.equal(
    resolveAppDataDir({ platform: 'linux', homeDir: '/home/alice', env: {} }),
    '/home/alice/.local/share/stet',
  )

  const tempRoot = makeShortTempDir('stet-vlt-')
  try {
    const appDataDir = join(tempRoot, 'app-data')
    const first = bootstrapDesktopVault({ appDataDir })
    assert.match(first.keyHex, /^[0-9a-f]{64}$/)
    assert.equal(existsSync(first.keyPath), true)

    const vaultDirMode = statSync(first.vaultDir).mode & 0o777
    const keyFileMode = statSync(first.keyPath).mode & 0o777
    assert.equal(vaultDirMode, 0o700, 'vault directory must be 0700 owner-only')
    assert.equal(keyFileMode, 0o600, 'vault.key file must be 0600 owner-only')

    // Loosen key permissions and verify re-bootstrap tightens back to 0600 and preserves key
    chmodSync(first.keyPath, 0o644)
    const second = bootstrapDesktopVault({ appDataDir })
    assert.equal(second.keyHex, first.keyHex)
    assert.equal(statSync(second.keyPath).mode & 0o777, 0o600)
  } finally {
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('resolveStetBinary distinguishes unified `stet` (`daemon` subcommand) from `stet-vaultd`', () => {
  const tempRoot = makeShortTempDir('stet-bin-')
  try {
    const resourcesDir = join(tempRoot, 'res')
    mkdirSync(join(resourcesDir, 'bin'), { recursive: true })
    const fakeStet = join(resourcesDir, 'bin', 'stet')
    writeFileSync(fakeStet, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
    chmodSync(fakeStet, 0o755)

    const foundStet = resolveStetBinary({ resourcesDir, env: {} })
    assert.ok(foundStet)
    assert.equal(foundStet.kind, 'stet')
    assert.deepEqual(foundStet.daemonArgs, ['daemon'])

    rmSync(fakeStet)
    const fakeVaultd = join(resourcesDir, 'bin', 'stet-vaultd')
    writeFileSync(fakeVaultd, '#!/bin/sh\nexit 0\n', { mode: 0o755 })
    chmodSync(fakeVaultd, 0o755)

    const foundVaultd = resolveStetBinary({ resourcesDir, env: {} })
    assert.ok(foundVaultd)
    assert.equal(foundVaultd.kind, 'stet-vaultd')
    assert.deepEqual(foundVaultd.daemonArgs, [])
  } finally {
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('DesktopSupervisor boots standalone host, exchanges session cookie, enforces 401/403/allowlist, and shuts down cleanly', async () => {
  const useKernelSockets = await detectKernelSocketConnectAllowed()
  const transport = createTestTransport(useKernelSockets)
  const fetchFn = transport.fetch

  const tempRoot = makeShortTempDir('stet-sup-')
  const appDataDir = join(tempRoot, 'data')
  const workspaceDir = join(tempRoot, 'docs')
  const binDir = join(tempRoot, 'bin')
  mkdirSync(binDir, { recursive: true })

  // Plant a stale dead socket file before startup to verify stale socket cleanup
  mkdirSync(join(appDataDir, 'vault'), { recursive: true, mode: 0o700 })
  writeFileSync(join(appDataDir, 'vault', 'vault.sock'), 'stale')

  const { scriptPath, auditPath } = createMockVaultdScript(binDir, 'stet', useKernelSockets)
  const supervisor = new DesktopSupervisor({
    appDataDir,
    workspaceDir,
    stetBin: scriptPath,
    preferDsh: false,
    trapSignals: false,
    ...transport.supervisorOptions,
  })

  try {
    const status = await supervisor.start()
    assert.equal(status.mode, 'standalone')
    assert.equal(status.host, '127.0.0.1')
    assert.ok(status.port > 0)
    assert.equal(status.health.schema_version, 8)
    assert.equal(status.health.root_pubkey, 'a'.repeat(64))

    // Verify lockfile exists with 0600 permissions and contains NO secrets
    assert.equal(existsSync(status.lockfilePath), true)
    assert.equal(statSync(status.lockfilePath).mode & 0o777, 0o600)
    const lockRaw = readFileSync(status.lockfilePath, 'utf8')
    assert.equal(lockRaw.includes(supervisor.sessionToken), false, 'lockfile must not contain sessionToken')
    const keyHexOnDisk = readFileSync(status.keyPath, 'utf8').trim()
    assert.equal(lockRaw.includes(keyHexOnDisk), false, 'lockfile must not contain vault.key')
    assert.equal(status.launchUrl.includes(keyHexOnDisk), false, 'launchUrl must not contain vault.key')

    // Verify daemon process received `daemon` subcommand and got key ONLY via env, NEVER in argv
    const audit = JSON.parse(readFileSync(auditPath, 'utf8'))
    assert.deepEqual(audit.argv, ['daemon'])
    assert.equal(audit.hasKeyEnv, true)
    assert.equal(audit.argv.join(' ').includes(keyHexOnDisk), false)

    // 1. Unauthenticated requests to `/`, `/api/stet-v8`, `/api/stet-essay` are rejected with 401
    const unauthRoot = await fetchFn(`${status.baseUrl}/`)
    assert.equal(unauthRoot.status, 401)

    const unauthV8 = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ method: 'health', params: {} }),
    })
    assert.equal(unauthV8.status, 401)

    const wrongTokenV8 = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        authorization: `Bearer ${'f'.repeat(64)}`,
      },
      body: JSON.stringify({ method: 'health', params: {} }),
    })
    assert.equal(wrongTokenV8.status, 401)

    // 2. Launch URL (`GET /?token=<ephemeral>`) sets HttpOnly; SameSite=Strict cookie & serves shell
    const launchRes = await fetchFn(status.launchUrl)
    assert.equal(launchRes.status, 200)
    const setCookie = launchRes.headers.get('set-cookie') || ''
    assert.ok(setCookie.includes(`${SESSION_COOKIE_NAME}=`), 'must set session cookie')
    assert.ok(setCookie.includes('HttpOnly'), 'cookie must be HttpOnly')
    assert.ok(setCookie.includes('SameSite=Strict'), 'cookie must be SameSite=Strict')
    const html = await launchRes.text()
    assert.ok(html.includes('history.replaceState'), 'shell must strip ?token= immediately')
    assert.ok(html.includes('Genesis Census v1'), 'shell must include Genesis Census v1 onboarding')

    const cookiePair = setCookie.split(';')[0]

    // 3. Authenticated `/api/stet-v8` via session Cookie succeeds
    const healthRes = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        cookie: cookiePair,
      },
      body: JSON.stringify({ method: 'health', params: {} }),
    })
    assert.equal(healthRes.status, 200)
    const healthJson = await healthRes.json()
    assert.equal(healthJson.ok, true)
    assert.equal(healthJson.value.root_pubkey, 'a'.repeat(64))

    // 4. Cross-origin POST with valid cookie is rejected with 403
    const csrfRes = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        cookie: cookiePair,
        origin: 'https://evil.example',
      },
      body: JSON.stringify({ method: 'health', params: {} }),
    })
    assert.equal(csrfRes.status, 403)

    // 5. Disallowed daemon methods (`export_recovery_phrase`, `shutdown`) are blocked at allowlist
    for (const forbidden of ['export_recovery_phrase', 'shutdown']) {
      const res = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
        method: 'POST',
        headers: {
          'content-type': 'application/json',
          cookie: cookiePair,
        },
        body: JSON.stringify({ method: forbidden, params: {} }),
      })
      assert.equal(res.status, 200)
      const body = await res.json()
      assert.equal(body.ok, false)
      assert.equal(body.error.code, 'unknown_method')
    }

    // 6. First-run Genesis Census v1 -> Vote/State (with `stet.trace.v1`) -> Public Credo export & Peer Diff!
    const callV8 = async (method, params = {}) => {
      const r = await fetchFn(`${status.baseUrl}/api/stet-v8`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', cookie: cookiePair },
        body: JSON.stringify({ method, params }),
      })
      return r.json()
    }

    const initialCensus = await callV8('census_state')
    assert.equal(initialCensus.ok, true)
    assert.equal(initialCensus.value.total_count, 30)
    assert.equal(initialCensus.value.answered_count, 0)

    // Answer a Tier 1 prompt (`public`) with a `stet.trace.v1` commitment
    const t1Prompt = GENESIS_CENSUS_PROMPTS[0]
    const traceCommitment = {
      schema: 'stet.trace.v1',
      edit_span_ms: 42000,
      burst_count: 8,
      revision_count: 3,
      paste_ratio: 0,
      trace_root_hash: 'd'.repeat(64),
    }
    const t1Ans = await callV8('census_respond', {
      slug: t1Prompt.slug,
      prompt_id: t1Prompt.id,
      mode: 'state',
      content: 'Primary reality contact and willingness to surface disconfirming evidence.',
      visibility: 'public',
      trace: traceCommitment,
    })
    assert.equal(t1Ans.ok, true)
    assert.equal(t1Ans.value.census_state.answered_count, 1)

    // Answer a Tier 3 Inner Chamber prompt (defaults to `vault_only` — must NEVER appear in export!)
    const t3Prompt = GENESIS_CENSUS_PROMPTS.find((p) => p.tier === 3)
    const secretVow = 'My strictly private Tier 3 Inner Chamber vow that must never leak.'
    const t3Ans = await callV8('census_respond', {
      slug: t3Prompt.slug,
      prompt_id: t3Prompt.id,
      mode: 'state',
      content: secretVow,
    })
    assert.equal(t3Ans.ok, true)
    assert.equal(t3Ans.value.node.visibility, 'vault_only')

    // Export `.stet.jsonl` + `Credo.md` and verify `vault_only` closure is completely stripped
    const exported = await callV8('export_jsonl')
    assert.equal(exported.ok, true)
    assert.equal(exported.value.public_node_count, 1)
    assert.equal(exported.value.jsonl.includes('Primary reality contact'), true)
    assert.equal(exported.value.jsonl.includes('stet.trace.v1'), true)
    assert.equal(exported.value.jsonl.includes(secretVow), false, 'Tier 3 vault_only content must never cross export')
    assert.equal(exported.value.markdown.includes(secretVow), false)

    // Peer Credo diff under `<slice_context trust="untrusted_peer">`
    const peerRecord = canonicalizeJcs({
      id: 'e'.repeat(64),
      v: 1,
      record: 'node',
      kind: 'block',
      author_pubkey: 'b'.repeat(64),
      author_role: 'human',
      parent_id: null,
      span: null,
      content: 'Pure formal derivation matters more than empirical scars.',
      meta: {
        census_profile: 'census.v1',
        census_prompt_id: t1Prompt.id,
        census_slug: t1Prompt.slug,
        census_mode: 'state',
      },
      created_at: 1766435000000,
    })
    const diffRes = await callV8('credo_diff', { jsonl: `${peerRecord}\n` })
    assert.equal(diffRes.ok, true)
    assert.equal(diffRes.value.trust_boundary, '<slice_context trust="untrusted_peer">')
    assert.equal(diffRes.value.peer_pubkey, 'b'.repeat(64))
    assert.equal(diffRes.value.tensions.length, 1)

    // 7. Clean shutdown kills owned daemon and removes lockfile & socket
    await supervisor.stop()
    assert.equal(supervisor.isRunning, false)
    assert.equal(existsSync(status.lockfilePath), false, 'lockfile must be removed on stop')

    let daemonDead = false
    try {
      process.kill(audit.pid, 0)
    } catch {
      daemonDead = true
    }
    assert.equal(daemonDead, true, 'spawned daemon process must be terminated on supervisor.stop()')
  } finally {
    await supervisor.stop()
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('DesktopSupervisor Mode 1 boots embedded DSH when present and falls back to Mode 2 on DSH failure', async () => {
  const useKernelSockets = await detectKernelSocketConnectAllowed()
  const transport = createTestTransport(useKernelSockets)

  const tempRoot = makeShortTempDir('stet-dsh-')
  const binDir = join(tempRoot, 'bin')
  mkdirSync(binDir, { recursive: true })
  const { scriptPath: vaultdBin } = createMockVaultdScript(binDir, 'stet-vaultd', useKernelSockets)

  // First: mock DSH that serves `/api/stet-v8` health on `DSH_HOST:DSH_PORT` checking `DSH_AUTH_TOKEN`
  const mockDshGoodImpl = join(binDir, 'dsh-good.impl.mjs')
  const mockDshGood = join(binDir, 'dsh-good')
  writeFileSync(
    mockDshGoodImpl,
    `import { createServer } from 'node:http'
const host = process.env.DSH_HOST || '127.0.0.1'
const port = Number(process.env.DSH_PORT || 0)
const token = process.env.DSH_AUTH_TOKEN || ''
const useKernel = ${JSON.stringify(useKernelSockets)}
if (useKernel) {
  const srv = createServer((req, res) => {
    if (req.headers.authorization !== 'Bearer ' + token) {
      res.writeHead(401); res.end(); return
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true, value: { schema_version: 8, runtime: 'mock-dsh' } }))
  })
  srv.listen(port, host)
  process.on('SIGTERM', () => { srv.close(); process.exit(0) })
} else {
  process.stdout.write('__DSH_READY__:' + token + '\\n')
  setInterval(() => {}, 1000)
  process.on('SIGTERM', () => process.exit(0))
}
`,
    { mode: 0o644 },
  )
  writeFileSync(
    mockDshGood,
    `#!/bin/sh\nexec "${process.execPath}" "${mockDshGoodImpl}" "$@"\n`,
    { mode: 0o755 },
  )
  chmodSync(mockDshGood, 0o755)

  const supMode1 = new DesktopSupervisor({
    appDataDir: join(tempRoot, 'appdata-1'),
    workspaceDir: join(tempRoot, 'docs-1'),
    vaultdBin,
    dshBin: mockDshGood,
    preferDsh: true,
    trapSignals: false,
    ...transport.supervisorOptions,
  })

  // Second: broken DSH binary verifying graceful fallback to Mode 2 (`standalone`)
  const mockDshBroken = join(binDir, 'dsh-broken')
  writeFileSync(mockDshBroken, '#!/bin/sh\nexit 2\n', { mode: 0o755 })
  chmodSync(mockDshBroken, 0o755)

  const supFallback = new DesktopSupervisor({
    appDataDir: join(tempRoot, 'appdata-2'),
    workspaceDir: join(tempRoot, 'docs-2'),
    vaultdBin,
    dshBin: mockDshBroken,
    preferDsh: true,
    fallbackToStandalone: true,
    trapSignals: false,
    logger: { warn() {}, error() {} },
    ...transport.supervisorOptions,
  })

  try {
    const s1 = await supMode1.start()
    assert.equal(s1.mode, 'dsh')
    assert.equal(s1.health.runtime, 'mock-dsh')
    await supMode1.stop()

    const s2 = await supFallback.start()
    assert.equal(s2.mode, 'standalone')
    assert.equal(s2.health.schema_version, 8)
    await supFallback.stop()
  } finally {
    await supMode1.stop()
    await supFallback.stop()
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('NativeBridge atomic Essay read/write, CRLF preservation, file_changed conflict protection, and dialog seam', async () => {
  const tempRoot = makeShortTempDir('stet-ess-')
  const appDataDir = join(tempRoot, 'appdata')
  const workspaceDir = join(tempRoot, 'Documents', 'Stet')

  let dialogPickPath = null
  const bridge = createNativeBridge({
    appDataDir,
    workspaceDir,
    dialogAdapter: async ({ action }) => {
      if (!dialogPickPath) return { canceled: true, path: null }
      return { canceled: false, path: dialogPickPath, action }
    },
  })

  try {
    // Default workspace initialized with Welcome.md
    const ws = await bridge.call('list_workspace', {})
    assert.equal(ws.ok, true)
    assert.equal(ws.value.workspaceDir, workspaceDir)
    assert.ok(ws.value.files.some((f) => f.name === 'Welcome.md'))

    // Create a CRLF Markdown file on disk
    const crlfEssayPath = join(workspaceDir, 'CrlfEssay.md')
    const initialCrlf = '# Title\r\n\r\nFirst paragraph.\r\n'
    writeFileSync(crlfEssayPath, initialCrlf, 'utf8')

    // Read returns exact hash and detects CRLF
    const readRes = await bridge.call('read', { path: crlfEssayPath })
    assert.equal(readRes.ok, true)
    assert.equal(readRes.value.eol, 'crlf')
    assert.equal(readRes.value.sha256, sha256Hex(Buffer.from(initialCrlf, 'utf8')))

    // Browser editor submits LF-normalized text; bridge preserves CRLF on disk!
    const browserEditedLf = '# Title\n\nFirst paragraph.\nSecond paragraph.\n'
    const writeRes = await bridge.call('write', {
      path: crlfEssayPath,
      text: browserEditedLf,
      expectedHash: readRes.value.sha256,
    })
    assert.equal(writeRes.ok, true)
    assert.equal(writeRes.value.eol, 'crlf')

    const bytesOnDisk = readFileSync(crlfEssayPath, 'utf8')
    assert.equal(bytesOnDisk, '# Title\r\n\r\nFirst paragraph.\r\nSecond paragraph.\r\n')
    assert.equal(writeRes.value.sha256, sha256Hex(Buffer.from(bytesOnDisk, 'utf8')))

    // Concurrent external modification triggers `file_changed` without clobbering disk!
    const externalEdit = '# Title\r\n\r\nEdited externally in Vim.\r\n'
    writeFileSync(crlfEssayPath, externalEdit, 'utf8')

    const staleWrite = await bridge.call('write', {
      path: crlfEssayPath,
      text: '# Overwrite attempt\n',
      expectedHash: writeRes.value.sha256,
    })
    assert.equal(staleWrite.ok, false)
    assert.equal(staleWrite.error.code, 'file_changed')
    assert.equal(readFileSync(crlfEssayPath, 'utf8'), externalEdit, 'disk content must remain intact')

    // Reject relative or non-Markdown paths
    const badPath = await bridge.call('read', { path: 'relative.md' })
    assert.equal(badPath.ok, false)
    assert.equal(badPath.error.code, 'invalid_params')

    const badExt = await bridge.call('read', { path: join(workspaceDir, 'secret.key') })
    assert.equal(badExt.ok, false)
    assert.equal(badExt.error.code, 'invalid_params')

    // Test native dialog mock seam (`pick_open`) and `write_credo`
    dialogPickPath = crlfEssayPath
    const picked = await bridge.call('pick_open', { kind: 'essay' })
    assert.equal(picked.ok, true)
    assert.equal(picked.value.canceled, false)
    assert.equal(picked.value.path, crlfEssayPath)

    const credoSaved = await bridge.call('write_credo', {
      markdown: '# Living Credo\n',
      jsonl: '{"v":1,"record":"node"}',
    })
    assert.equal(credoSaved.ok, true)
    assert.equal(existsSync(credoSaved.value.markdown.path), true)
    assert.equal(existsSync(credoSaved.value.jsonl.path), true)
  } finally {
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('bundleDesktop stages artifacts, verifies SHA-256 manifest, and enforces DSH license gate', () => {
  const tempRoot = makeShortTempDir('stet-bnd-')
  try {
    const fakeBin = join(tempRoot, 'stet')
    writeFileSync(fakeBin, '#!/bin/sh\necho stet\n', { mode: 0o755 })
    chmodSync(fakeBin, 0o755)

    const outStandalone = join(tempRoot, 'dist-standalone')
    const result = bundleDesktop({
      outDir: outStandalone,
      stetBin: fakeBin,
      platform: 'darwin',
      arch: 'arm64',
    })

    assert.equal(existsSync(result.manifestPath), true)
    assert.equal(result.manifest.schema, 'stet.desktop.bundle.v1')
    assert.equal(result.manifest.identifier, 'us.chiasm.stet')
    assert.equal(result.manifest.targetTriple, 'aarch64-apple-darwin')
    assert.equal(result.manifest.defaultRuntimeMode, 'standalone')
    assert.ok(result.manifest.binary)
    assert.equal(result.manifest.binary.stagedSidecar, 'bin/stet-aarch64-apple-darwin')

    // Verify staged files exist and every manifest SHA-256 matches actual file bytes on disk
    assert.ok(result.manifest.files.some((f) => f.path === 'supervisor/src/supervisor.mjs'))
    assert.ok(result.manifest.files.some((f) => f.path === 'supervisor/src/desktop-shell.html'))
    assert.ok(result.manifest.files.some((f) => f.path === 'plugin/client.js'))
    for (const entry of result.manifest.files) {
      const actualHash = createHash('sha256')
        .update(readFileSync(join(outStandalone, entry.path)))
        .digest('hex')
      assert.equal(actualHash, entry.sha256, `SHA-256 mismatch for ${entry.path}`)
    }

    // DSH redistribution license gate: must fail closed when unconfirmed or unpinned
    const fakeDshDir = join(tempRoot, 'fake-dsh')
    mkdirSync(join(fakeDshDir, 'bin'), { recursive: true })
    writeFileSync(join(fakeDshDir, 'bin', 'dsh'), '#!/bin/sh\n', { mode: 0o755 })
    writeFileSync(join(fakeDshDir, 'LICENSE'), 'Verified Redistribution License\n')
    writeFileSync(join(fakeDshDir, 'package.json'), JSON.stringify({ name: 'dsh-bundle', version: '^0.3.0-rc.4' }))

    assert.throws(
      () =>
        bundleDesktop({
          outDir: join(tempRoot, 'dist-dsh-blocked'),
          stetBin: fakeBin,
          withDsh: true,
          dshDir: fakeDshDir,
          confirmDshLicense: false,
          env: {},
        }),
      (err) => err.code === 'dsh_license_unconfirmed',
    )

    assert.throws(
      () =>
        bundleDesktop({
          outDir: join(tempRoot, 'dist-dsh-unpinned'),
          stetBin: fakeBin,
          withDsh: true,
          dshDir: fakeDshDir,
          confirmDshLicense: true,
          env: {},
        }),
      (err) => err.code === 'dsh_version_unpinned',
    )

    // Succeeds when license confirmed AND exact DSH version pinned
    const dshBundled = bundleDesktop({
      outDir: join(tempRoot, 'dist-dsh-ok'),
      stetBin: fakeBin,
      withDsh: true,
      dshDir: fakeDshDir,
      dshVersion: '0.3.0-rc.4',
      confirmDshLicense: true,
      env: {},
    })
    assert.equal(dshBundled.manifest.defaultRuntimeMode, 'dsh')
    assert.equal(dshBundled.manifest.dsh.bundled, true)
    assert.equal(dshBundled.manifest.dsh.version, '0.3.0-rc.4')
    assert.equal(dshBundled.manifest.dsh.licenseConfirmed, true)

    // CLI arg parser sanity check
    const cliOpts = parseCliArgs(['--port', '4123', '--open', '--standalone', '--json'])
    assert.equal(cliOpts.port, 4123)
    assert.equal(cliOpts.open, true)
    assert.equal(cliOpts.preferDsh, false)
    assert.equal(cliOpts.json, true)
  } finally {
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('createDesktopV8Dispatcher supports Track B canonical /api/stet-v8 methods via direct daemon forwarding and Stage 1 fallback', async () => {
  const canonicalMethods = [
    'set_node_visibility',
    'attest_standing',
    'seed_census',
    'answer_census',
    'import_peer_jsonl',
    'render_credo',
    'diff_census',
  ]
  for (const method of canonicalMethods) {
    assert.equal(DESKTOP_V8_METHODS.includes(method), true, `${method} must be in DESKTOP_V8_METHODS`)
  }

  // 1. Direct pass-through when daemon natively implements Track B canonical methods
  const seenDaemonCalls = []
  const directDispatcher = createDesktopV8Dispatcher({
    daemonRequest: async (method, params) => {
      seenDaemonCalls.push({ method, params })
      return { handledByDaemon: true, method, params }
    },
  })

  for (const method of canonicalMethods) {
    const res = await directDispatcher(method, { probe: method })
    assert.equal(res.ok, true)
    assert.equal(res.value.handledByDaemon, true)
    assert.equal(res.value.method, method)
  }
  assert.deepEqual(
    seenDaemonCalls.map((c) => c.method),
    canonicalMethods,
  )

  // 2. Clean fallback synthesis when connected to a Stage 1 `stet-vaultd` returning `unknown_method`
  const tempRoot = makeShortTempDir('stet-trkb-')
  try {
    const nodes = []
    const arrows = []
    let seq = 1
    const fallbackDispatcher = createDesktopV8Dispatcher({
      appDataDir: tempRoot,
      daemonRequest: async (method, params) => {
        if (method === 'field_state') {
          return { author_pubkey: 'a'.repeat(64), schema_version: 8, nodes, arrows, live_projections: [] }
        }
        if (method === 'create_document') {
          const node = {
            id: `n_fb_${seq++}`,
            kind: 'block',
            author_pubkey: 'a'.repeat(64),
            author_role: 'human',
            parent_id: null,
            span: null,
            content: params.text,
            visibility: 'staged',
            meta_json: JSON.stringify({ ui_state: 'canon' }),
            created_at: Date.now(),
          }
          nodes.push(node)
          return node
        }
        throw Object.assign(new Error(`unknown method ${method}`), { code: 'unknown_method' })
      },
    })

    const seeded = await fallbackDispatcher('seed_census', {})
    assert.equal(seeded.ok, true)
    assert.equal(seeded.value.seeded, true)
    assert.equal(seeded.value.total_count, 30)

    const p1 = GENESIS_CENSUS_PROMPTS[0]
    const voted = await fallbackDispatcher('answer_census', {
      prompt_id: p1.id,
      mode: 'vote',
      target_option_id: p1.options[0].id,
      preference: 'prefers',
    })
    assert.equal(voted.ok, true)
    const createdNodeId = voted.value.node.id

    const visFlip = await fallbackDispatcher('set_node_visibility', {
      node_id: createdNodeId,
      visibility: 'public',
    })
    assert.equal(visFlip.ok, true)
    assert.equal(visFlip.value.visibility, 'public')

    const rendered = await fallbackDispatcher('render_credo', { format: 'markdown' })
    assert.equal(rendered.ok, true)
    assert.ok(rendered.value.content.includes('# Living Credo'))

    const attested = await fallbackDispatcher('attest_standing', {
      target_id: createdNodeId,
      standing: 'pruned',
    })
    assert.equal(attested.ok, true)
    assert.equal(attested.value.standing, 'pruned')

    const peerLine = canonicalizeJcs({
      id: 'f'.repeat(64),
      v: 1,
      record: 'node',
      kind: 'block',
      author_pubkey: 'b'.repeat(64),
      author_role: 'human',
      parent_id: null,
      span: null,
      content: 'Alternative epistemic view.',
      meta: {
        census_profile: 'census.v1',
        census_prompt_id: p1.id,
        census_slug: p1.slug,
        census_mode: 'state',
      },
      created_at: 1766435000000,
    })

    const imported = await fallbackDispatcher('import_peer_jsonl', { peer_jsonl: `${peerLine}\n` })
    assert.equal(imported.ok, true)
    assert.equal(imported.value.imported, true)

    const diffed = await fallbackDispatcher('diff_census', { peer_jsonl: `${peerLine}\n` })
    assert.equal(diffed.ok, true)
    assert.equal(diffed.value.peer_pubkey, 'b'.repeat(64))
  } finally {
    rmSync(tempRoot, { recursive: true, force: true })
  }
})

test('Unified Rust stet daemon DTO normalization (CensusState, CensusDiffReport, create_node reply, create_arrow)', async () => {
  const rustCensus = {
    seeded: false,
    census_id: 'genesis-census-v1',
    manifest_id: '0'.repeat(64),
    title: 'Genesis Census v1',
    total_prompts: 2,
    total_count: 2,
    answered_count: 1,
    prompts: [
      {
        index: 1,
        tier: 1,
        code: 'T1.01',
        topic: 'Epistemic Trust',
        prompt_id: 'a'.repeat(64),
        default_visibility: 'staged',
        question: 'What earns your intellectual trust fastest?',
        options: [
          { option_id: '1'.repeat(64), key: 'a', label: 'A', text: 'Concrete skin-in-the-game' },
          { option_id: '2'.repeat(64), key: 'b', label: 'B', text: 'Steelmanning rivals' },
        ],
        user_votes: [
          {
            option_key: 'a',
            target_node_id: '3'.repeat(64),
            preference: 'prefers',
            arrow_id: '4'.repeat(64),
          },
        ],
        user_statements: [],
        user_forks: [],
      },
      {
        index: 2,
        tier: 3,
        code: 'T3.01',
        topic: 'Shadow Pattern',
        prompt_id: 'b'.repeat(64),
        default_visibility: 'vault_only',
        question: 'Under acute pressure, what defensive habit emerges?',
        options: [
          { option_id: '5'.repeat(64), key: 'a', label: 'A', text: 'Over-controlling' },
          { option_id: '6'.repeat(64), key: 'b', label: 'B', text: 'Withdrawing' },
        ],
        user_votes: [],
        user_statements: [],
        user_forks: [],
      },
    ],
  }

  const normalized = normalizeCensusState(rustCensus)
  assert.equal(Array.isArray(normalized.tiers), true)
  assert.equal(normalized.tiers.length, 3)
  assert.equal(normalized.tiers[0].answered, 1)
  assert.equal(normalized.tiers[0].total, 1)
  assert.equal(normalized.tiers[2].default_visibility, 'vault_only')
  assert.equal(normalized.prompts[0].slug, 't1.01')
  assert.equal(normalized.prompts[0].id, 'a'.repeat(64))
  assert.equal(normalized.prompts[0].prompt, 'What earns your intellectual trust fastest?')
  assert.equal(normalized.prompts[0].options[0].id, '1'.repeat(64))
  assert.equal(normalized.prompts[0].options[0].content, 'Concrete skin-in-the-game')
  assert.equal(normalized.prompts[0].answered, true)
  assert.equal(normalized.prompts[0].response.mode, 'vote')
  assert.match(normalized.prompts[0].response.content, /\[PREFERS\] Concrete skin-in-the-game/)

  const rustDiff = {
    census_id: 'genesis-census-v1',
    trust_boundary: 'untrusted_peer',
    peer_pubkey: 'c'.repeat(64),
    shared_answered_prompts: 1,
    agreements: [],
    divergences: [
      {
        code: 'T1.01',
        topic: 'Epistemic Trust',
        prompt_id: 'a'.repeat(64),
        summary: 'Divergent vote on T1.01',
        local_value: 'prefers:A',
        peer_value: 'prefers:B',
      },
    ],
    tensions: [],
    forks: [],
    synthesis_opportunities: [],
  }
  const normalizedDiff = normalizeCredoDiff(
    rustDiff,
    '{"record":"node","id":"x"}\n{"record":"arrow","id":"y"}\n',
  )
  assert.equal(normalizedDiff.peer_node_count, 1)
  assert.equal(normalizedDiff.shared_prompt_count, 1)
  assert.equal(normalizedDiff.tensions.length, 1)
  assert.equal(normalizedDiff.tensions[0].prompt, 'T1.01 · Epistemic Trust')
  assert.equal(normalizedDiff.tensions[0].local.content, 'prefers:A')
  assert.equal(normalizedDiff.tensions[0].peer.content, 'prefers:B')

  const calls = []
  const dispatcher = createDesktopV8Dispatcher({
    daemonRequest: async (method, params) => {
      calls.push({ method, params })
      if (method === 'create_node') return { id: 'node_child_1', content: params.content }
      if (method === 'create_arrow') return { id: 'arrow_1', status: 'canon', ...params }
      if (method === 'census_state') return rustCensus
      return {}
    },
  })

  const cs = await dispatcher('census_state', {})
  assert.equal(cs.ok, true)
  assert.equal(cs.value.tiers.length, 3)

  const replyRes = await dispatcher('create_node', {
    content: 'Child reply',
    visibility: 'staged',
    parent_id: 'node_parent_0',
    relation_type: 'replies_to',
  })
  assert.equal(replyRes.ok, true)
  assert.deepEqual(calls[1], {
    method: 'create_node',
    params: { content: 'Child reply', visibility: 'staged' },
  })
  assert.equal(calls[2].method, 'create_arrow')
  assert.equal(calls[2].params.source_id, 'node_child_1')
  assert.equal(calls[2].params.target_id, 'node_parent_0')
  assert.equal(calls[2].params.type, 'replies_to')

  const arrowRes = await dispatcher('create_arrow', {
    source_id: 'node_child_1',
    target_id: 'node_parent_0',
    role: 'semantic',
    type: 'supports',
    rationale: '',
    status: 'canon',
  })
  assert.equal(arrowRes.ok, true)
  assert.equal('status' in calls[3].params, false)
})
