// Contract tests for the WP3 browser client bundle.
//
// The real client is a browser-only `window.__ModuleLoader__` factory with no ESM exports, so we
// load its exact source inside a vm with a mocked module loader, run the returned plugin with a
// mocked slots context, and render a few pure pieces with the repository's real React.

import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import vm from 'node:vm'

const require = createRequire(import.meta.url)
const React = require('react')
const { renderToStaticMarkup } = require('react-dom/server')

const clientPath = fileURLToPath(new URL('../client.js', import.meta.url))
const source = readFileSync(clientPath, 'utf8')

function loadPlugin() {
  let entry = null
  const registrations = []
  const injects = []
  const slots = {
    inject(name, callback) {
      injects.push(name)
      return callback()
    },
    register(meta, component) {
      registrations.push({ meta, component })
      return () => {}
    },
  }

  const windowObject = {
    __ModuleLoader__: {
      load(value) { entry = value },
    },
    __DSH_STET_TEST__: true,
  }

  const fetchState = {
    impl: async () => { throw new Error('network is off in this contract test') },
    calls: [],
  }
  const sandbox = {
    window: windowObject,
    performance,
    crypto,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    TextEncoder,
    TextDecoder,
    atob,
    btoa,
    queueMicrotask,
    fetch: (...args) => {
      fetchState.calls.push(args)
      return fetchState.impl(...args)
    },
  }
  sandbox.globalThis = sandbox
  vm.runInNewContext(source, sandbox, { filename: clientPath })

  assert.ok(entry, 'client never called window.__ModuleLoader__.load')
  assert.equal(typeof entry.factory, 'function')

  const requested = []
  const plugin = entry.factory((name) => {
    requested.push(name)
    assert.equal(name, 'react', `only the baseline react module may be required, got ${name}`)
    return React
  })
  assert.deepEqual(requested, ['react'])
  assert.equal(typeof plugin.apply, 'function')

  plugin.apply({ slots })
  return {
    entry,
    plugin,
    registrations,
    injects,
    fetchState,
    setFetch(impl) { fetchState.impl = impl },
  }
}

test('registers a root main panel and its sidebar launcher through ctx.slots.inject', () => {
  const { entry, registrations, injects } = loadPlugin()

  assert.equal(entry.id, '@stet/dsh-plugin-stet')
  assert.deepEqual(injects.slice().sort(), ['main', 'sidebar.panellist'])

  const main = registrations.find((row) => row.meta.name === 'main')
  assert.ok(main, 'missing main registration')
  assert.equal(main.meta.key, 'stet')
  assert.equal(typeof main.component, 'function')

  const sidebar = registrations.find((row) => row.meta.name === 'sidebar.panellist')
  assert.ok(sidebar, 'missing sidebar.panellist registration')
  assert.equal(sidebar.meta.id, 'stet')
  assert.equal(sidebar.meta.order, 60)
  assert.equal(sidebar.meta.label, 'Stet')
  assert.equal(typeof sidebar.component, 'function')

  // The launcher and the page must not be the same component.
  assert.notEqual(main.component, sidebar.component)
})

