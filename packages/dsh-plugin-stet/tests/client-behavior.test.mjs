// Interactive smoke tests for the WP3 browser client.
//
// They mount the real `window.__ModuleLoader__` bundle into a jsdom document with a mocked
// `POST /api/stet` host and drive the actual controls: tree rendering, the single live
// CodeMirror + Automerge composer, the pulse session's canonical batches, createPost,
// cueTurn, prunePost, Reader Mode and the load-error state.

import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import vm from 'node:vm'

const require = createRequire(import.meta.url)
const { JSDOM } = require('jsdom')
const React = require('react')
const { act } = React

const clientPath = fileURLToPath(new URL('../client.js', import.meta.url))
const source = readFileSync(clientPath, 'utf8')

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

function initialState() {
  return {
    author_pubkey: 'a'.repeat(64),
    posts: [
      {
        post_id: 'p_root', parent_post_id: null, visibility: 'open', vault_only: false, board: 'local',
        created_at: 1000, author_pubkey: 'a'.repeat(64), tx_id: 1,
        nodes: [{ node_id: 'n_root', ordinal: 0, kind: 'paragraph', text: 'Root **body**' }],
      },
      {
        post_id: 'p_child', parent_post_id: 'p_root', visibility: 'pruned', vault_only: false,
        created_at: 2000, author_pubkey: 'a'.repeat(64), tx_id: 2,
        nodes: [{ node_id: 'n_child', ordinal: 0, kind: 'paragraph', text: 'Hidden pruned body' }],
      },
      {
        post_id: 'p_open', parent_post_id: 'p_root', visibility: 'open', vault_only: true,
        created_at: 2500, author_pubkey: 'b'.repeat(8), tx_id: 3,
        nodes: [{ node_id: 'n_open', ordinal: 0, kind: 'paragraph', text: 'Open child', attribution_json: '[{"source":"human"}]' }],
      },
      {
        post_id: 'p_grand', parent_post_id: 'p_child', visibility: 'open', vault_only: false,
        created_at: 3000, author_pubkey: 'a'.repeat(64), tx_id: 4,
        nodes: [{ node_id: 'n_grand', ordinal: 0, kind: 'paragraph', text: 'Grandchild stays visible' }],
      },
    ],
    edges: [
      {
        edge_id: 'e1', source_post_id: 'p_root', target_post_id: 'p_open', edge_type: 'supports', status: 'canon', rationale: 'because',
        votes: { up: 0, down: 0, score: 0, mine: 0 }, walks: { out: 0, in: 0, total: 0 },
      },
      {
        edge_id: 'e2', source_post_id: 'p_open', target_post_id: 'p_grand', edge_type: 'echoes', status: 'proposed',
        votes: { up: 0, down: 0, score: 0, mine: 0 }, walks: { out: 0, in: 0, total: 0 },
      },
    ],
    bursts: [
      { burst_id: 1, close_reason: 'pause' },
      { burst_id: 2, close_reason: 'enter' },
    ],
  }
}

/** @param {{ failState?: boolean }} [options] */
async function createApp(options = {}) {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  // Copy the browser globals CodeMirror and Automerge expect onto the Node global (React DOM
  // and the test's editor access run in the host realm, the plugin bundle runs in the vm).
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in globalThis) continue
    try { globalThis[key] = dom.window[key] } catch { /* getter-only globals are fine to skip */ }
  }

  // React DOM decides at module-load time whether a DOM exists. Load it only after the jsdom
  // window is installed, otherwise it falls back to its legacy attachEvent input polyfill.
  const { createRoot } = require('react-dom/client')

  const host = {
    calls: [],
    pulses: [],
    nextId: 1,
    failState: options.failState === true,
    failNextCreatePost: false,
    state: options.state ? JSON.parse(JSON.stringify(options.state)) : initialState(),
  }
  host.methods = {
    state: () => JSON.parse(JSON.stringify(host.state)),
    createPost(params) {
      if (host.failNextCreatePost) {
        host.failNextCreatePost = false
        throw new Error('createPost failed for the test')
      }
      const id = 'p_new' + host.nextId
      const nodeId = 'n_new' + host.nextId
      host.nextId += 1
      host.state.posts.push({
        post_id: id, parent_post_id: params.parent_post_id ?? null, visibility: 'open', vault_only: false,
        created_at: 10000 + host.state.posts.length, author_pubkey: 'a'.repeat(64),
        tx_id: host.nextId,
        nodes: params.text ? [{ node_id: nodeId, ordinal: 0, kind: 'paragraph', text: params.text }] : [],
      })
      return { post_id: id, tx_id: host.nextId }
    },
    createEdge(params) {
      const id = 'e_new' + host.nextId
      host.nextId += 1
      const edge = {
        edge_id: id,
        source_post_id: params.source_post_id,
        target_post_id: params.target_post_id,
        edge_type: params.edge_type,
        author_pubkey: 'a'.repeat(64),
        rationale: params.rationale || '',
        status: 'canon',
        created_at: 10000 + host.nextId,
        votes: { up: 0, down: 0, score: 0, mine: 0 },
        walks: { out: 0, in: 0, total: 0 },
      }
      host.state.edges.push(edge)
      return edge
    },
    setEdgeStatus(params) {
      const edge = host.state.edges.find((row) => row.edge_id === params.edge_id)
      if (!edge) throw new Error('edge not found: ' + params.edge_id)
      edge.status = params.status
      return { ...edge }
    },
    voteEdge(params) {
      const edge = host.state.edges.find((row) => row.edge_id === params.edge_id)
      if (!edge) throw new Error('edge not found: ' + params.edge_id)
      const votes = edge.votes || { up: 0, down: 0, score: 0, mine: 0 }
      if (votes.mine === 1) votes.up = Math.max(0, votes.up - 1)
      if (votes.mine === -1) votes.down = Math.max(0, votes.down - 1)
      if (params.value === 1) votes.up += 1
      if (params.value === -1) votes.down += 1
      votes.mine = params.value
      votes.score = votes.up - votes.down
      edge.votes = votes
      return { ...edge }
    },
    recordEdgeWalk(params) {
      const edge = host.state.edges.find((row) => row.edge_id === params.edge_id)
      if (!edge) throw new Error('edge not found: ' + params.edge_id)
      const walks = edge.walks || { out: 0, in: 0, total: 0 }
      if (params.direction === 'out') walks.out += 1
      if (params.direction === 'in') walks.in += 1
      walks.total += 1
      edge.walks = walks
      return { ...edge }
    },
    updatePost(params) {
      const post = host.state.posts.find((row) => row.post_id === params.post_id)
      if (!post) throw new Error('post not found: ' + params.post_id)
      if (post.tx_id !== params.base_tx_id) {
        const error = new Error('base tx ' + params.base_tx_id + ' does not match ' + post.tx_id)
        error.code = 'stale_base'
        throw error
      }
      host.nextId += 1
      const txId = host.nextId
      post.tx_id = txId
      post.nodes = (params.nodes || []).map((node, index) => ({
        node_id: node.node_id,
        ordinal: node.ordinal === undefined ? index : node.ordinal,
        kind: node.kind,
        text: node.text,
        attribution_json: node.attribution_json || '[]',
        tx_id: txId,
      }))
      return { post_id: params.post_id, tx_id: txId }
    },
    acceptMarginCard(params) {
      const card = host.state.cards.find((row) => row.card_id === params.card_id)
      if (!card) throw new Error('card not found: ' + params.card_id)
      if (card.status !== 'proposed') {
        const error = new Error('card is ' + card.status)
        error.code = 'card_not_proposed'
        throw error
      }
      if (card.kind !== 'inline_edit' || !card.diff) {
        const error = new Error('card is not inline_edit')
        error.code = 'card_not_actionable'
        throw error
      }
      const post = host.state.posts.find((row) => row.post_id === card.post_id)
      const node = post && post.nodes.find((row) => row.node_id === card.target_node_id)
      if (!node) throw new Error('card target not found: ' + card.target_node_id)
      if (node.text !== card.diff.from) {
        const error = new Error('the target text changed')
        error.code = 'stale_card'
        throw error
      }
      host.nextId += 1
      const txId = host.nextId
      post.tx_id = txId
      node.text = params.text === undefined ? card.diff.to : params.text
      card.status = params.text === undefined ? 'accepted' : 'modified'
      return { card_id: card.card_id, status: card.status, tx_id: txId }
    },
    dismissMarginCard(params) {
      const card = host.state.cards.find((row) => row.card_id === params.card_id)
      if (!card) throw new Error('card not found: ' + params.card_id)
      if (card.status !== 'proposed') {
        const error = new Error('card is ' + card.status)
        error.code = 'card_not_proposed'
        throw error
      }
      card.status = 'dismissed'
      return { card_id: card.card_id, status: 'dismissed' }
    },
    reanalyzeTaste(params) {
      return {
        checked: 3,
        manual: params.manual === true,
        snapshots: [{ scope: 'global' }, { scope: 'project' }, { scope: 'document' }],
      }
    },
    setActiveProfile(params) {
      if (!['summoned', 'drafting', 'revising'].includes(params.profile)) {
        throw new Error('bad profile: ' + params.profile)
      }
      host.state.active_profile = params.profile
      return { active_profile: params.profile }
    },
    cueTurn(params) {
      const id = 'p_cue' + host.nextId
      host.nextId += 1
      host.state.posts.push({
        post_id: id, parent_post_id: params.post_id, visibility: 'open', vault_only: false,
        created_at: 10000 + host.state.posts.length, author_pubkey: 'a'.repeat(64),
        tx_id: host.nextId, nodes: [],
      })
      return { post_id: id, tx_id: host.nextId }
    },
    prunePost(params) {
      const post = host.state.posts.find((row) => row.post_id === params.post_id)
      post.visibility = 'pruned'
      return { post_id: params.post_id, visibility: 'pruned' }
    },
    ingestPulse(params) {
      host.pulses.push(params)
      if (params.batch.events.length > 0) {
        host.state.bursts.push({ burst_id: host.state.bursts.length + 1, close_reason: 'pause' })
      }
      return { accepted: true, burst_ids: [] }
    },
  }

  const fetchMock = async (url, init) => {
    assert.equal(url, '/api/stet')
    const request = JSON.parse(init.body)
    host.calls.push({ method: request.method, params: request.params })
    try {
      if (host.failState) throw new Error('boom')
      const value = host.methods[request.method](request.params)
      return { ok: true, status: 200, text: async () => JSON.stringify({ ok: true, value }) }
    } catch (error) {
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify({ ok: false, error: { code: error.code || 'test', message: String(error.message) } }),
      }
    }
  }

  let entry = null
  dom.window.__ModuleLoader__ = { load(spec) { entry = spec } }
  dom.window.__DSH_STET_TEST__ = true

  const sandbox = {
    window: dom.window,
    document: dom.window.document,
    performance: globalThis.performance,
    crypto: globalThis.crypto,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    fetch: fetchMock,
    navigator: dom.window.navigator,
    TextEncoder,
    TextDecoder,
    atob,
    btoa,
    queueMicrotask,
  }
  // Never overwrite the vm realm's own intrinsics (Object/Array/Uint8Array/... exist on the
  // jsdom window too) with jsdom's realm copies: mixing realms breaks Automerge's prototype
  // checks and wasm typed arrays.
  const vmIntrinsics = new Set(vm.runInNewContext('Object.getOwnPropertyNames(globalThis)', {}))
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in sandbox || vmIntrinsics.has(key)) continue
    try { sandbox[key] = dom.window[key] } catch { /* skip */ }
  }
  sandbox.window = dom.window
  sandbox.globalThis = sandbox
  vm.runInNewContext(source, sandbox, { filename: clientPath })

  assert.equal(entry.id, '@stet/dsh-plugin-stet')
  const plugin = entry.factory((name) => {
    assert.equal(name, 'react')
    return React
  })
  const registrations = []
  plugin.apply({
    slots: {
      inject(name, callback) { callback() },
      register(meta, component) { registrations.push({ meta, component }); return () => {} },
    },
  })
  const Page = registrations.find((row) => row.meta.name === 'main').component

  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)
  await act(async () => {
    root.render(React.createElement(Page))
    await sleep(20)
  })

  const flush = async (ms = 0) => {
    await act(async () => { await sleep(ms) })
  }
  const waitFor = async (predicate, timeoutMs = 5000) => {
    const deadline = Date.now() + timeoutMs
    while (!predicate()) {
      if (Date.now() > deadline) throw new Error('timed out waiting for a condition')
      await flush(50)
    }
  }
  const waitForComposer = async () => {
    await waitFor(() => plugin.__test.getActiveComposer() !== null)
    return plugin.__test.getActiveComposer()
  }
  const click = (node) => {
    assert.ok(node, 'expected a button to click')
    node.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }
  const button = (scope, label) => [...scope.querySelectorAll('button')].find((node) => node.textContent.trim() === label)
  const setEditorText = async (editor, text) => {
    await act(async () => {
      editor.view.dispatch({
        changes: { from: 0, to: editor.view.state.doc.length, insert: text },
        userEvent: 'input.type',
      })
    })
  }
  const pressKeys = async (session, pairs) => {
    // DOM KeyboardEvent.timeStamp is in milliseconds; @stet/pulse multiplies it by 1000 for hw_ts_us.
    const base = performance.now() + 10
    await act(async () => {
      pairs.forEach(([key, code], index) => {
        const at = base + index * 90
        session.captureKeyDown({ key, code, timeStamp: at })
        session.captureKeyUp({ key, code, timeStamp: at + 50 })
      })
    })
  }
  const cleanup = async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  }

  return {
    dom, host, container, root, plugin, click, button, flush, waitFor, waitForComposer,
    setEditorText, pressKeys, cleanup,
  }
}

