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
        created_at: 1000, author_pubkey: 'a'.repeat(64),
        nodes: [{ node_id: 'n_root', ordinal: 0, kind: 'paragraph', text: 'Root **body**' }],
      },
      {
        post_id: 'p_child', parent_post_id: 'p_root', visibility: 'pruned', vault_only: false,
        created_at: 2000, author_pubkey: 'a'.repeat(64),
        nodes: [{ node_id: 'n_child', ordinal: 0, kind: 'paragraph', text: 'Hidden pruned body' }],
      },
      {
        post_id: 'p_open', parent_post_id: 'p_root', visibility: 'open', vault_only: true,
        created_at: 2500, author_pubkey: 'b'.repeat(8),
        nodes: [{ node_id: 'n_open', ordinal: 0, kind: 'paragraph', text: 'Open child' }],
      },
      {
        post_id: 'p_grand', parent_post_id: 'p_child', visibility: 'open', vault_only: false,
        created_at: 3000, author_pubkey: 'a'.repeat(64),
        nodes: [{ node_id: 'n_grand', ordinal: 0, kind: 'paragraph', text: 'Grandchild stays visible' }],
      },
    ],
    edges: [
      { edge_id: 'e1', source_post_id: 'p_root', target_post_id: 'p_open', edge_type: 'supports', status: 'canon', rationale: 'because' },
      { edge_id: 'e2', source_post_id: 'p_open', target_post_id: 'p_grand', edge_type: 'echoes', status: 'proposed' },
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
    state: initialState(),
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
        nodes: params.text ? [{ node_id: nodeId, ordinal: 0, kind: 'paragraph', text: params.text }] : [],
      })
      return { post_id: id, tx_id: host.nextId }
    },
    cueTurn(params) {
      const id = 'p_cue' + host.nextId
      host.nextId += 1
      host.state.posts.push({
        post_id: id, parent_post_id: params.post_id, visibility: 'open', vault_only: false,
        created_at: 10000 + host.state.posts.length, author_pubkey: 'a'.repeat(64), nodes: [],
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
        text: async () => JSON.stringify({ ok: false, error: { code: 'test', message: String(error.message) } }),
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
