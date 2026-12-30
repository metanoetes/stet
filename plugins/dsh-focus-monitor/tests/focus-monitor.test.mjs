import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync, statSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import vm from 'node:vm'

import {
  AttentionDedupGate,
  normalizeAttentionText,
  planMemomeFlags,
  resolveAttentionSurface,
  resolveCrawlerRouting,
  scoreReadingBandOverlap,
} from '../core.js'
import {
  FocusFlagQueue,
  apply as applyHost,
  callStetDaemon,
  createFocusMonitorService,
} from '../host.js'

const clientSource = readFileSync(new URL('../client.js', import.meta.url), 'utf8')

function loadClientModule() {
  let loaded = null
  const ReactStub = {
    createElement: (type, props, ...children) => ({ type, props, children }),
    useState: (init) => [typeof init === 'function' ? init() : init, () => {}],
    useRef: (init) => ({ current: init }),
    useEffect: () => {},
    useCallback: (fn) => fn,
  }
  const sandbox = {
    window: {
      __ModuleLoader__: {
        load(mod) { loaded = mod },
      },
      localStorage: {
        _m: new Map(),
        getItem(k) { return this._m.has(k) ? this._m.get(k) : null },
        setItem(k, v) { this._m.set(k, String(v)) },
      },
    },
    globalThis: {},
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    Date,
    Math,
    Map,
    Set,
    Array,
    Object,
    String,
    Number,
    Boolean,
    JSON,
  }
  vm.runInNewContext(clientSource, sandbox, { filename: 'client.js' })
  assert.ok(loaded && loaded.id === '@stet/dsh-focus-monitor')
  const plugin = loaded.factory((name) => {
    if (name === 'react') return ReactStub
    throw new Error(`Unexpected client import: ${name}`)
  })
  return plugin
}

function makeMockEl(tag, attrs = {}, textContent = '', rect = null) {
  const el = {
    nodeType: 1,
    tagName: tag.toUpperCase(),
    attributes: new Map(Object.entries(attrs)),
    parentElement: null,
    children: [],
    textContent,
    _rect: rect,
    closest(selector) {
      let cur = this
      while (cur) {
        for (const raw of selector.split(',').map((s) => s.trim())) {
          const m = raw.match(/^\[([^=\]]+)(?:="([^"]*)")?\]$/)
          if (m) {
            const [, attr, expected] = m
            if (cur.attributes.has(attr) && (expected === undefined || cur.attributes.get(attr) === expected)) {
              return cur
            }
          } else if (cur.tagName.toLowerCase() === raw.toLowerCase()) {
            return cur
          }
        }
        cur = cur.parentElement
      }
      return null
    },
    contains(other) {
      let cur = other
      while (cur) {
        if (cur === this) return true
        cur = cur.parentElement
      }
      return false
    },
    getBoundingClientRect() {
      return this._rect || { top: 0, bottom: 0, left: 0, right: 0 }
    },
    querySelector(sel) {
      return this.querySelectorAll(sel)[0] || null
    },
    querySelectorAll(sel) {
      const out = []
      const parts = sel.split(',').map((s) => s.trim())
      const matchesOne = (node, expr) => {
        const tokens = expr.split(/\s+/).filter(Boolean)
        const leaf = tokens[tokens.length - 1]
        const leafMatch = (n, tok) => {
          const m = tok.match(/^\[([^=\]]+)(?:="([^"]*)")?\]$/)
          if (m) return n.attributes.has(m[1]) && (m[2] === undefined || n.attributes.get(m[1]) === m[2])
          return n.tagName.toLowerCase() === tok.toLowerCase()
        }
        if (!leafMatch(node, leaf)) return false
        if (tokens.length === 1) return true
        return Boolean(node.parentElement && node.parentElement.closest(tokens[0]))
      }
      const walk = (node) => {
        for (const ch of node.children) {
          if (parts.some((expr) => matchesOne(ch, expr))) out.push(ch)
          walk(ch)
        }
      }
      walk(this)
      return out
    },
    append(child) {
      child.parentElement = this
      this.children.push(child)
      return child
    },
  }
  return el
}

test('core: normalizeAttentionText cleans zero-width chars and truncates cleanly', () => {
  const cleaned = normalizeAttentionText('  epigenetic\u200B   memome\n\tflags  for crawlers  ')
  assert.equal(cleaned, 'epigenetic memome flags for crawlers')
  const truncated = normalizeAttentionText('alpha beta gamma delta epsilon', 18)
  assert.equal(truncated, 'alpha beta gamma')
})