test('the Arrows lens reads post_edges and toggles back to the thread', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, click, button, flush } = app

  assert.ok(container.querySelector('.stet-thread'), 'thread is the initial view')
  assert.equal(container.querySelector('[data-stet-arrows-lens]'), null)

  await act(async () => { click(button(container, 'Arrows')) })
  await flush()
  const lens = container.querySelector('[data-stet-arrows-lens]')
  assert.ok(lens, 'Arrows lens is visible')
  assert.equal(container.querySelector('.stet-thread'), null, 'the thread view is replaced, not duplicated')
  assert.match(lens.textContent, /2 arrows/)
  assert.match(lens.textContent, /2 types/)

  const supports = lens.querySelector('[data-edge-id="e1"]')
  assert.ok(supports, 'the supports arrow is listed')
  assert.equal(supports.getAttribute('data-edge-type'), 'supports')
  assert.equal(supports.getAttribute('data-edge-status'), 'canon')
  assert.match(supports.textContent, /supports/)
  assert.match(supports.textContent, /Root body/)
  assert.match(supports.textContent, /Open child/)
  assert.match(supports.textContent, /because/)

  const echoes = lens.querySelector('[data-edge-id="e2"]')
  assert.equal(echoes.getAttribute('data-edge-status'), 'proposed')

  await act(async () => { click(button(container, 'Thread')) })
  await flush()
  assert.ok(container.querySelector('.stet-thread'))
  assert.equal(container.querySelector('[data-stet-arrows-lens]'), null)
})

test('the Arrows lens defaults to subtag_of and creates it through createEdge, then reloads state', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, dom, host, click, button, flush, waitFor } = app

  await act(async () => { click(button(container, 'Arrows')) })
  await flush()
  const setValue = async (node, value) => {
    await act(async () => {
      const prototype = node.tagName === 'SELECT'
        ? dom.window.HTMLSelectElement.prototype
        : dom.window.HTMLInputElement.prototype
      Object.getOwnPropertyDescriptor(prototype, 'value').set.call(node, value)
      node.dispatchEvent(new dom.window.Event(node.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }))
    })
  }

  const typeSelect = container.querySelector('[data-stet-edge-type]')
  assert.equal(typeSelect.value, 'subtag_of', 'subtag_of is the default relation')
  assert.deepEqual(
    Array.from(typeSelect.options).map((option) => option.value),
    ['subtag_of', 'next', 'starts'],
    'the dissolved tag relation is not offered')

  await setValue(container.querySelector('[data-stet-edge-source]'), 'p_root')
  await setValue(container.querySelector('[data-stet-edge-target]'), 'p_open')
  await setValue(container.querySelector('[data-stet-edge-rationale]'), 'classified')

  const submit = container.querySelector('[data-stet-edge-submit]')
  assert.equal(submit.disabled, false)
  await act(async () => { click(submit) })
  await waitFor(() => host.calls.some((call) => call.method === 'createEdge'))
  await waitFor(() => host.state.edges.length === 3)
  await flush(40)

  assert.deepEqual(
    host.calls.find((call) => call.method === 'createEdge').params,
    { source_post_id: 'p_root', target_post_id: 'p_open', edge_type: 'subtag_of', rationale: 'classified' })
  const added = host.state.edges.find((edge) => edge.edge_type === 'subtag_of')
  assert.ok(added, 'the mock host received the subtag_of arrow')
  assert.match(container.querySelector('[data-stet-arrows-lens]').textContent, /3 arrows/)
  assert.ok(container.querySelector('[data-edge-id="' + added.edge_id + '"]'), 'the new Arrow is rendered')
  assert.equal(container.querySelector('[data-stet-edge-source]').value, '', 'the form clears after success')
})