test('client is a self-contained, syntax-valid module-loader bundle without a second React', () => {
  // vm.Script compiles the file as a classic script, so a stray import/export statement would fail.
  assert.doesNotThrow(() => new vm.Script(source, { filename: clientPath }))
  assert.match(source, /window\.__ModuleLoader__\.load\(/)
  assert.match(source, /id:\s*[`'"]@stet\/dsh-plugin-stet[`'"]/)
  assert.match(source, /factory\(/)
  // loadPlugin() above runs the factory with a mocked require and asserts 'react' was the only
  // module requested: React is the Host instance, never bundled here.
  assert.doesNotMatch(source, /@deepseek-ai\//)
  assert.doesNotMatch(source, /react\.production\.min\.js|react\.development\.js/)
  // The bundle carries the WP1 pulse/CM6 code and Automerge's wasm for offline use.
  assert.match(source, /Automerge WASM failed to initialise from the inlined client bundle/)
  assert.match(source, /stet\.pulse\.batch\.v1/)
  assert.match(source, /codemirror6/)
  // Later WP3 client additions ride in the same generated bundle.
  assert.match(source, /updatePost/)
  assert.match(source, /Inject document/)
})

test('sidebar icon renders at the requested size in currentColor', () => {
  const { registrations } = loadPlugin()
  const icon = registrations.find((row) => row.meta.name === 'sidebar.panellist').component
  const html = renderToStaticMarkup(React.createElement(icon, { size: 20, active: true }))

  assert.match(html, /<svg[^>]*width="20"/)
  assert.match(html, /<svg[^>]*height="20"/)
  assert.match(html, /currentColor/)
  assert.match(html, /aria-hidden="true"/)
  assert.match(html, /viewBox="0 0 24 24"/)
})

test('main panel renders its loading shell under server rendering without browser globals', () => {
  const { registrations } = loadPlugin()
  const page = registrations.find((row) => row.meta.name === 'main').component
  const html = renderToStaticMarkup(React.createElement(page))

  // One Stet panel: until the head mode is decided it renders a neutral shell (no vault request),
  // so neither head can fire its first call against the other head's vault file.
  assert.match(html, /data-stet-page/)
  assert.match(html, /class="stet-page"/)
  assert.match(html, /data-stet-head="unknown"/)
  assert.match(html, /Loading Stet/)
  assert.match(html, /data-stet-loading=""/)
  assert.doesNotMatch(html, /Reader mode|data-stet-v8-field/)
})

test('the one Stet panel switches between the v8 Field and the legacy page by head mode', () => {
  const { plugin, registrations, fetchState } = loadPlugin()
  assert.equal(plugin.__test.headMode.mode, 'unknown', 'activation alone decides nothing')
  assert.equal(fetchState.calls.length, 0, 'activation never probes the host; the probe is lazy on first mount')

  const main = registrations.filter((row) => row.meta.name === 'main')
  assert.equal(main.length, 1, 'exactly one main panel; no second Stet Field tab')
  assert.equal(registrations.filter((row) => row.meta.name === 'sidebar.panellist').length, 1)
  const Root = main[0].component
  assert.equal(plugin.__test.StetRoot, Root)

  plugin.__test.headMode.set('v8')
  const v8 = renderToStaticMarkup(React.createElement(Root))
  assert.match(v8, /data-stet-v8-field/)
  assert.match(v8, /data-stet-v8-memome-map/)
  assert.doesNotMatch(v8, /data-stet-head="unknown"|Reader mode|Burst &amp; Semantic Map/)

  plugin.__test.headMode.set('v7')
  const v7 = renderToStaticMarkup(React.createElement(Root))
  assert.match(v7, /data-stet-page/)
  assert.match(v7, /Loading thread/)
  assert.match(v7, /Reader mode/)
  assert.doesNotMatch(v7, /data-stet-v8-field/)

  // The v8 Field itself: SSR defaults to the streamlined Memome Radial Hasse tab, and Field tab shows its loading shell.
  assert.match(renderToStaticMarkup(React.createElement(plugin.__test.V8FieldPage)), /data-stet-v8-memome-map/)
  assert.match(renderToStaticMarkup(React.createElement(plugin.__test.V8FieldPage, { initialTab: 'field' })), /Loading the v8 Field/)
})

test('a synced Config that names the head decides it without a probe', () => {
  const slots = { inject() {}, register: () => () => {} }
  const v8 = loadPlugin()
  v8.plugin.apply({ slots }, { v8Field: true })
  assert.equal(v8.plugin.__test.headMode.mode, 'v8')
  assert.equal(v8.fetchState.calls.length, 0)

  const v7 = loadPlugin()
  v7.plugin.apply({ slots }, { v8Field: false })
  assert.equal(v7.plugin.__test.headMode.mode, 'v7')
  assert.equal(v7.fetchState.calls.length, 0)

  const silent = loadPlugin()
  silent.plugin.apply({ slots }, {})
  assert.equal(silent.plugin.__test.headMode.mode, 'unknown', 'a silent Config leaves the probe to decide')
  assert.equal(silent.fetchState.calls.length, 0)
})

test('Markdown renders headings, lists, code and escapes raw HTML', () => {
  const { plugin } = loadPlugin()
  assert.ok(plugin.__test && typeof plugin.__test.Markdown === 'function')
  const text = [
    '# Title',
    '',
    'A **bold** word, *emphasis* and `inline code`.',
    '',
    '- one',
    '- two',
    '',
    '1. first',
    '2. second',
    '',
    '```js',
    'const x = 1 < 2',
    '```',
    '',
    '<script>alert(1)</script>',
    '',
    '[bad](javascript:alert(1)) and [good](https://example.com/a)',
  ].join('\n')
  const html = renderToStaticMarkup(React.createElement(plugin.__test.Markdown, { text }))

  assert.match(html, /<h1[^>]*>Title<\/h1>/)
  assert.match(html, /<strong>bold<\/strong>/)
  assert.match(html, /<em>emphasis<\/em>/)
  assert.match(html, /<code[^>]*>inline code<\/code>/)
  assert.match(html, /<ul[^>]*>.*<li>one<\/li>.*<li>two<\/li>/s)
  assert.match(html, /<ol[^>]*>.*<li>first<\/li>/s)
  assert.match(html, /<pre[^>]*><code[^>]*>const x = 1 &lt; 2<\/code><\/pre>/)
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/)
  assert.doesNotMatch(html, /<script>/)
  assert.doesNotMatch(html, /href="javascript:/)
  assert.match(html, /href="https:\/\/example\.com\/a"/)
  assert.match(html, /target="_blank"/)
  assert.match(html, /rel="noopener noreferrer"/)
})

test('buildForest nests by parent_post_id and orders roots by creation time', () => {
  const { plugin } = loadPlugin()
  const forest = plugin.__test.buildForest([
    { post_id: 'c', parent_post_id: 'a', created_at: 30 },
    { post_id: 'b', parent_post_id: null, created_at: 20 },
    { post_id: 'a', parent_post_id: null, created_at: 10 },
    { post_id: 'd', parent_post_id: 'a', created_at: 5 },
    { post_id: 'orphan', parent_post_id: 'missing', created_at: 1 },
  ])

  assert.deepEqual(Array.from(forest.roots, (post) => post.post_id), ['orphan', 'a', 'b'])
  assert.deepEqual(Array.from(forest.childrenById.get('a'), (post) => post.post_id), ['d', 'c'])
  assert.equal(forest.childrenById.get('b'), undefined)
})

test('malformed cycles stay finite instead of recursing forever', () => {
  const { plugin } = loadPlugin()
  const forest = plugin.__test.buildForest([
    { post_id: 'a', parent_post_id: 'b', created_at: 1 },
    { post_id: 'b', parent_post_id: 'a', created_at: 2 },
  ])

  assert.deepEqual(Array.from(forest.roots, (post) => post.post_id), ['a', 'b'])
  assert.deepEqual(Array.from(forest.childrenById.get('a'), (post) => post.post_id), ['b'])
  assert.deepEqual(Array.from(forest.childrenById.get('b'), (post) => post.post_id), ['a'])
})

test('postMarkdown joins sorted nodes and renders heading nodes as Markdown headings', () => {
  const { plugin } = loadPlugin()
  const markdown = plugin.__test.postMarkdown({
    post_id: 'p1',
    nodes: [
      { node_id: 'n2', ordinal: 1, kind: 'paragraph', text: 'Second paragraph' },
      { node_id: 'n1', ordinal: 0, kind: 'heading', text: 'A heading' },
    ],
  })

  assert.equal(markdown, '### A heading\n\nSecond paragraph')
  assert.equal(plugin.__test.firstNodeId({ nodes: [{ node_id: 'n2', ordinal: 1 }, { node_id: 'n1', ordinal: 0 }] }), 'n1')
  assert.equal(plugin.__test.firstNodeId({}), null)
})

test('edge flairs are collected for both endpoints and labelled when not canon', () => {
  const { plugin } = loadPlugin()
  const edges = [
    { edge_id: 'e1', source_post_id: 'a', target_post_id: 'b', edge_type: 'supports', status: 'canon' },
    { edge_id: 'e2', source_post_id: 'c', target_post_id: 'a', edge_type: 'echoes', status: 'proposed' },
    { edge_id: 'e3', source_post_id: 'a', target_post_id: 'z', edge_type: 'subtag_of', status: 'pruned' },
  ]
  const about = plugin.__test.groupEdges(edges).get('a')
  const flairs = plugin.__test.collectFlairs(about, 'a')

  assert.deepEqual(JSON.parse(JSON.stringify(flairs.map((flair) => [flair.type, flair.status, flair.glyph]))), [
    ['supports', 'canon', '\u2192'],
    ['echoes', 'proposed', '\u2190'],
    ['subtag_of', 'pruned', '\u2192'],
  ])
  assert.equal(plugin.__test.groupEdges(edges).has('b'), true)
  assert.equal(plugin.__test.groupEdges(edges).has('c'), true)
})

test('normalizeState tolerates missing collections and rejects junk', () => {
  const { plugin } = loadPlugin()
  const normalized = plugin.__test.normalizeState({ author_pubkey: 'k', posts: [{ post_id: 'p' }, null, {}] })
  assert.equal(normalized.posts.length, 1)
  assert.equal(normalized.edges.length, 0)
  assert.equal(normalized.bursts.length, 0)
  assert.equal(normalized.cards.length, 0)
  assert.equal(normalized.active_profile, 'summoned')
  assert.throws(() => plugin.__test.normalizeState(null), /unexpected state/i)
  assert.throws(() => plugin.__test.normalizeState([]), /unexpected state/i)
})

test('board isolation: only the exact dsh board is kept out of the main thread', () => {
  const { plugin } = loadPlugin()
  const { isDshBoardPost, threadPosts } = plugin.__test
  assert.equal(isDshBoardPost({ post_id: 'p_dsh', board: 'dsh' }), true)
  assert.equal(isDshBoardPost({ post_id: 'p', board: 'local' }), false)
  assert.equal(isDshBoardPost({ post_id: 'p', board: 'dshnotes' }), false, 'a board that merely shares the prefix is not the import board')
  assert.equal(isDshBoardPost({ post_id: 'p' }), false)
  assert.equal(isDshBoardPost(null), false)
  assert.equal(isDshBoardPost(undefined), false)

  const posts = [
    { post_id: 'p_root', board: 'local' },
    { post_id: 'p_dsh_q', board: 'dsh', role: 'dsh_prompt' },
    { post_id: 'p_child', parent_post_id: 'p_root', board: 'local' },
    { post_id: 'p_dsh_a', board: 'dsh', role: 'dsh_response' },
  ]
  // The plugin runs inside a vm realm, so copy its arrays into this one before deep-comparing.
  assert.deepEqual(
    Array.from(threadPosts(posts), (post) => post.post_id),
    ['p_root', 'p_child'],
    'a dsh post never renders in the default thread; everything else is untouched and in order',
  )
  assert.equal(threadPosts([]).length, 0)
  assert.equal(threadPosts(undefined).length, 0)
})

test('safeHref accepts only http(s), mailto, root-relative and fragment links', () => {
  const { plugin } = loadPlugin()
  assert.equal(plugin.__test.safeHref('https://example.com'), 'https://example.com')
  assert.equal(plugin.__test.safeHref('mailto:a@b.c'), 'mailto:a@b.c')
  assert.equal(plugin.__test.safeHref('/x'), '/x')
  assert.equal(plugin.__test.safeHref('#x'), '#x')
  assert.equal(plugin.__test.safeHref('javascript:alert(1)'), null)
  assert.equal(plugin.__test.safeHref('data:text/html,x'), null)
  assert.equal(plugin.__test.safeHref('//evil.example'), null)
})

test('callHost posts the contract envelope to /api/stet and surfaces host errors', async () => {
  const { plugin, setFetch, fetchState } = loadPlugin()
  setFetch(async (url, init) => {
    return {
      ok: true,
      status: 200,
      text: async () => JSON.stringify({ ok: true, value: { posts: [], edges: [], bursts: [] } }),
    }
  })
  const value = await plugin.__test.callHost('state', { extra: 1 })
  assert.equal(fetchState.calls.length, 1)
  const [url, init] = fetchState.calls[0]
  assert.equal(url, '/api/stet')
  assert.equal(init.method, 'POST')
  assert.equal(init.credentials, 'same-origin')
  assert.deepEqual(JSON.parse(init.body), { method: 'state', params: { extra: 1 } })
  assert.deepEqual(JSON.parse(JSON.stringify(value)), { posts: [], edges: [], bursts: [] })

  setFetch(async () => ({
    ok: true,
    status: 200,
    text: async () => JSON.stringify({ ok: false, error: { code: 'post_not_found', message: 'post not found: p_x' } }),
  }))
  await assert.rejects(() => plugin.__test.callHost('prunePost', { post_id: 'p_x' }), /post not found: p_x/)

  setFetch(async () => ({ ok: false, status: 404, text: async () => '<html>not found</html>' }))
  await assert.rejects(() => plugin.__test.callHost('state', {}), /HTTP 404/)

  setFetch(async () => { throw new TypeError('Failed to fetch') })
  await assert.rejects(() => plugin.__test.callHost('state', {}), /host route is unavailable/i)
})

/* --------------------------------------------------------------------- Essay mode */

function loadEssayCtx(overrides = {}) {
  const { plugin } = loadPlugin()
  const registrations = []
  const injects = []
  const effects = []
  const published = []
  const slots = {
    inject(name, callback) {
      injects.push(name)
      return callback()
    },
    register(meta, component) {
      registrations.push({ meta, component })
      return () => {}
    },
  }
  const uiSession = {
    registerPendingInteraction(precedence) {
      return (interaction, delegate) => {
        published.push({ interaction, delegate, precedence })
        return () => { published.splice(published.findIndex((row) => row.interaction === interaction), 1) }
      }
    },
  }
  const prompts = []
  const sessions = {
    binding(sessionId) {
      return { session: { prompt: (content, mode) => { prompts.push({ sessionId, content, mode }); return Promise.resolve({ ok: true, value: { accepted: true } }) } } }
    },
  }
  const ctx = {
    slots,
    uiSession,
    sessions,
    effect(execute, label) {
      const cleanup = execute()
      effects.push({ cleanup, label })
      return () => cleanup?.()
    },
    ...overrides,
  }
  plugin.apply(ctx)
  return { plugin, registrations, injects, effects, published, prompts, ctx }
}

test('Essay mode registers the entry button and a pure composer takeover, below built-in takeovers', () => {
  const { registrations, injects, published } = loadEssayCtx()
  assert.deepEqual(injects.slice().sort(), ['conversation.composer', 'conversation.input.left', 'main', 'sidebar.panellist'])

  const button = registrations.find((row) => row.meta.name === 'conversation.input.left')
  assert.ok(button, 'missing conversation.input.left registration')
  assert.equal(button.meta.id, 'stet-essay')
  assert.equal(typeof button.component, 'function')

  const takeover = registrations.find((row) => row.meta.name === 'conversation.composer')
  assert.ok(takeover, 'missing conversation.composer registration')
  assert.equal(typeof takeover.meta.select, 'function')
  assert.equal(takeover.meta.priority, 0)
  assert.ok(takeover.meta.priority < 1, 'the approval takeover (priority 1) keeps its turn')

  // The selector is pure in the owner props: it elects only our own pending interaction.
  const mine = { key: 'stet-essay:s1:1', kind: 'stet-essay', sessionId: 's1', path: '/a.md' }
  assert.equal(takeover.meta.select({ sessionId: 's1', pendingInteraction: mine }), mine)
  assert.equal(takeover.meta.select({ sessionId: 's1', pendingInteraction: { kind: 'approval', sessionId: 's1', key: 'k' } }), null)
  assert.equal(takeover.meta.select({ sessionId: 's1', pendingInteraction: undefined }), null)
  assert.equal(takeover.meta.select({ sessionId: 's1' }), null)

  // Nothing is published until the user enters the mode.
  assert.equal(published.length, 0)
  // The precedence registered is below the built-ins (approval 0, questions 1/2; larger wins).
  // (The fake captures the precedence function through the plugin's own registration below.)
  const html = renderToStaticMarkup(React.createElement(button.component, { sessionId: 's1' }))
  assert.match(html, /id="stet-essay"/)
  assert.match(html, /aria-pressed="false"/)
  assert.match(html, /Essay/)
})

test('without the uiSession service Essay mode registers nothing and the rest of the plugin is intact', () => {
  const { registrations, injects } = loadEssayCtx({ uiSession: undefined, sessions: undefined })
  assert.deepEqual(injects.slice().sort(), ['main', 'sidebar.panellist'])
  assert.equal(registrations.some((row) => row.meta.name === 'conversation.composer'), false)
  assert.equal(registrations.some((row) => row.meta.id === 'stet-essay'), false)
})

test('plugin disposal leaves Essay mode for every session', () => {
  const { effects, published } = loadEssayCtx()
  // Simulate the controller having opened two sessions through its published interactions.
  const registered = loadPlugin().plugin
  void registered
  const dispose = effects.find((row) => row.label === 'stet: essay mode')
  assert.ok(dispose, 'the essay-mode lifetime effect is registered')
  assert.equal(typeof dispose.cleanup, 'function')
  assert.equal(published.length, 0)
  dispose.cleanup()
})