test('core: scoreReadingBandOverlap favors centered reading band and hovered blocks', () => {
  const vp = { top: 0, bottom: 1000 }
  const centered = scoreReadingBandOverlap({ top: 300, bottom: 480 }, vp)
  const edgePeeking = scoreReadingBandOverlap({ top: 920, bottom: 1100 }, vp)
  const offscreen = scoreReadingBandOverlap({ top: 1050, bottom: 1200 }, vp)
  const hoveredCentered = scoreReadingBandOverlap({ top: 300, bottom: 480 }, vp, { hovered: true })
  assert.equal(offscreen, 0)
  assert.ok(centered > edgePeeking)
  assert.ok(hoveredCentered > centered)
})

test('core: resolveCrawlerRouting and planMemomeFlags route highlight vs dwell accurately', () => {
  const hlRoute = resolveCrawlerRouting({ surface: 'reader', trigger: 'highlight' })
  assert.deepEqual(hlRoute.species, ['chiasma', 'logician', 'wen'])
  assert.equal(hlRoute.baseStrength, 2.5)

  const shortDwell = resolveCrawlerRouting({ surface: 'reader', trigger: 'dwell', dwellMs: 3500 })
  assert.deepEqual(shortDwell.species, ['chiasma', 'archaeologist', 'wen'])

  const deepDwell = resolveCrawlerRouting({ surface: 'reader', trigger: 'dwell', dwellMs: 9000 })
  assert.deepEqual(deepDwell.species, ['chiasma', 'archaeologist', 'logician', 'wen'])

  const planned = planMemomeFlags({
    host: 'dsh',
    surface: 'reader',
    trigger: 'highlight',
    text: 'epigenetic memome flags modulate crawler binding affinity',
    hits: [
      {
        score: 0.85,
        node: { id: 'meme-1', kind: 'meme', content: 'epigenetic memome', meta_json: '{"meme_slug":"epigenetic-memome"}' },
      },
      {
        score: 0.91,
        node: { id: 'block-ignored', kind: 'block', content: 'not a meme' },
      },
      {
        score: 0.12,
        node: { id: 'meme-low', kind: 'meme', content: 'below threshold' },
      },
    ],
  })

  assert.equal(planned.matchedMemes.length, 1)
  assert.equal(planned.matchedMemes[0].label, 'epigenetic-memome')
  assert.equal(planned.flagRequests.length, 3)
  for (const req of planned.flagRequests) {
    assert.equal(req.target_id, 'meme-1')
    assert.equal(req.polarity, 'promote')
    assert.equal(req.source, 'system')
    assert.ok(req.strength > 0 && req.strength < 5.0)
    assert.match(req.reason, /^focus:dsh:reader:highlight/)
  }
})

test('core: resolveAttentionSurface enforces intent beats stale caret focus and idle gates', () => {
  assert.equal(resolveAttentionSurface({
    visible: true,
    windowFocused: true,
    now: 50_000,
    lastActivityAt: 49_000,
    lastIntentSurface: 'reader',
    lastIntentAt: 49_000,
    focusedSurface: 'prompter',
  }), 'reader')

  assert.equal(resolveAttentionSurface({
    visible: true,
    windowFocused: true,
    now: 90_000,
    lastActivityAt: 49_000,
    lastIntentSurface: 'reader',
    lastIntentAt: 49_000,
    focusedSurface: 'prompter',
  }), 'idle')

  assert.equal(resolveAttentionSurface({
    visible: false,
    windowFocused: true,
    now: 50_000,
    lastActivityAt: 49_500,
    lastIntentSurface: 'prompter',
    lastIntentAt: 49_500,
    focusedSurface: 'prompter',
  }), 'idle')
})