test('the Arrows lens canonizes and prunes an Arrow through setEdgeStatus', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, host, click, button, flush, waitFor } = app

  await act(async () => { click(button(container, 'Arrows')) })
  await flush()

  assert.ok(container.querySelector('[data-stet-edge-canonize="e2"]'), 'proposed arrow can be canonized')
  assert.equal(container.querySelector('[data-stet-edge-canonize="e1"]'), null, 'canon arrow has no canonize action')
  assert.ok(container.querySelector('[data-stet-edge-prune="e1"]'), 'canon arrow can still be pruned')

  await act(async () => { click(container.querySelector('[data-stet-edge-canonize="e2"]')) })
  await waitFor(() => host.state.edges.find((edge) => edge.edge_id === 'e2').status === 'canon')
  await flush(50)
  assert.deepEqual(
    host.calls.find((call) => call.method === 'setEdgeStatus').params,
    { edge_id: 'e2', status: 'canon' })
  assert.equal(container.querySelector('[data-edge-id="e2"]').getAttribute('data-edge-status'), 'canon')
  assert.equal(container.querySelector('[data-stet-edge-canonize="e2"]'), null)

  const prune = container.querySelector('[data-stet-edge-prune="e2"]')
  assert.ok(prune, 'a canon arrow has a prune action')
  await act(async () => { click(prune) })
  await waitFor(() => host.state.edges.find((edge) => edge.edge_id === 'e2').status === 'pruned')
  await flush(50)
  assert.deepEqual(
    host.calls.filter((call) => call.method === 'setEdgeStatus').at(-1).params,
    { edge_id: 'e2', status: 'pruned' })
  assert.equal(container.querySelector('[data-edge-id="e2"]').getAttribute('data-edge-status'), 'pruned')
  assert.equal(container.querySelector('[data-stet-edge-prune="e2"]'), null)
})

test('the Arrows lens votes on an Arrow and records a clickthrough walk', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, host, click, button, flush, waitFor } = app

  await act(async () => { click(button(container, 'Arrows')) })
  await flush()
  const upvote = container.querySelector('[data-stet-edge-upvote="e1"]')
  assert.ok(upvote, 'a vote control is present')
  assert.equal(upvote.getAttribute('aria-pressed'), 'false')

  await act(async () => { click(upvote) })
  await waitFor(() => host.state.edges.find((edge) => edge.edge_id === 'e1').votes.up === 1)
  await flush(25)
  assert.deepEqual(
    host.calls.find((call) => call.method === 'voteEdge').params,
    { edge_id: 'e1', value: 1 })
  assert.equal(container.querySelector('[data-stet-edge-score="e1"]').textContent, '+1')
  assert.equal(container.querySelector('[data-stet-edge-upvote="e1"]').getAttribute('aria-pressed'), 'true')

  await act(async () => { click(container.querySelector('[data-stet-edge-follow-out="e1"]')) })
  await waitFor(() => host.state.edges.find((edge) => edge.edge_id === 'e1').walks.out === 1)
  await flush(50)
  assert.deepEqual(
    host.calls.find((call) => call.method === 'recordEdgeWalk').params,
    { edge_id: 'e1', direction: 'out' })
  await waitFor(() => container.querySelector('.stet-thread') !== null)
  assert.equal(container.querySelector('[data-stet-arrows-lens]'), null, 'following returns to Thread view')
})

test('the Threads lens starts a thread and appends a next Arrow to the chain', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, dom, host, click, button, flush, waitFor } = app
  const setSelect = async (selector, value) => {
    const node = container.querySelector(selector)
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLSelectElement.prototype, 'value').set.call(node, value)
      node.dispatchEvent(new dom.window.Event('change', { bubbles: true }))
    })
  }

  await act(async () => { click(button(container, 'Threads')) })
  await flush()
  assert.ok(container.querySelector('[data-stet-threads-lens]'), 'the Threads lens is visible')
  assert.match(container.textContent, /No threads yet/)

  await setSelect('[data-stet-thread-head]', 'p_root')
  await setSelect('[data-stet-thread-first]', 'p_open')
  await act(async () => { click(container.querySelector('[data-stet-thread-start]')) })
  await waitFor(() => host.state.edges.some((edge) =>
    edge.edge_type === 'starts' && edge.source_post_id === 'p_root' && edge.target_post_id === 'p_open'))
  await flush(40)
  const startsCall = host.calls.find((call) => call.method === 'createEdge' &&
    call.params.edge_type === 'starts')
  assert.deepEqual(startsCall.params, {
    source_post_id: 'p_root', target_post_id: 'p_open', edge_type: 'starts', rationale: 'thread start',
  })
  await waitFor(() => container.querySelector('[data-stet-thread-head="p_root"]') !== null)
  let chain = container.querySelector('[data-stet-thread-head="p_root"]')
  assert.deepEqual(
    [...chain.querySelectorAll('[data-stet-thread-post]')].map((node) => node.getAttribute('data-stet-thread-post')),
    ['p_open'])

  await setSelect('[data-stet-thread-next="p_root"]', 'p_grand')
  await act(async () => { click(container.querySelector('[data-stet-thread-append="p_root"]')) })
  await waitFor(() => host.state.edges.some((edge) =>
    edge.edge_type === 'next' && edge.source_post_id === 'p_open' && edge.target_post_id === 'p_grand'))
  await flush(40)
  assert.deepEqual(
    host.calls.find((call) => call.method === 'createEdge' &&
      call.params.edge_type === 'next').params,
    { source_post_id: 'p_open', target_post_id: 'p_grand', edge_type: 'next', rationale: 'thread continuation' })
  chain = container.querySelector('[data-stet-thread-head="p_root"]')
  assert.deepEqual(
    [...chain.querySelectorAll('[data-stet-thread-post]')].map((node) => node.getAttribute('data-stet-thread-post')),
    ['p_open', 'p_grand'])
})

