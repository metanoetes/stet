// Interactive smoke tests for the WP3 browser client.
//
// They mount the real `window.__ModuleLoader__` bundle into a jsdom document with a mocked
// `POST /api/stet` host and drive the actual controls: tree rendering, the single composer,
// interval pulse batches, createPost, cueTurn, prunePost, Reader Mode and the load-error state.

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

/**
 * @param {{ failState?: boolean }} [options]
 */
async function createApp(options = {}) {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'http://127.0.0.1:3080/' })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.HTMLElement = dom.window.HTMLElement
  globalThis.Node = dom.window.Node
  globalThis.Event = dom.window.Event
  globalThis.KeyboardEvent = dom.window.KeyboardEvent
  globalThis.MouseEvent = dom.window.MouseEvent
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  // React DOM decides at module-load time whether a DOM exists. Load it only after the jsdom
  // window is installed, otherwise it falls back to its legacy attachEvent input polyfill.
  const { createRoot } = require('react-dom/client')

  const host = {
    calls: [],
    pulses: [],
    nextId: 1,
    failState: options.failState === true,
    state: initialState(),
  }
  host.methods = {
    state: () => JSON.parse(JSON.stringify(host.state)),
    createPost(params) {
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
  }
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
  const click = (node) => {
    assert.ok(node, 'expected a button to click')
    node.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }
  const button = (scope, label) => [...scope.querySelectorAll('button')].find((node) => node.textContent.trim() === label)
  const type = async (textarea, value, keys) => {
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, 'value').set
      setter.call(textarea, value)
      textarea.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
      for (const [key, code] of keys) {
        textarea.dispatchEvent(new dom.window.KeyboardEvent('keydown', { key, code, bubbles: true, cancelable: true }))
        textarea.dispatchEvent(new dom.window.KeyboardEvent('keyup', { key, code, bubbles: true, cancelable: true }))
      }
    })
  }
  const cleanup = async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  }

  return { dom, host, container, root, click, button, type, flush, cleanup }
}

test('thread renders, captures a reply pulse batch, posts, cues, prunes and switches Reader Mode', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  const { dom, host, container, flush, click, button, type } = app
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

  // --- reply composer: one active composer, focused -----------------------------------------
  await act(async () => { click(button(rootArticle, 'Reply')) })
  const composer = container.querySelector('[data-stet-composer="p_root"]')
  assert.ok(composer, 'reply composer opened under the post')
  const textarea = composer.querySelector('textarea')
  assert.equal(dom.window.document.activeElement, textarea, 'the composer takes focus')

  await type(textarea, 'A reply', [['a', 'KeyA'], ['b', 'KeyB']])
  await flush(1150)

  assert.equal(host.pulses.length, 1, 'the interval sent one canonical pulse batch')
  const batch = host.pulses[0].batch
  assert.equal(batch.schema, 'stet.pulse.batch.v1')
  assert.equal(batch.session_id.length, 32)
  assert.match(batch.session_id, /^[0-9a-f]{32}$/)
  assert.equal(batch.batch_seq, 1)
  assert.equal(batch.adapter, 'dsh-slot')
  assert.equal(batch.close_reason, 'interval')
  assert.equal(batch.doc_id, 'p_root')
  assert.deepEqual(batch.dropped, [])
  assert.ok(Number.isFinite(batch.flushed_at_hw_us))
  assert.deepEqual(batch.events.map((event) => event.seq), [1, 2, 3, 4])
  assert.ok(batch.events.every((event) => event.node_id === 'n_root' && event.doc_id === 'p_root'))
  assert.equal(batch.events[0].kind, 'keydown')
  assert.equal(batch.events[0].payload.typing_key, true)
  assert.equal(batch.events[0].payload.repeat, false)
  assert.equal(batch.events[0].payload.flight_us, null)
  assert.equal(batch.events[0].payload.rollover, false)
  assert.equal(batch.events[0].payload.modifiers.shift, false)
  assert.equal(batch.events[0].payload.clock_source, 'event_timeStamp')
  assert.equal(batch.events[1].kind, 'keyup')
  assert.equal(typeof batch.events[1].payload.dwell_us, 'number')
  assert.ok(batch.events[1].payload.dwell_us >= 0)

  await flush(10)
  assert.match(text(), /3 bursts/)
  assert.match(text(), /last pause/, 'the state refresh after a pulse batch shows the new burst')
  assert.equal(container.querySelector('.stet-pulseStat').textContent.includes('1 batch sent'), true)
  assert.ok(container.querySelector('[data-stet-composer="p_root"] textarea'), 'the composer survives the refresh')

  // --- post: createPost is called with the composer parent and text --------------------------
  const callsBeforePost = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="p_root"]'), 'Post')) })
  await flush(20)
  const postCalls = host.calls.slice(callsBeforePost)
  const createCall = postCalls.find((row) => row.method === 'createPost')
  assert.deepEqual(createCall.params, { parent_post_id: 'p_root', text: 'A reply' })
  assert.equal(container.querySelector('[data-stet-composer]'), null, 'the composer closes after posting')
  assert.match(text(), /A reply/)
  assert.ok(container.querySelector('li[data-post-id="p_root"] article li[data-post-id^="p_new"]'))

  // --- only one composer at a time -----------------------------------------------------------
  await act(async () => {
    click(button(container.querySelector('li[data-post-id="p_open"] > article'), 'Reply'))
    click(button(container.querySelector('li[data-post-id="p_grand"] > article'), 'Reply'))
  })
  assert.equal(container.querySelectorAll('[data-stet-composer]').length, 1)
  assert.equal(container.querySelectorAll('textarea').length, 1)
  assert.ok(container.querySelector('[data-stet-composer="p_grand"]'))
  await act(async () => { click(button(container.querySelector('[data-stet-composer]'), 'Cancel')) })
  assert.equal(container.querySelector('[data-stet-composer]'), null)

  // --- new thread: buffer pulse until the post exists, then bind + ingest -------------------
  await act(async () => { click(button(container, 'New thread')) })
  const rootComposer = container.querySelector('[data-stet-composer="new-thread"]')
  assert.ok(rootComposer)
  await type(rootComposer.querySelector('textarea'), 'hi', [['h', 'KeyH'], ['i', 'KeyI']])
  const beforeNewThreadPulse = host.calls.length
  await flush(1150)
  assert.equal(
    host.calls.slice(beforeNewThreadPulse).filter((row) => row.method === 'ingestPulse').length,
    0,
    'a new-root composer cannot ingest against a post that does not exist yet',
  )

  const callsBeforeRootPost = host.calls.length
  await act(async () => { click(button(container.querySelector('[data-stet-composer="new-thread"]'), 'Post')) })
  await flush(20)
  const rootPostCalls = host.calls.slice(callsBeforeRootPost).map((row) => row.method)
  assert.deepEqual(rootPostCalls.slice(0, 4), ['createPost', 'state', 'ingestPulse', 'state'])
  const rootCreate = host.calls.slice(callsBeforeRootPost).find((row) => row.method === 'createPost')
  assert.deepEqual(rootCreate.params, { parent_post_id: null, text: 'hi' })
  const lastPulse = host.pulses[host.pulses.length - 1]
  assert.equal(lastPulse.post_id, lastPulse.batch.doc_id)
  assert.match(lastPulse.batch.doc_id, /^p_new/)
  assert.equal(lastPulse.batch.events.length, 4)
  assert.ok(lastPulse.batch.events.every((event) => event.doc_id === lastPulse.batch.doc_id))
  assert.ok(lastPulse.batch.events.every((event) => /^n_new/.test(event.node_id)), 'first node of the created root anchors the batch')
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