test('core: AttentionDedupGate enforces min length, rate limit, and dedup window', () => {
  const gate = new AttentionDedupGate({
    highlightWindowMs: 10_000,
    minGapHighlightMs: 500,
  })
  assert.equal(gate.shouldAllow({ surface: 'reader', trigger: 'highlight', text: 'short', now: 1_000 }).reason, 'too_short')

  const first = gate.shouldAllow({ surface: 'reader', trigger: 'highlight', text: 'highlighted passage about memome', now: 1_000 })
  assert.equal(first.allow, true)
  gate.record(first.fingerprint, 1_000)

  assert.equal(
    gate.shouldAllow({ surface: 'reader', trigger: 'highlight', text: 'different passage very fast', now: 1_200 }).reason,
    'rate_limited',
  )
  assert.equal(
    gate.shouldAllow({ surface: 'reader', trigger: 'highlight', text: 'highlighted passage about memome', now: 5_000 }).reason,
    'duplicate',
  )
  assert.equal(
    gate.shouldAllow({ surface: 'reader', trigger: 'highlight', text: 'highlighted passage about memome', now: 12_000 }).allow,
    true,
  )
})

test('host: queues flags cleanly when set_memome_flag is unavailable and auto-drains once enabled', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-focus-test-'))
  const queuePath = join(dir, 'focus_flags_queue.jsonl')
  let enableFlagRpc = false
  const appliedFlags = []
  let clock = 100_000

  const service = createFocusMonitorService({
    socketPath: '/tmp/unused.sock',
    queuePath,
    now: () => clock,
    rpcCall: async (method, params) => {
      if (method === 'health') return { schema_version: 8 }
      if (method === 'search_field') {
        return {
          items: [
            { score: 0.88, node: { id: 'meme-a', kind: 'meme', content: 'chromatin flagging', meta_json: '{"meme_slug":"chromatin-flagging"}' } },
          ],
        }
      }
      if (method === 'set_memome_flag') {
        if (!enableFlagRpc) {
          const err = new Error('unknown method: set_memome_flag')
          err.code = 'unknown_method'
          throw err
        }
        appliedFlags.push(params)
        return { ok: true }
      }
      throw new Error(`unexpected method ${method}`)
    },
  })

  try {
    const res1 = await service.handleAttention({
      surface: 'reader',
      trigger: 'highlight',
      text: 'Chromatin flagging opens memome regions for synthesis crawlers',
    })
    assert.equal(res1.appliedCount, 0)
    assert.equal(res1.queuedCount, 3)
    assert.equal(res1.flagRpcSupported, false)
    assert.equal(res1.queueDepth, 3)
    assert.equal(statSync(queuePath).mode & 0o777, 0o600)

    // Enable set_memome_flag on daemon and flush
    enableFlagRpc = true
    clock += 5_000
    const drained = await service.drainQueue()
    assert.equal(drained.drained, 3)
    assert.equal(drained.remaining, 0)
    assert.equal(appliedFlags.length, 3)
    assert.deepEqual(appliedFlags.map((f) => f.species).sort(), ['chiasma', 'logician', 'wen'])

    // Subsequent highlight flags live immediately
    clock += 5_000
    const res2 = await service.handleAttention({
      surface: 'prompter',
      trigger: 'highlight',
      text: 'Drafting a fresh thesis about dialectical synthesis',
    })
    assert.equal(res2.appliedCount, 3)
    assert.equal(res2.queuedCount, 0)
    assert.equal(res2.flagRpcSupported, true)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('host: callStetDaemon communicates over a real Unix domain socket', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-focus-sock-'))
  const sockPath = join(dir, 'vault.sock')
  const server = createServer((conn) => {
    let buf = ''
    conn.setEncoding('utf8')
    conn.on('data', (chunk) => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl === -1) return
      const req = JSON.parse(buf.slice(0, nl))
      conn.write(`${JSON.stringify({ id: req.id, ok: true, value: { echoed: req.method, params: req.params } })}\n`)
    })
  })
  await new Promise((resolve) => server.listen(sockPath, resolve))
  try {
    const value = await callStetDaemon(sockPath, 'health', { ping: true }, { timeoutMs: 3_000 })
    assert.deepEqual(value, { echoed: 'health', params: { ping: true } })
  } finally {
    await new Promise((resolve) => server.close(resolve))
    rmSync(dir, { recursive: true, force: true })
  }
})