test('thread renders, the live composer posts a pulse batch, then cues, prunes and toggles Reader Mode', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { dom, host, container, flush, waitFor, waitForComposer, click, button, setEditorText, pressKeys } = app
  const text = () => container.textContent

  // --- settled tree, pruned stub and flairs ------------------------------------------------
  assert.match(text(), /Root body/)
  assert.equal(container.querySelector('.stet-md strong')?.textContent, 'body')
  assert.match(text(), /Pruned post\. Its replies remain below\./)
  assert.doesNotMatch(text(), /Hidden pruned body/)
  assert.match(text(), /Grandchild stays visible/)
  assert.match(text(), /2 bursts/)
  assert.match(text(), /last enter/)
  assert.match(text(), /4 posts/)
  assert.deepEqual(
    [...container.querySelectorAll('li[data-post-id="p_root"] > article > ol.stet-children > li')].map((li) => li.getAttribute('data-post-id')),
    ['p_child', 'p_open'],
    'children are in creation order',
  )
  const rootArticle = container.querySelector('li[data-post-id="p_root"] > article')
  assert.ok(rootArticle.querySelector('[data-edge-type="supports"]'), 'canon edge flair on the root')
  assert.match(container.querySelector('li[data-post-id="p_child"] > article [data-edge-status="proposed"]').textContent, /proposed/)
  assert.match(container.querySelector('li[data-post-id="p_open"] > article').textContent, /vault only/)

  // --- reply composer: real CM6 + Automerge view, no textarea --------------------------------
  await act(async () => { click(button(rootArticle, 'Reply')) })
  assert.ok(container.querySelector('[data-stet-composer="p_root"]'), 'reply composer opened under the post')
  const debug = await waitForComposer()
  const composer = container.querySelector('[data-stet-composer="p_root"]')
  assert.equal(container.querySelector('textarea'), null, 'the old textarea composer is gone')
  assert.ok(composer.querySelector('.cm-editor'), 'a real CodeMirror editor is mounted')
  assert.ok(composer.querySelector('.cm-content[contenteditable="true"]'), 'the CM content is editable')
  assert.equal(debug.attachment.session.adapter, 'codemirror6')
  assert.equal(debug.attachment.session.docId, 'p_root')
  assert.equal(debug.editor.view.state.doc.toString(), '')
  assert.equal(dom.window.document.activeElement, debug.editor.view.contentDOM, 'the composer takes focus')

  await setEditorText(debug.editor, 'A reply')
  await pressKeys(debug.attachment.session, [['a', 'KeyA'], ['b', 'KeyB']])
  assert.equal(debug.editor.view.state.doc.toString(), 'A reply')
  assert.equal(debug.editor.doc.body, 'A reply', 'CodeMirror edits reach the Automerge document')
  assert.ok(Object.keys(debug.editor.doc.anchors).includes('n_root'), 'the live anchor is seeded from the parent node id')
  const live = debug.editor.selectionAnchors()
  assert.ok(live, 'the edited document has a live Automerge selection anchor')

  await waitFor(() => host.pulses.length === 1)
  await flush(20)
  const batch = host.pulses[0].batch
  assert.equal(host.pulses[0].post_id, 'p_root')
  assert.equal(batch.schema, 'stet.pulse.batch.v1')
  assert.equal(batch.adapter, 'codemirror6')
  assert.match(batch.session_id, /^[0-9a-f]{32}$/)
  assert.equal(batch.batch_seq, 1)
  assert.equal(batch.close_reason, 'interval')
  assert.equal(batch.doc_id, 'p_root')
  assert.deepEqual(batch.dropped, [])
  assert.ok(Number.isFinite(batch.flushed_at_hw_us))
  assert.deepEqual(batch.events.map((event) => event.seq), batch.events.map((_event, index) => index + 1),
    'pulse sequence numbers are contiguous from the first accepted record')
  assert.ok(batch.events.every((event) => event.doc_id === 'p_root'))
  assert.ok(batch.events.every((event) => event.node_id === null || event.node_id === live.head.node_id),
    'event anchors come from the live Automerge anchor map')
  // The real CM6 adapter also records the selection changes its DOM dispatch produces.
  const keyEvents = batch.events.filter((event) => event.kind === 'keydown' || event.kind === 'keyup')
  assert.deepEqual(keyEvents.map((event) => event.kind), ['keydown', 'keyup', 'keydown', 'keyup'])
  assert.ok(keyEvents.every((event) => event.node_id === live.head.node_id))
  assert.equal(keyEvents[0].payload.typing_key, true)
  assert.equal(keyEvents[0].payload.repeat, false)
  assert.equal(keyEvents[0].payload.flight_us, null)
  assert.equal(keyEvents[0].payload.rollover, false)
  assert.equal(keyEvents[0].payload.modifiers.shift, false)
  assert.equal(keyEvents[0].payload.clock_source, 'event_timeStamp')
  assert.equal(keyEvents[1].payload.dwell_us, 50_000)
  assert.equal(keyEvents[2].payload.flight_us, 40_000)

  await flush(10)
  assert.match(text(), /3 bursts/)
  assert.match(text(), /last pause/, 'the state refresh after a pulse batch shows the new burst')
  assert.match(container.querySelector('.stet-pulseStat').textContent, /1 batch sent/)
  assert.ok(container.querySelector('[data-stet-composer="p_root"] .cm-editor'), 'the composer survives the refresh')

  // --- post: createPost is called with the composer parent and text --------------------------
  const callsBeforePost = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="p_root"]'), 'Post')) })
  await flush(20)
  const postCalls = host.calls.slice(callsBeforePost)
  const createCall = postCalls.find((row) => row.method === 'createPost')
  assert.deepEqual(createCall.params, { parent_post_id: 'p_root', text: 'A reply' })
  assert.equal(container.querySelector('[data-stet-composer]'), null, 'the composer closes after posting')
  assert.equal(container.querySelector('.cm-editor'), null, 'the CodeMirror view is removed with the composer')
  assert.equal(app.plugin.__test.getActiveComposer(), null)
  assert.match(text(), /A reply/)
  assert.ok(container.querySelector('li[data-post-id="p_root"] article li[data-post-id^="p_new"]'))

  // --- only one composer at a time -----------------------------------------------------------
  await act(async () => {
    click(button(container.querySelector('li[data-post-id="p_open"] > article'), 'Reply'))
    click(button(container.querySelector('li[data-post-id="p_grand"] > article'), 'Reply'))
  })
  await waitForComposer()
  assert.equal(container.querySelectorAll('[data-stet-composer]').length, 1)
  assert.equal(container.querySelectorAll('.cm-editor').length, 1)
  assert.equal(container.querySelectorAll('textarea').length, 0)
  assert.ok(container.querySelector('[data-stet-composer="p_grand"]'))
  await act(async () => { click(button(container.querySelector('[data-stet-composer]'), 'Cancel')) })
  assert.equal(container.querySelector('[data-stet-composer]'), null)
  assert.equal(container.querySelector('.cm-editor'), null)

  // --- new thread: buffer pulse until the post exists, then bind + ingest -------------------
  await act(async () => { click(button(container, 'New thread')) })
  const rootComposer = container.querySelector('[data-stet-composer="new-thread"]')
  assert.ok(rootComposer)
  const rootDebug = await waitForComposer()
  await setEditorText(rootDebug.editor, 'hi')
  await pressKeys(rootDebug.attachment.session, [['h', 'KeyH'], ['i', 'KeyI']])
  const beforeNewThreadPulse = host.calls.length
  await flush(1150)
  assert.equal(
    host.calls.slice(beforeNewThreadPulse).filter((row) => row.method === 'ingestPulse').length,
    0,
    'a new-root composer cannot ingest against a post that does not exist yet',
  )

  const callsBeforeRootPost = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="new-thread"]'), 'Post')) })
  await flush(30)
  const rootPostCalls = host.calls.slice(callsBeforeRootPost).map((row) => row.method)
  assert.ok(rootPostCalls.indexOf('createPost') >= 0)
  assert.ok(rootPostCalls.indexOf('createPost') < rootPostCalls.indexOf('ingestPulse'),
    'the buffered pulse batch is sent after the new root exists')
  const rootCreate = host.calls.slice(callsBeforeRootPost).find((row) => row.method === 'createPost')
  assert.deepEqual(rootCreate.params, { parent_post_id: null, text: 'hi' })
  const lastPulse = host.pulses[host.pulses.length - 1]
  assert.equal(lastPulse.post_id, lastPulse.batch.doc_id)
  assert.match(lastPulse.batch.doc_id, /^p_new/)
  assert.equal(lastPulse.batch.adapter, 'codemirror6')
  assert.equal(lastPulse.batch.events.filter((event) => event.kind === 'keydown' || event.kind === 'keyup').length, 4)
  assert.ok(lastPulse.batch.events.every((event) => event.doc_id === lastPulse.batch.doc_id))
  assert.ok(lastPulse.batch.events.every((event) => /^n_new/.test(event.node_id)), 'the created root first node anchors the batch')
  assert.equal(container.querySelector('[data-stet-composer]'), null)

  // --- Cue Turn creates a child and reveals it ------------------------------------------------
  const openArticle = container.querySelector('li[data-post-id="p_open"] > article')
  const beforeCue = host.calls.length
  await act(async () => { click(button(openArticle, 'Cue Turn')) })
  await flush(20)
  const cueCall = host.calls.slice(beforeCue).find((row) => row.method === 'cueTurn')
  assert.deepEqual(cueCall.params, { post_id: 'p_open' })
  const cuePost = host.state.posts[host.state.posts.length - 1]
  const cueArticle = container.querySelector('li[data-post-id="' + cuePost.post_id + '"] > article')
  assert.ok(cueArticle, 'the cue child is visible')
  assert.match(cueArticle.className, /stet-post--revealed/)
  assert.match(cueArticle.textContent, /Empty post\./)
  assert.equal(dom.window.document.activeElement, cueArticle, 'the created child receives focus')

  // --- Prune: body becomes a stub, children remain, Prune disappears ------------------------
  const beforePrune = host.calls.length
  await act(async () => { click(button(container.querySelector('li[data-post-id="p_root"] > article > .stet-actions'), 'Prune')) })
  await flush(20)
  assert.ok(host.calls.slice(beforePrune).some((row) => row.method === 'prunePost' && row.params.post_id === 'p_root'))
  const prunedArticle = container.querySelector('li[data-post-id="p_root"] > article')
  assert.match(prunedArticle.textContent, /Pruned post\./)
  assert.doesNotMatch(prunedArticle.querySelector(':scope > .stet-postBody')?.textContent || '', /Root body/)
  assert.match(text(), /A reply/)
  assert.match(text(), /Grandchild stays visible/)
  const prunedActions = prunedArticle.querySelector(':scope > .stet-actions')
  assert.ok(button(prunedActions, 'Reply'))
  assert.equal(button(prunedActions, 'Prune'), undefined)

  // --- Reader Mode ----------------------------------------------------------------------------
  await act(async () => { click(button(container, 'Reader mode')) })
  assert.match(container.querySelector('.stet-page').className, /stet-page--reader/)
  assert.equal(container.querySelector('.stet-actions'), null)
  assert.equal(button(container, 'New thread'), undefined)
  assert.equal(button(container, 'Reader mode').getAttribute('aria-pressed'), 'true')
  assert.match(text(), /Grandchild stays visible/)
  await act(async () => { click(button(container, 'Reader mode')) })
  assert.ok(container.querySelector('.stet-actions'))
  assert.ok(button(container, 'New thread'))
})