test('host: webServer route enforces owner-only access and handles status/attention', async () => {
  let registered = null
  const mockCtx = {
    get(name) {
      if (name === 'webServer') {
        return {
          register(spec) {
            registered = spec
            return () => {}
          },
        }
      }
      return undefined
    },
    effect(fn) { fn() },
  }
  applyHost(mockCtx, { socketPath: '/tmp/nonexistent-stet-focus-test.sock' })
  assert.ok(registered && registered.path === '/api/focus-monitor' && registered.auth === 'required')

  const callRoute = async (method, bodyObj, principalKind) => {
    const headers = {}
    let statusCode = 200
    let bodyOut = ''
    const req = {
      method,
      async *[Symbol.asyncIterator]() {
        if (bodyObj !== undefined) yield Buffer.from(JSON.stringify(bodyObj))
      },
    }
    const res = {
      set statusCode(code) { statusCode = code },
      get statusCode() { return statusCode },
      setHeader(k, v) { headers[k.toLowerCase()] = v },
      end(buf) { bodyOut = Buffer.from(buf).toString('utf8') },
    }
    await registered.handler(req, res, { principal: { kind: principalKind } })
    return { statusCode, json: JSON.parse(bodyOut) }
  }

  const denied = await callRoute('GET', undefined, 'guest')
  assert.equal(denied.statusCode, 403)
  assert.equal(denied.json.error.code, 'forbidden')

  const status = await callRoute('GET', undefined, 'owner')
  assert.equal(status.statusCode, 200)
  assert.equal(status.json.ok, true)
  assert.equal(status.json.value.vaultReachable, false)
})