test('composer teardown removes the CM view and pulse listeners; failures keep the draft', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { host, container, flush, waitForComposer, click, button, setEditorText, pressKeys } = app

  // Open a reply composer and tear it down with Cancel.
  await act(async () => { click(button(container.querySelector('li[data-post-id="p_open"] > article'), 'Reply')) })
  const first = await waitForComposer()
  assert.ok(container.querySelector('[data-stet-composer="p_open"] .cm-editor'))
  assert.equal(container.querySelector('textarea'), null)
  await setEditorText(first.editor, 'discarded draft')
  await pressKeys(first.attachment.session, [['a', 'KeyA']])
  const firstSession = first.attachment.session.sessionId
  await act(async () => { click(button(container.querySelector('[data-stet-composer="p_open"]'), 'Cancel')) })
  await flush(20)
  assert.equal(container.querySelector('[data-stet-composer]'), null)
  assert.equal(container.querySelector('.cm-editor'), null)
  assert.equal(app.plugin.__test.getActiveComposer(), null)
  assert.equal(first.editor.view.dom.isConnected, false, 'the CM view DOM is detached')
  assert.equal(first.attachment.session.active, false, 'the pulse session was detached (listeners + timer cleared)')
  assert.equal(first.attachment.session.attachedTarget, null)

  // Re-opening is a fresh attach: same target, a new pulse session.
  await act(async () => { click(button(container.querySelector('li[data-post-id="p_open"] > article'), 'Reply')) })
  const second = await waitForComposer()
  assert.notEqual(second.attachment.session.sessionId, firstSession)
  assert.equal(second.editor.view.state.doc.toString(), '', 'Cancel discarded the draft')

  // A failed createPost must not close the composer or lose the draft; the pulse batch went first.
  await setEditorText(second.editor, 'draft survives failure')
  await pressKeys(second.attachment.session, [['d', 'KeyD']])
  host.failNextCreatePost = true
  const callsBeforeFailedPost = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="p_open"]'), 'Post')) })
  await flush(30)
  const failedCalls = host.calls.slice(callsBeforeFailedPost).map((row) => row.method)
  assert.ok(failedCalls.includes('ingestPulse'), 'the pulse batch is sent before createPost')
  assert.ok(failedCalls.indexOf('ingestPulse') < failedCalls.indexOf('createPost'))
  assert.equal(second.editor.view.state.doc.toString(), 'draft survives failure', 'the CM draft is kept on error')
  assert.ok(container.querySelector('[data-stet-composer="p_open"] .cm-editor'), 'the composer stays open')
  assert.match(container.querySelector('.stet-composerError').textContent, /createPost failed for the test/)

  // Retry succeeds and closes the composer.
  await act(async () => { click(button(container.querySelector('[data-stet-composer="p_open"]'), 'Post')) })
  await flush(30)
  assert.equal(container.querySelector('[data-stet-composer]'), null)
  assert.match(container.textContent, /draft survives failure/)
})

test('the pulse outbox carries a failed batch forward with the same batch_seq and events', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const bridge = app.plugin.__test.createPulseBridge(async (method, params) => {
    assert.equal(method, 'ingestPulse')
    attempts.push(params)
    if (attempts.length === 1) throw new Error('temporary outage')
    return { accepted: true, burst_ids: [] }
  })
  const attempts = []
  bridge.setBinding({ postId: 'p_root' })

  const batch = {
    schema: 'stet.pulse.batch.v1',
    session_id: 'a'.repeat(32),
    doc_id: 'draft-placeholder',
    batch_seq: 1,
    adapter: 'codemirror6',
    flushed_at_hw_us: 1234,
    close_reason: 'manual',
    events: [{ session_id: 'a'.repeat(32), doc_id: 'draft-placeholder', node_id: 'n_draft', seq: 1, hw_ts_us: 1000, kind: 'keydown', payload: {} }],
    dropped: [],
  }
  assert.equal(bridge.accept(batch), true)
  assert.equal(bridge.snapshot().pending, 1)

  const first = await bridge.drain()
  assert.equal(first, false, 'the failed HTTP call is backpressure, not a lost batch')
  assert.equal(bridge.snapshot().pending, 1)
  assert.equal(bridge.snapshot().error, 'temporary outage')

  const second = await bridge.drain()
  assert.equal(second, true)
  assert.equal(attempts.length, 2)
  assert.equal(attempts[1].post_id, 'p_root')
  assert.equal(attempts[1].batch.doc_id, 'p_root')
  assert.equal(attempts[1].batch.events[0].doc_id, 'p_root')
  assert.equal(attempts[1].batch.events[0].seq, attempts[0].batch.events[0].seq)
  assert.equal(attempts[1].batch.events[0].node_id, attempts[0].batch.events[0].node_id)
  assert.equal(attempts[1].batch.events[0].kind, attempts[0].batch.events[0].kind)
  assert.equal(attempts[1].batch.batch_seq, 1)
  assert.equal(attempts[1].batch.events[0].seq, 1)
  assert.equal(bridge.snapshot().pending, 0)
  assert.equal(bridge.snapshot().sent, 1)
  assert.equal(bridge.snapshot().error, null)
  bridge.dispose()
})

test('an unavailable host route renders a durable error state and Retry recovers', async (t) => {
  const app = await createApp({ failState: true })
  t.after(() => app.cleanup())
  const { host, container, flush, click, button } = app

  assert.match(container.textContent, /Stet is not connected/)
  assert.ok(button(container, 'Retry'))
  host.failState = false
  await act(async () => { click(button(container, 'Retry')) })
  await flush(20)
  assert.ok(button(container, 'Reader mode'), 'the thread UI replaced the error state after Retry')
  assert.ok(container.querySelectorAll('li[data-post-id]').length > 0)
})

test('document tabs: Open -> edit -> Save sends updatePost with base/nodes/text and preserves tabs and drafts', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { host, container, flush, waitFor, waitForComposer, plugin, click, button, setEditorText, pressKeys } = app
  const article = (id) => container.querySelector('li[data-post-id="' + id + '"] > article')
  const actions = (id) => article(id).querySelector(':scope > .stet-actions')
  const tabs = () => [...container.querySelectorAll('[role="tab"]')]
  const editComposer = (id) => container.querySelector('[data-stet-composer="edit:' + id + '"]')
  const waitForEdit = async (id) => {
    await waitFor(() => editComposer(id) && editComposer(id).querySelector('.cm-editor'))
    return plugin.__test.getActiveComposer()
  }

  // Open a document tab from the post action row.
  await act(async () => { click(button(actions('p_open'), 'Open')) })
  assert.ok(container.querySelector('.stet-docDock'), 'the document dock appears')
  assert.ok(container.querySelector('[role="tablist"]'))
  assert.equal(tabs().length, 1)
  assert.equal(tabs()[0].getAttribute('aria-selected'), 'true')
  assert.match(tabs()[0].textContent, /Open child/)
  assert.ok(tabs()[0].parentElement.querySelector('.stet-docTabClose[aria-label]'), 'each tab has an accessible close button')
  let active = await waitForEdit('p_open')
  assert.equal(container.querySelector('textarea'), null)
  assert.equal(container.querySelectorAll('.cm-editor').length, 1, 'exactly one CM editor is active')
  assert.equal(active.editor.view.state.doc.toString(), 'Open child')
  assert.equal(active.attachment.session.adapter, 'codemirror6')
  assert.equal(active.attachment.session.docId, 'p_open')
  assert.ok(Object.keys(active.editor.doc.anchors).includes('n_open'), 'draft anchors are seeded from the existing nodes')

  await setEditorText(active.editor, 'Edited child')
  await pressKeys(active.attachment.session, [['e', 'KeyE']])

  // Open a second post: switches the one editor and keeps the first tab's draft.
  await act(async () => { click(button(actions('p_grand'), 'Open')) })
  active = await waitForEdit('p_grand')
  assert.equal(tabs().length, 2)
  assert.deepEqual(tabs().map((tab) => tab.getAttribute('aria-selected')), ['false', 'true'])
  assert.equal(container.querySelectorAll('.stet-composer').length, 1)
  assert.equal(container.querySelectorAll('.cm-editor').length, 1)
  assert.equal(editComposer('p_open'), null)
  assert.equal(active.editor.view.state.doc.toString(), 'Grandchild stays visible')

  // Switching back restores the unsaved per-document draft.
  await act(async () => { click(tabs()[0]) })
  active = await waitForEdit('p_open')
  assert.equal(active.editor.view.state.doc.toString(), 'Edited child')
  assert.equal(tabs()[0].getAttribute('aria-selected'), 'true')
  assert.equal(tabs()[1].getAttribute('aria-selected'), 'false')

  // Save: updatePost receives the frozen base, the editor text and node projections.
  const callsBeforeSave = host.calls.length
  await act(async () => { click(button(editComposer('p_open'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBeforeSave).some((row) => row.method === 'updatePost'))
  await flush(30)
  const saveCalls = host.calls.slice(callsBeforeSave)
  const saveIndex = saveCalls.findIndex((row) => row.method === 'updatePost')
  const pulseIndex = saveCalls.findIndex((row) => row.method === 'ingestPulse')
  assert.ok(pulseIndex >= 0 && pulseIndex < saveIndex, 'pulse batches drain before updatePost')
  const update = saveCalls[saveIndex].params
  assert.equal(update.post_id, 'p_open')
  assert.equal(update.base_tx_id, 3, 'the base tx captured when the tab was first opened')
  assert.equal(update.text, 'Edited child')
  assert.deepEqual(update.nodes, [
    { node_id: 'n_open', ordinal: 0, kind: 'paragraph', text: 'Edited child', attribution_json: '[{"source":"human"}]' },
  ])
  const savedTx = host.state.posts.find((post) => post.post_id === 'p_open').tx_id
  assert.notEqual(savedTx, 3)

  // After success the tab and composer stay usable, and the refreshed state shows the new body.
  await waitFor(() => article('p_open').querySelector('.stet-postBody')?.textContent.includes('Edited child'))
  assert.equal(tabs().length, 2)
  assert.equal(tabs()[0].getAttribute('aria-selected'), 'true', 'the tab remains selected after Save')
  assert.ok(editComposer('p_open')?.querySelector('.cm-editor'), 'the editor remains mounted after Save')
  assert.equal(active.editor.view.state.doc.toString(), 'Edited child')
  assert.equal(container.querySelector('.stet-composerError'), null)
  assert.ok(button(editComposer('p_open'), 'Save'), 'the Save label is used for an existing post')

  // Saving again uses the returned tx id as its new base.
  const callsBeforeSecondSave = host.calls.length
  await act(async () => { click(button(editComposer('p_open'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBeforeSecondSave).some((row) => row.method === 'updatePost'))
  const secondUpdate = host.calls.slice(callsBeforeSecondSave).find((row) => row.method === 'updatePost')
  assert.equal(secondUpdate.params.base_tx_id, savedTx)

  // Opening a reply clears the active document focus but leaves the tabs open.
  await act(async () => { click(button(actions('p_root'), 'Reply')) })
  assert.ok(container.querySelector('[data-stet-composer="p_root"]'))
  assert.equal(container.querySelector('[data-stet-composer^="edit:"]'), null)
  assert.equal(tabs().every((tab) => tab.getAttribute('aria-selected') === 'false'), true)

  // Clicking a tab clears the reply composer and brings the edit composer back.
  await act(async () => { click(tabs()[0]) })
  active = await waitForEdit('p_open')
  assert.equal(container.querySelector('[data-stet-composer="p_root"]'), null)
  assert.equal(tabs()[0].getAttribute('aria-selected'), 'true')
  assert.equal(active.editor.view.state.doc.toString(), 'Edited child')

  // New thread also clears the active document focus (the tabs stay).
  await act(async () => { click(button(container, 'New thread')) })
  assert.ok(container.querySelector('[data-stet-composer="new-thread"]'))
  assert.equal(container.querySelector('[data-stet-composer^="edit:"]'), null)
  assert.equal(tabs().every((tab) => tab.getAttribute('aria-selected') === 'false'), true)
  await act(async () => { click(tabs()[0]) })
  await waitForEdit('p_open')

  // Closing the active tab unmounts the editor and discards its draft; the other tab stays.
  await act(async () => { click(tabs()[0].parentElement.querySelector('.stet-docTabClose')) })
  assert.equal(tabs().length, 1)
  assert.equal(container.querySelector('.cm-editor'), null)
  assert.equal(container.querySelector('[data-stet-composer]'), null)
  assert.ok(button(actions('p_open'), 'Open'))

  // Re-opening starts from the saved text, not from the discarded draft.
  await act(async () => { click(button(actions('p_open'), 'Open')) })
  active = await waitForEdit('p_open')
  assert.equal(active.editor.view.state.doc.toString(), 'Edited child')

  // Reader Mode hides the dock and unmounts the composer; exiting restores both with the draft.
  await act(async () => { click(button(container, 'Reader mode')) })
  assert.equal(container.querySelector('.stet-docDock'), null)
  assert.equal(container.querySelector('.stet-composer'), null)
  assert.equal(container.querySelector('.cm-editor'), null)
  await act(async () => { click(button(container, 'Reader mode')) })
  active = await waitForEdit('p_open')
  assert.equal(tabs().length, 2)
  assert.equal(active.editor.view.state.doc.toString(), 'Edited child')

  // Closing an inactive tab leaves the active editor alone; the last close removes the dock.
  await act(async () => { click(tabs()[0].parentElement.querySelector('.stet-docTabClose')) })
  assert.equal(tabs().length, 1)
  assert.equal(tabs()[0].getAttribute('aria-selected'), 'true')
  assert.ok(editComposer('p_open')?.querySelector('.cm-editor'))
  await act(async () => { click(tabs()[0].parentElement.querySelector('.stet-docTabClose')) })
  assert.equal(container.querySelector('.stet-docDock'), null)
  assert.equal(container.querySelector('.stet-composer'), null)
  assert.equal(container.querySelector('.cm-editor'), null)
})

test('stale_base keeps the editor and draft, does not overwrite, and reopening the tab recovers', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { host, container, flush, waitFor, waitForComposer, click, button, setEditorText } = app
  const article = (id) => container.querySelector('li[data-post-id="' + id + '"] > article')
  const actions = (id) => article(id).querySelector(':scope > .stet-actions')

  await act(async () => { click(button(actions('p_open'), 'Open')) })
  const active = await waitForComposer()
  await setEditorText(active.editor, 'Local draft that must survive')
  assert.equal(active.editor.view.state.doc.toString(), 'Local draft that must survive')

  // Simulate an edit from elsewhere: the post moves to another revision and text.
  const stored = host.state.posts.find((post) => post.post_id === 'p_open')
  stored.tx_id = stored.tx_id + 100
  stored.nodes[0].text = 'Changed elsewhere'
  const externalTx = stored.tx_id

  const callsBefore = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="edit:p_open"]'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBefore).some((row) => row.method === 'updatePost'))
  await flush(30)

  const attempt = host.calls.slice(callsBefore).find((row) => row.method === 'updatePost')
  assert.equal(attempt.params.base_tx_id, 3, 'the frozen base is sent, not the live tx_id')
  const alert = container.querySelector('.stet-composerError')
  assert.ok(alert, 'a visible error is shown')
  assert.match(alert.textContent, /changed elsewhere/i)
  assert.match(alert.textContent, /not saved/i)
  assert.equal(active.editor.view.state.doc.toString(), 'Local draft that must survive', 'the draft is kept on stale_base')
  assert.ok(container.querySelector('[data-stet-composer="edit:p_open"] .cm-editor'), 'the editor stays mounted')
  assert.equal(host.state.posts.find((post) => post.post_id === 'p_open').nodes[0].text, 'Changed elsewhere', 'no silent overwrite')
  assert.equal(attempt.params.text, 'Local draft that must survive')

  // Refresh, close and reopen the tab: it captures the new base and loads the latest text.
  await act(async () => { click(button(container, 'Refresh')) })
  await flush(30)
  await act(async () => { click(container.querySelector('[role="tab"]').parentElement.querySelector('.stet-docTabClose')) })
  assert.equal(container.querySelector('.stet-docDock'), null)
  await act(async () => { click(button(actions('p_open'), 'Open')) })
  const reopened = await waitForComposer()
  assert.equal(reopened.editor.view.state.doc.toString(), 'Changed elsewhere', 'the reopened tab loads the latest snapshot')
  assert.equal(container.querySelector('.stet-composerError'), null)

  const callsBeforeRetry = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="edit:p_open"]'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBeforeRetry).some((row) => row.method === 'updatePost'))
  await flush(20)
  const retry = host.calls.slice(callsBeforeRetry).find((row) => row.method === 'updatePost')
  assert.equal(retry.params.base_tx_id, externalTx)
  assert.equal(retry.params.text, 'Changed elsewhere')
  assert.equal(container.querySelector('.stet-composerError'), null, 'the reopened tab saves cleanly')
})

test('Inject document inserts selected snapshots at the cursor in one undoable transaction without creating a post', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { dom, host, container, flush, waitForComposer, plugin, click, button } = app
  const article = (id) => container.querySelector('li[data-post-id="' + id + '"] > article')
  const actions = (id) => article(id).querySelector(':scope > .stet-actions')

  // An empty post is a candidate-suppression case as well as the pruned post and the current one.
  host.state.posts.push({
    post_id: 'p_empty', parent_post_id: null, visibility: 'open', vault_only: false,
    created_at: 4000, author_pubkey: 'a'.repeat(64), tx_id: 9, nodes: [],
  })
  await act(async () => { click(button(container, 'Refresh')) })
  await flush(30)

  await act(async () => { click(button(actions('p_root'), 'Open')) })
  const active = await waitForComposer()
  const view = active.editor.view
  assert.equal(view.state.doc.toString(), 'Root **body**')

  // Put the cursor in the middle of the document.
  await act(async () => { view.dispatch({ selection: { anchor: 4 } }) })
  const before = view.state.doc.toString()
  const transactionMark = active.transactions.length

  await act(async () => { click(button(container.querySelector('[data-stet-composer="edit:p_root"]'), 'Inject document')) })
  const labels = [...container.querySelectorAll('.stet-injectChoice')].map((node) => node.textContent.trim())
  assert.ok(labels.some((label) => label.includes('Open child')))
  assert.ok(labels.some((label) => label.includes('Grandchild stays visible')))
  assert.ok(!labels.some((label) => label.includes('Root body')), 'the current document is excluded')
  assert.ok(!labels.some((label) => label.includes('Hidden pruned body')), 'the pruned document is excluded')
  assert.ok(!labels.some((label) => label.includes('Untitled')), 'the empty document is excluded')
  assert.equal(labels.length, 2)

  const checkboxes = [...container.querySelectorAll('.stet-injectChoice input[type="checkbox"]')]
  await act(async () => { checkboxes[0].click(); checkboxes[1].click() })
  await act(async () => { click(button(container.querySelector('.stet-injectPanel'), 'Insert')) })

  const inserted = 'Open child\n\nGrandchild stays visible'
  assert.equal(view.state.doc.toString(), before.slice(0, 4) + inserted + before.slice(4))
  assert.equal(view.state.selection.main.anchor, 4 + inserted.length, 'the cursor lands after the inserted text')
  assert.equal(container.querySelector('.stet-injectPanel'), null)
  assert.equal(container.querySelector('.stet-injectChoice'), null)

  // Exactly one transaction for the whole injection, marked as a paste.
  const newTransactions = active.transactions.slice(transactionMark)
  assert.equal(newTransactions.length, 1, 'the injection is one CodeMirror transaction')
  assert.equal(newTransactions[0].paste, true)
  assert.equal(newTransactions[0].docChanged, true)

  // The normal update listener updated the draft state (visible after a tab round trip).
  await act(async () => { view.dispatch({ selection: { anchor: 9 } }) })
  const tab = container.querySelector('[role="tab"]')
  await act(async () => { click(button(actions('p_open'), 'Open')) })
  await flush(20)
  await act(async () => { click(tab) })
  await flush(30)
  const restored = plugin.__test.getActiveComposer().editor.view.state.doc.toString()
  assert.equal(restored, before.slice(0, 4) + inserted + before.slice(4), 'the draft was updated from the normal update listener')

  // No document was created or updated by the injection.
  assert.equal(host.calls.filter((row) => row.method === 'createPost' || row.method === 'updatePost').length, 0)

  // One undo (Ctrl+z; jsdom is not a Mac) removes the whole injection.
  await act(async () => {
    active.editor.view.contentDOM.dispatchEvent(new dom.window.KeyboardEvent('keydown', {
      key: 'z', code: 'KeyZ', keyCode: 90, which: 90, ctrlKey: true, bubbles: true, cancelable: true,
    }))
  })
  assert.equal(active.editor.view.state.doc.toString(), before, 'one undo removes the whole injection')
})

test('Inject document reports that there are no other documents', async (t) => {
  const state = {
    author_pubkey: 'a'.repeat(64),
    posts: [{
      post_id: 'p_solo', parent_post_id: null, visibility: 'open', vault_only: false,
      created_at: 1000, author_pubkey: 'a'.repeat(64), tx_id: 1,
      nodes: [{ node_id: 'n_solo', ordinal: 0, kind: 'paragraph', text: 'Alone here' }],
    }],
    edges: [],
    bursts: [],
  }
  const app = await createApp({ state })
  t.after(() => app.cleanup())
  const { container, waitForComposer, click, button } = app
  const soloArticle = container.querySelector('li[data-post-id="p_solo"] > article')
  await act(async () => { click(button(soloArticle.querySelector(':scope > .stet-actions'), 'Open')) })
  await waitForComposer()
  const composer = container.querySelector('[data-stet-composer="edit:p_solo"]')
  await act(async () => { click(button(composer, 'Inject document')) })
  const panel = container.querySelector('.stet-injectPanel')
  assert.ok(panel)
  assert.match(panel.textContent, /No other documents to inject\./)
  assert.equal(panel.querySelectorAll('input[type="checkbox"]').length, 0)
})


test('an existing post can be saved with empty text (clearing)', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { host, container, flush, waitFor, waitForComposer, click, button, setEditorText } = app
  const article = (id) => container.querySelector('li[data-post-id="' + id + '"] > article')
  const actions = (id) => article(id).querySelector(':scope > .stet-actions')

  await act(async () => { click(button(actions('p_open'), 'Open')) })
  const active = await waitForComposer()
  await setEditorText(active.editor, '')

  const callsBeforeSave = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="edit:p_open"]'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBeforeSave).some((row) => row.method === 'updatePost'))
  const update = host.calls.slice(callsBeforeSave).find((row) => row.method === 'updatePost')
  assert.equal(update.params.text, '')
  assert.deepEqual(update.params.nodes, [], 'an empty document clears the node projection')
  await flush(30)
  await waitFor(() => article('p_open').querySelector('.stet-emptyBody') !== null)
  assert.ok(container.querySelector('[data-stet-composer="edit:p_open"] .cm-editor'), 'the editor stays usable after clearing')
  assert.equal(container.querySelector('.stet-composerError'), null)
})