test('client: classifies DSH surfaces, detects reader highlights, and selects best reading-band block', () => {
  const plugin = loadClientModule()
  const { classifyElementSurface, readActiveSelection, pickBestReaderBlock } = plugin.__test

  const root = makeMockEl('div', { 'data-sidebar-collapsed': 'true' })
  const seat = root.append(makeMockEl('div', { 'data-composer-seat': '' }))
  const prompterBar = seat.append(makeMockEl('div', { 'data-slot': 'conversation.composer.bar' }))
  const prompterInput = prompterBar.append(makeMockEl('div', { 'data-composer-input': '' }))
  const wbHost = seat.append(makeMockEl('div', { 'data-stet-workbench-host': '' }))
  const cmLine = wbHost.append(makeMockEl('div', { class: 'cm-line' }))

  const scroller = root.append(makeMockEl('div', { 'data-conversation-scroll': '' }, '', { top: 0, bottom: 900 }))
  const flow = scroller.append(makeMockEl('div', { 'data-chat-flow': '' }))
  const turn1 = flow.append(makeMockEl('div', { 'data-chat-turn': '1' }))
  const pTop = turn1.append(makeMockEl('p', {}, 'Top edge paragraph barely peeking into view', { top: -80, bottom: 40 }))
  const pMid = turn1.append(makeMockEl('p', {}, 'Main centered paragraph about epigenetic memome synthesis crawlers', { top: 280, bottom: 440 }))
  const hud = root.append(makeMockEl('div', { 'data-dsh-focus-monitor-hud': 'true' }))
  const hudBtn = hud.append(makeMockEl('button'))
  const sidebar = root.append(makeMockEl('div', { 'data-slot': 'sidebar' }))
  const sidebarBtn = sidebar.append(makeMockEl('button'))
  const menuPopup = root.append(makeMockEl('div', { 'data-menu-popup': '' }))
  const menuItem = menuPopup.append(makeMockEl('div', { role: 'menuitem' }))
  const paletteMoreMenu = wbHost.append(makeMockEl('div', { 'data-stet-palette-more-menu': '', role: 'menu' }))
  const paletteMoreItem = paletteMoreMenu.append(makeMockEl('button'))

  assert.equal(classifyElementSurface(prompterInput), 'prompter')
  assert.equal(classifyElementSurface(cmLine), 'composer')
  assert.equal(classifyElementSurface(pMid), 'reader')
  assert.equal(classifyElementSurface(sidebarBtn), 'menu')
  assert.equal(classifyElementSurface(menuItem), 'menu')
  assert.equal(classifyElementSurface(paletteMoreItem), 'menu')
  assert.equal(classifyElementSurface(hudBtn), null)

  // Highlight inside reader text node
  const textNode = { nodeType: 3, parentElement: pMid }
  const selResult = readActiveSelection({
    getSelection: () => ({
      isCollapsed: false,
      anchorNode: textNode,
      focusNode: textNode,
      toString: () => 'epigenetic memome synthesis crawlers',
    }),
  })
  assert.equal(selResult?.surface, 'reader')
  assert.equal(selResult?.text, 'epigenetic memome synthesis crawlers')

  // Collapsed or HUD selections ignored
  assert.equal(readActiveSelection({
    getSelection: () => ({ isCollapsed: true, anchorNode: textNode, toString: () => 'long text ignored' }),
  }), null)
  assert.equal(readActiveSelection({
    getSelection: () => ({ isCollapsed: false, anchorNode: hudBtn, toString: () => 'HUD button label long text' }),
  }), null)

  // Reading band picks pMid over pTop
  const best = pickBestReaderBlock(root, null)
  assert.ok(best)
  assert.equal(best.element, pMid)

  // Queue class dedup sanity check
  const dir = mkdtempSync(join(tmpdir(), 'dsh-q-unit-'))
  try {
    const q = new FocusFlagQueue(join(dir, 'q.jsonl'))
    q.enqueue([{ target_id: 'm1', species: 'chiasma', polarity: 'promote', strength: 1.5, ttl_ms: 60_000, source: 'system' }], { now: 1000 })
    q.enqueue([{ target_id: 'm1', species: 'chiasma', polarity: 'promote', strength: 2.5, ttl_ms: 60_000, source: 'system' }], { now: 2000 })
    const rows = q.readAll(3000)
    assert.equal(rows.length, 1)
    assert.equal(rows[0].request.strength, 2.5)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('core, host & client: renaming threads or editing rename inputs never triggers memome flagging', async () => {
  // 1. Core routing ignores thread/rename completely
  assert.equal(resolveCrawlerRouting({ surface: 'thread', trigger: 'rename' }), null)
  const planned = planMemomeFlags({
    host: 'dsh',
    surface: 'thread',
    trigger: 'rename',
    text: 'Epigenetic Memome Architecture',
    hits: [{ score: 0.95, node: { id: 'm1', kind: 'meme', content: 'memome' } }],
  })
  assert.equal(planned.matchedMemes.length, 0)
  assert.equal(planned.flagRequests.length, 0)

  // 2. Host service skips rename/thread attention payloads without calling search_field or set_memome_flag
  const calls = []
  const service = createFocusMonitorService({
    socketPath: '/tmp/unused.sock',
    rpcCall: async (method, params) => {
      calls.push({ method, params })
      return {}
    },
  })
  const skipped = await service.handleAttention({
    host: 'dsh',
    surface: 'thread',
    trigger: 'rename',
    text: 'Renamed conversation about epigenetic memome flags',
  })
  assert.equal(skipped.skipped, 'unsupported_surface_or_trigger')
  assert.equal(skipped.appliedCount, 0)
  assert.equal(calls.length, 0)

  // 3. applyHost does NOT listen to session/event for session/title renames and rejects action: 'rename'
  const listeners = []
  let registered = null
  applyHost({
    get(name) {
      if (name === 'webServer') {
        return {
          register(spec) {
            registered = spec
            return () => {}
          },
        }
      }
      return undefined
    },
    on(eventName, fn) {
      listeners.push({ eventName, fn })
      return () => {}
    },
    effect(fn) { fn() },
  }, { socketPath: '/tmp/nonexistent-stet-rename-test.sock' })
  assert.equal(listeners.length, 0)
  assert.ok(registered)

  let statusCode = 200
  let bodyOut = ''
  await registered.handler(
    {
      method: 'POST',
      async *[Symbol.asyncIterator]() {
        yield Buffer.from(JSON.stringify({ action: 'rename', title: 'Renamed Thread Title' }))
      },
    },
    {
      set statusCode(code) { statusCode = code },
      get statusCode() { return statusCode },
      setHeader() {},
      end(buf) { bodyOut = Buffer.from(buf).toString('utf8') },
    },
    { principal: { kind: 'owner' } },
  )
  assert.equal(statusCode, 400)
  assert.equal(JSON.parse(bodyOut).error.code, 'invalid_action')

  // 4. Client ignores selections inside single-line <input> rename fields (including when activeElement is <input>)
  const plugin = loadClientModule()
  const { readActiveSelection } = plugin.__test
  const root = makeMockEl('div')
  const wbHost = root.append(makeMockEl('div', { 'data-stet-workbench-host': '' }))
  const renameWrapper = wbHost.append(makeMockEl('div'))
  const renameInput = renameWrapper.append(makeMockEl('input', { type: 'text', value: 'My Renamed Essay Title' }))
  const titleTextbox = wbHost.append(makeMockEl('div', { role: 'textbox', 'aria-label': 'Rename essay title', contenteditable: 'true' }))

  // Direct selection on <input>
  assert.equal(readActiveSelection({
    document: { activeElement: renameInput },
    getSelection: () => ({
      isCollapsed: false,
      anchorNode: renameInput,
      focusNode: renameInput,
      toString: () => 'My Renamed Essay Title',
    }),
  }), null)

  // Chromium/WebKit quirk: anchorNode is wrapper <div> while document.activeElement is <input>
  assert.equal(readActiveSelection({
    document: { activeElement: renameInput },
    getSelection: () => ({
      isCollapsed: false,
      anchorNode: renameWrapper,
      focusNode: renameWrapper,
      toString: () => 'My Renamed Essay Title',
    }),
  }), null)

  // Contenteditable rename/title field
  assert.equal(readActiveSelection({
    document: { activeElement: titleTextbox },
    getSelection: () => ({
      isCollapsed: false,
      anchorNode: titleTextbox,
      focusNode: titleTextbox,
      toString: () => 'My Renamed Essay Title',
    }),
  }), null)
})

test('host: apply() unwraps stetHost.hostCall envelopes for search_field, set_memome_flag errors, and health', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-focus-hostcall-'))
  const queuePath = join(dir, 'focus_flags_queue.jsonl')
  let routeHandler = null
  let flagFails = false
  let healthOffline = false
  const planted = []

  const ctx = {
    get(key) {
      if (key === 'stetHost') {
        return {
          hostCall: async (method, params) => {
            if (method === 'health') {
              return healthOffline
                ? { ok: false, error: { code: 'vault_unavailable', message: 'daemon offline' } }
                : { ok: true, value: { schema_version: 8 } }
            }
            if (method === 'search_field') {
              return {
                ok: true,
                value: {
                  items: [
                    { score: 0.91, node: { id: 'meme-envelope', kind: 'meme', content: 'epigenetic recall' } },
                  ],
                },
              }
            }
            if (method === 'set_memome_flag') {
              if (flagFails) {
                return { ok: false, error: { code: 'vault_unavailable', message: 'temporarily unavailable' } }
              }
              planted.push(params)
              return { ok: true, value: { id: 'flag_1' } }
            }
            return { ok: false, error: { code: 'unknown_method', message: method } }
          },
        }
      }
      if (key === 'webServer') {
        return {
          register(spec) {
            routeHandler = spec.handler
            return () => {}
          },
        }
      }
      return undefined
    },
    effect(fn) { return fn() },
  }

  try {
    applyHost(ctx, { queuePath })
    assert.equal(typeof routeHandler, 'function')

    const callRoute = async (method, body) => {
      let statusCode = 0
      let rawOut = ''
      await routeHandler(
        {
          method,
          headers: { host: '127.0.0.1:8787', origin: 'http://127.0.0.1:8787' },
          async *[Symbol.asyncIterator]() {
            if (body !== undefined) yield Buffer.from(JSON.stringify(body))
          },
        },
        {
          set statusCode(c) { statusCode = c },
          get statusCode() { return statusCode },
          setHeader() {},
          end(buf) { rawOut = Buffer.from(buf).toString('utf8') },
        },
        { principal: { kind: 'owner' } },
      )
      return { statusCode, json: JSON.parse(rawOut) }
    }

    // 1. Live search_field + set_memome_flag through { ok: true, value } envelope must match & apply flags.
    const live = await callRoute('POST', {
      action: 'attention',
      surface: 'reader',
      trigger: 'highlight',
      text: 'Epigenetic recall should match through unwrapped stetHost.hostCall envelopes',
    })
    assert.equal(live.statusCode, 200)
    assert.equal(live.json.ok, true)
    assert.equal(live.json.value.appliedCount, 3)
    assert.equal(planted.length, 3)

    // 2. { ok: false, error } from stetHost.hostCall must reject so flags queue instead of silently dropping.
    flagFails = true
    applyHost(ctx, { queuePath })
    const queued = await callRoute('POST', {
      action: 'attention',
      surface: 'reader',
      trigger: 'highlight',
      text: 'Second passage while set_memome_flag returns an error envelope must queue flags',
    })
    assert.equal(queued.statusCode, 200)
    assert.equal(queued.json.value.appliedCount, 0)
    assert.equal(queued.json.value.queuedCount, 3)
    assert.equal(queued.json.value.queueDepth, 3)

    // 3. { ok: false, error } from health must report vaultReachable: false (never true).
    healthOffline = true
    const status = await callRoute('GET')
    assert.equal(status.statusCode, 200)
    assert.equal(status.json.value.vaultReachable, false)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