test('Save keeps existing node metadata and detects a heading for a fresh block', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { host, container, waitFor, waitForComposer, click, button, setEditorText } = app
  const article = (id) => container.querySelector('li[data-post-id="' + id + '"] > article')
  const actions = (id) => article(id).querySelector(':scope > .stet-actions')

  await act(async () => { click(button(actions('p_open'), 'Open')) })
  const active = await waitForComposer()
  await setEditorText(active.editor, 'Open child\n\n# New heading')

  const callsBefore = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="edit:p_open"]'), 'Save')) })
  await waitFor(() => host.calls.slice(callsBefore).some((row) => row.method === 'updatePost'))
  const nodes = host.calls.slice(callsBefore).find((row) => row.method === 'updatePost').params.nodes

  assert.equal(nodes.length, 2)
  assert.equal(nodes[0].node_id, 'n_open')
  assert.equal(nodes[0].ordinal, 0)
  assert.equal(nodes[0].kind, 'paragraph')
  assert.equal(nodes[0].text, 'Open child')
  assert.equal(nodes[0].attribution_json, '[{"source":"human"}]', 'existing attribution metadata is carried forward')
  assert.notEqual(nodes[1].node_id, 'n_open')
  assert.equal(nodes[1].ordinal, 1)
  assert.equal(nodes[1].kind, 'heading', 'a fresh block beginning with # is a heading')
  assert.equal(nodes[1].text, '# New heading')
  assert.equal(nodes[1].attribution_json, '[]')
})

test('margin cards render and Accept, Modify and Dismiss call the host and refresh state', async (t) => {
  const state = initialState()
  state.cards = [
    {
      card_id: 'mc_accept', post_id: 'p_root', target_node_id: 'n_root',
      recipe: 'cut_check', kind: 'inline_edit', body: 'Bring this phrase back.',
      diff: { from: 'Root **body**', to: 'Root body restored' },
      rationale: 'The cut removed a useful contrast.', status: 'proposed', created_at: 1000,
    },
    {
      card_id: 'mc_modify', post_id: 'p_open', target_node_id: 'n_open',
      recipe: 'undo_fork', kind: 'inline_edit', body: 'Make this yours.',
      diff: { from: 'Open child', to: 'Open child, proposed' },
      rationale: 'A less clipped phrasing.', status: 'proposed', created_at: 1000,
    },
    {
      card_id: 'mc_comment', post_id: 'p_grand', target_node_id: 'n_grand',
      recipe: 'stall_bridge', kind: 'comment', body: 'A margin comment.',
      rationale: 'An observation, not a change.', status: 'proposed', created_at: 1000,
    },
  ]
  const app = await createApp({ state })
  t.after(() => app.cleanup())
  const { container, click, button, waitFor, host, dom } = app
  const byId = (id) => container.querySelector('[data-stet-card-id="' + id + '"]')
  const callsOf = (method, id) => host.calls.filter((row) =>
    row.method === method && row.params.card_id === id)

  assert.equal(container.querySelectorAll('[data-stet-card-id]').length, 3)
  assert.match(byId('mc_accept').textContent, /The cut removed a useful contrast/)

  await act(async () => { click(button(byId('mc_accept'), 'Accept')) })
  await waitFor(() => callsOf('acceptMarginCard', 'mc_accept').length === 1)
  await waitFor(() => byId('mc_accept') === null)
  assert.deepEqual(callsOf('acceptMarginCard', 'mc_accept')[0].params, { card_id: 'mc_accept' })
  assert.equal(host.state.posts.find((post) => post.post_id === 'p_root').nodes[0].text, 'Root body restored')
  assert.equal(host.state.cards.find((card) => card.card_id === 'mc_accept').status, 'accepted')

  const modifyCard = byId('mc_modify')
  await act(async () => { click(button(modifyCard, 'Modify')) })
  const textarea = modifyCard.querySelector('textarea')
  assert.ok(textarea, 'Modify opens a textarea')
  await act(async () => {
    textarea.value = 'Open child, revised by a person'
    textarea.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
  })
  await act(async () => { click(button(modifyCard, 'Apply modification')) })
  await waitFor(() => callsOf('acceptMarginCard', 'mc_modify').length === 1)
  await waitFor(() => byId('mc_modify') === null)
  assert.deepEqual(callsOf('acceptMarginCard', 'mc_modify')[0].params, {
    card_id: 'mc_modify', text: 'Open child, revised by a person',
  })
  assert.equal(host.state.cards.find((card) => card.card_id === 'mc_modify').status, 'modified')
  assert.equal(host.state.posts.find((post) => post.post_id === 'p_open').nodes[0].text,
    'Open child, revised by a person')

  const comment = byId('mc_comment')
  assert.equal(button(comment, 'Accept'), undefined, 'a comment card has no text apply action')
  assert.equal(button(comment, 'Modify'), undefined)
  await act(async () => { click(button(comment, 'Dismiss')) })
  await waitFor(() => callsOf('dismissMarginCard', 'mc_comment').length === 1)
  await waitFor(() => byId('mc_comment') === null)
  assert.deepEqual(callsOf('dismissMarginCard', 'mc_comment')[0].params, { card_id: 'mc_comment' })
  assert.equal(host.state.cards.find((card) => card.card_id === 'mc_comment').status, 'dismissed')
  assert.equal(container.querySelectorAll('[data-stet-card-id]').length, 0)
})

test('Reanalyze my voice calls the manual host method and reports the scope count', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, click, button, waitFor, host } = app
  const control = button(container, 'Reanalyze my voice')
  assert.ok(control, 'the manual reanalysis control is present')
  await act(async () => { click(control) })
  await waitFor(() => host.calls.some((row) => row.method === 'reanalyzeTaste'))
  const call = host.calls.find((row) => row.method === 'reanalyzeTaste')
  assert.deepEqual(call.params, { manual: true })
  await waitFor(() => /Voice rechecked across 3 scopes/.test(container.textContent))
})

test('the Active Mode selector changes the host profile and refreshes state', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, host, waitFor, dom } = app
  const select = () => container.querySelector('select[aria-label="Active Mode profile"]')
  assert.ok(select(), 'the Active Mode selector is present')
  assert.equal(select().value, 'summoned')
  await act(async () => {
    select().value = 'revising'
    select().dispatchEvent(new dom.window.Event('change', { bubbles: true }))
  })
  await waitFor(() => host.calls.some((row) => row.method === 'setActiveProfile'))
  assert.deepEqual(host.calls.find((row) => row.method === 'setActiveProfile').params,
    { profile: 'revising' })
  await waitFor(() => select().value === 'revising')
  assert.equal(host.state.active_profile, 'revising')
  await waitFor(() => /Active Mode: Revising/.test(container.textContent))
})

test('New essay creates a vault post and autosaves the document without a file path', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { container, click, button, waitFor, host, plugin, setEditorText, pressKeys } = app

  await act(async () => { click(button(container, 'New essay')) })
  await waitFor(() => host.state.posts.some((post) =>
    post.nodes.some((node) => node.text.startsWith('# Untitled essay'))))
  const essay = host.state.posts.find((post) =>
    post.nodes.some((node) => node.text.startsWith('# Untitled essay')))
  const composer = () => container.querySelector('[data-stet-composer="edit:' + essay.post_id + '"]')
  await waitFor(() => composer() && composer().querySelector('.cm-editor'))
  assert.equal(composer().getAttribute('data-stet-autosave-ms'), '1200')
  assert.ok(container.querySelector('.stet-docDock'), 'the essay opens in a vault document tab')
  const active = plugin.__test.getActiveComposer()
  await setEditorText(active.editor, 'An essay opening written without choosing a filename.')
  await pressKeys(active.attachment.session, [['a', 'KeyA']])

  await waitFor(() => host.calls.some((row) =>
    row.method === 'updatePost' && row.params.post_id === essay.post_id), 5000)
  const update = host.calls.find((row) =>
    row.method === 'updatePost' && row.params.post_id === essay.post_id)
  assert.equal(update.params.text, 'An essay opening written without choosing a filename.')
  assert.equal(host.state.posts.find((post) => post.post_id === essay.post_id).nodes[0].text,
    'An essay opening written without choosing a filename.')
})

/** A state holding one ordinary thread plus an imported DSH prompt/response pair on board `dsh`. */
function stateWithDshPosts() {
  const state = initialState()
  state.posts.push(
    {
      post_id: 'p_dsh_q', parent_post_id: null, visibility: 'canon', vault_only: false, board: 'dsh',
      role: 'dsh_prompt', created_at: 4000, author_pubkey: 'a'.repeat(64), tx_id: 5,
      source_ref: 'dsh:v1:sess_1:t0:prompt', source_meta_json: '{}',
      nodes: [{ node_id: 'n_dsh_q', ordinal: 0, kind: 'paragraph', text: 'DSH prompt text: what is grace?' }],
    },
    {
      post_id: 'p_dsh_a', parent_post_id: null, visibility: 'canon', vault_only: false, board: 'dsh',
      role: 'dsh_response', created_at: 4500, author_pubkey: 'b'.repeat(64), tx_id: 6,
      source_ref: 'dsh:v1:sess_1:t0:response', source_meta_json: '{}',
      nodes: [
        { node_id: 'n_dsh_a1', ordinal: 0, kind: 'paragraph', text: 'DSH response text: grace is unearned.' },
        { node_id: 'n_dsh_a2', ordinal: 1, kind: 'paragraph', text: 'It precedes merit.' },
      ],
    },
  )
  state.edges.push(
    {
      edge_id: 'e_dsh_next', source_post_id: 'p_dsh_q', target_post_id: 'p_dsh_a', edge_type: 'next', status: 'canon', rationale: '',
      votes: { up: 0, down: 0, score: 0, mine: 0 }, walks: { out: 0, in: 0, total: 0 },
    },
    {
      edge_id: 'e_dsh_answers', source_post_id: 'p_dsh_a', target_post_id: 'p_dsh_q', edge_type: 'answers', status: 'canon', rationale: '',
      votes: { up: 0, down: 0, score: 0, mine: 0 }, walks: { out: 0, in: 0, total: 0 },
    },
  )
  return state
}

test('DSH board posts never render in the main thread, while the lenses still see them', async (t) => {
  const app = await createApp({ state: stateWithDshPosts() })
  t.after(() => app.cleanup())
  const { container, click, button, flush } = app

  const thread = container.querySelector('.stet-thread')
  assert.ok(thread, 'the thread is the initial view')
  assert.match(thread.textContent, /Grandchild stays visible/, 'ordinary posts render as before')
  assert.doesNotMatch(thread.textContent, /DSH prompt text/, 'the imported prompt is not in the main stream')
  assert.doesNotMatch(thread.textContent, /DSH response text/, 'the imported response is not in the main stream')
  assert.doesNotMatch(thread.textContent, /It precedes merit/)
  assert.equal(thread.querySelector('[data-post-id="p_dsh_q"]'), null)
  assert.equal(thread.querySelector('[data-post-id="p_dsh_a"]'), null)
  assert.equal(thread.querySelectorAll('.stet-postItem').length, 4, 'only the four ordinary posts are in the thread')

  // The host still delivered every post; the isolation is purely a thread-view rule, so the
  // Arrows lens (unchanged lens data) still lists the DSH structural arrows.
  assert.equal(app.host.state.posts.length, 6)
  await act(async () => { click(button(container, 'Arrows')) })
  await flush()
  const lens = container.querySelector('[data-stet-arrows-lens]')
  assert.ok(lens)
  assert.match(lens.textContent, /DSH prompt text/, 'the lens resolves the DSH posts from the unfiltered list')
  assert.match(lens.textContent, /DSH response text/)
  assert.ok(lens.querySelector('[data-edge-id="e_dsh_answers"]'), 'the answers arrow is listed')
  assert.ok(lens.querySelector('[data-edge-id="e_dsh_next"]'), 'the next arrow is listed')

  await act(async () => { click(button(container, 'Thread')) })
  await flush()
  assert.ok(container.querySelector('.stet-thread'))
  assert.doesNotMatch(container.querySelector('.stet-thread').textContent, /DSH/)
})

test('a vault holding only DSH posts shows the empty thread, not the imports', async (t) => {
  const state = stateWithDshPosts()
  state.posts = state.posts.filter((post) => post.board === 'dsh')
  state.edges = state.edges.filter((edge) => edge.edge_id.startsWith('e_dsh_'))
  const app = await createApp({ state })
  t.after(() => app.cleanup())
  const { container } = app

  assert.equal(container.querySelector('.stet-thread'), null, 'no thread is rendered')
  assert.match(container.textContent, /No posts yet/)
  assert.doesNotMatch(container.textContent, /DSH/)
})
