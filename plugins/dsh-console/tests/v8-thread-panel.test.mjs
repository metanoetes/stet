// Tests for `@stet/dsh-console` dual entry points:
// 1. Left sidebar menu (`sidebar.panellist` -> `main` full 4-tab console)
// 2. Thread right side panel (`sidebarRight` `stet-thread` tab + header button) showing ONLY
//    the scoped thread/prompt/draft breakdown and 1-2 hop context subgraph via bounded RPCs.

import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { pathToFileURL } from 'node:url'

import { registerDraftBridge } from '../../../packages/ui-shared/src/draft-bridge.js'
import {
  PANEL_ID,
  STET_THREAD_TAB_ID,
  STET_THREAD_TAB_KIND,
  createConsolePlugin,
} from '../src/console-plugin.js'
import {
  buildThreadSubgraphModel,
  computeThreadSubgraphLayout,
  createThreadBreakdownPanel,
  selectContextSeedIds,
} from '../src/v8-thread-panel.js'

const require = createRequire(import.meta.url)
const React = require('react')
const { createRoot } = require('react-dom/client')
const { JSDOM } = require('jsdom')

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function makeFixtureData() {
  const prompt1 = {
    id: 'n_prompt_1',
    kind: 'turn_user',
    author_role: 'human',
    content: 'How does attention relate to sovereignty in institutional design?',
    meta_json: JSON.stringify({ dsh: { session_id: 'sess_42', turn: 1 } }),
    local_meta_json: JSON.stringify({ board: 'dsh' }),
    created_at: 1000,
  }
  const prompt2 = {
    id: 'n_prompt_2',
    kind: 'turn_user',
    author_role: 'human',
    content: 'Contrast this with our earlier draft on legible institutions.',
    meta_json: JSON.stringify({ dsh: { session_id: 'sess_42', turn: 2 } }),
    local_meta_json: JSON.stringify({ board: 'dsh' }),
    created_at: 2000,
  }
  const memeSov = {
    id: 'm_sovereignty',
    kind: 'meme',
    author_role: 'human',
    content: '#sovereignty',
    meta_json: '{}',
    local_meta_json: '{}',
    created_at: 500,
  }
  const memeGhost = {
    id: 'm_efficiency',
    kind: 'meme',
    author_role: 'human',
    content: '#efficiency',
    meta_json: '{}',
    local_meta_json: '{}',
    created_at: 600,
  }
  const boundDoc = {
    id: 'doc_essay_1',
    kind: 'block',
    author_role: 'human',
    content: '# Legible Institutions\n\nSovereignty requires uncaptured attention.',
    meta_json: JSON.stringify({ trace: { schema: 'stet.trace.v1', burst_count: 3 } }),
    local_meta_json: JSON.stringify({ essay: true, title: 'Legible Institutions' }),
    created_at: 1500,
  }
  const settledBlock = {
    id: 'blk_1',
    kind: 'block',
    parent_id: 'doc_essay_1',
    author_role: 'human',
    content: 'Sovereignty requires uncaptured attention across time.',
    meta_json: JSON.stringify({ trace: { schema: 'stet.trace.v1', burst_count: 2 } }),
    local_meta_json: '{}',
    created_at: 1800,
  }
  const burstNode = {
    id: 'burst_1',
    kind: 'snapshot',
    parent_id: 'doc_essay_1',
    author_role: 'human',
    content: 'Sovereignty requires uncaptured attention',
    meta_json: JSON.stringify({ snapshot_role: 'l2_burst', posture: 'fluent' }),
    local_meta_json: '{}',
    created_at: 1700,
  }
  const contestedCollision = {
    id: 'n_old_essay',
    kind: 'block',
    author_role: 'human',
    content: 'Earlier essay claiming pure legibility maximizes institutional trust.',
    meta_json: '{}',
    local_meta_json: JSON.stringify({ title: 'Early Legibility Note' }),
    created_at: 200,
  }
  const endorsedCollision = {
    id: 'n_companion',
    kind: 'block',
    author_role: 'human',
    content: 'Companion thesis on quiet sovereignty.',
    meta_json: '{}',
    local_meta_json: JSON.stringify({ title: 'Quiet Sovereignty' }),
    created_at: 300,
  }

  return {
    compositionSync: { active_doc_id: 'doc_essay_1', bound_doc_id: 'doc_essay_1', agent_revision: 1 },
    sessionTurns: {
      session_id: 'sess_42',
      nodes: [prompt1, prompt2, memeSov],
      arrows: [
        {
          id: 'arr_p1_m1',
          source_id: 'n_prompt_1',
          target_id: 'm_sovereignty',
          role: 'associative',
          type: 'tagged_with',
          status: 'canon',
          meta_json: '{}',
        },
      ],
    },
    boundDocNode: boundDoc,
    burstGraph: {
      doc_id: 'doc_essay_1',
      block_nodes: [settledBlock],
      burst_nodes: [burstNode],
      meme_nodes: [memeSov, memeGhost],
      meme_prompt_hits: { m_sovereignty: 2 },
      arrows: [
        {
          id: 'arr_bg_ghost',
          source_id: 'burst_1',
          target_id: 'm_efficiency',
          role: 'associative',
          type: 'tagged_with',
          status: 'canon',
          canon_hits: 0,
          ghost_hits: 2,
          meta_json: '{}',
        },
      ],
      witnesses: [
        { content_node_id: 'burst_1', arrow_id: 'arr_bg_ghost', survived: false },
      ],
      dpo_pairs: [{ id: 'dpo_1' }],
      open_burst: null,
    },
    walkResult: {
      lens: 'default',
      abstained: false,
      unbacked_claims: ['n_old_essay'],
      subconscious_inbox: [
        { id: 'inb_1', species: 'logician', summary: 'Tension between Early Legibility Note and Legible Institutions.' },
      ],
      nodes: [
        {
          node: contestedCollision,
          score: 0.42,
          stance: 'contested',
          polarity: -0.8,
          path: { node_ids: ['m_sovereignty', 'n_old_essay'], arrow_ids: ['arr_contra'] },
        },
        {
          node: endorsedCollision,
          score: 0.61,
          stance: 'endorsed',
          polarity: 0.9,
          path: { node_ids: ['m_sovereignty', 'n_companion'], arrow_ids: ['arr_supp'] },
        },
      ],
      arrows: [
        {
          id: 'arr_contra',
          source_id: 'doc_essay_1',
          target_id: 'n_old_essay',
          role: 'associative',
          type: 'contradicts',
          status: 'canon',
          meta_json: JSON.stringify({ rationale: 'Legibility alone erodes sovereignty' }),
        },
        {
          id: 'arr_supp',
          source_id: 'm_sovereignty',
          target_id: 'n_companion',
          role: 'associative',
          type: 'supports',
          status: 'canon',
          meta_json: '{}',
        },
      ],
    },
  }
}

test('buildThreadSubgraphModel and computeThreadSubgraphLayout assemble scoped prompt/draft/#meme/collision bands deterministically', () => {
  const fx = makeFixtureData()
  const seeds = selectContextSeedIds({
    boundDocId: fx.compositionSync.bound_doc_id,
    sessionTurns: fx.sessionTurns,
    burstGraph: fx.burstGraph,
  })
  assert.equal(seeds[0], 'doc_essay_1')
  assert.ok(seeds.includes('m_sovereignty'))
  assert.ok(seeds.includes('n_prompt_2'))

  const model = buildThreadSubgraphModel({
    sessionId: 'sess_42',
    ...fx,
  })
  assert.equal(model.isEmpty, false)
  assert.equal(model.prompts.length, 2)
  assert.equal(model.prompts[0].shortTag, 'P1')
  assert.equal(model.prompts[1].shortTag, 'P2')
  assert.equal(model.draftSummary.docId, 'doc_essay_1')
  assert.equal(model.draftSummary.blockCount, 1)
  assert.equal(model.draftSummary.burstCount, 1)
  assert.equal(model.draftSummary.ghostMemeCount, 1)
  assert.equal(model.memes.length, 2)
  assert.equal(model.memes.find((m) => m.id === 'm_efficiency')?.isGhost, true)
  // Contested collision sorts ahead of endorsed collision regardless of raw score.
  assert.equal(model.collisions[0].id, 'n_old_essay')
  assert.equal(model.collisions[0].stance, 'contested')
  assert.equal(model.collisions[0].unbacked, true)
  assert.equal(model.collisions[1].id, 'n_companion')
  assert.equal(model.inboxItems.length, 1)

  const layout = computeThreadSubgraphLayout(model, { width: 520 })
  assert.equal(layout.bands.length, 3)
  assert.ok(layout.nodes.length >= 6)
  assert.ok(layout.edges.length >= 4)
  for (const n of layout.nodes) {
    assert.ok(Number.isFinite(n.x) && Number.isFinite(n.y))
    assert.ok(n.x > 0 && n.x < layout.width)
  }
})

test('createConsolePlugin registers BOTH entry points: left sidebar full console AND right-panel thread subgraph tab + header button', () => {
  const registeredSlots = []
  const registeredTabDefs = []
  const openedTabs = []
  const focusedTabs = []
  let selectedMainPanel = null

  const fakeSlots = {
    inject(_name, factory) {
      factory()
      return () => {}
    },
    register(spec, component) {
      registeredSlots.push({ spec, component })
      return () => {}
    },
  }
  const fakeSidebarRight = {
    tabs: [],
    expanded: true,
    tabsIn() { return this.tabs },
    isExpanded() { return this.expanded },
    toggleExpanded() { this.expanded = !this.expanded },
    focus(id) { focusedTabs.push(id) },
    openTabIn(sid, kind, opts) {
      openedTabs.push({ sid, kind, opts })
      this.tabs.push({ id: `tab_${openedTabs.length}`, kind })
    },
  }
  const fakeSidebarRightTabs = {
    register(def) {
      registeredTabDefs.push(def)
      return () => {}
    },
  }
  const fakeLayout = {
    selectPanel(id) { selectedMainPanel = id },
  }

  const fakeCtx = {
    get(key) {
      if (key === 'slots') return fakeSlots
      if (key === 'layout') return fakeLayout
      if (key === 'sidebarRight') return fakeSidebarRight
      if (key === 'sidebarRightTabs') return fakeSidebarRightTabs
      return undefined
    },
    effect(fn) { return fn() },
  }

  const plugin = createConsolePlugin(React)
  const applied = plugin.apply(fakeCtx)
  assert.equal(applied, undefined, 'Cordis apply() must return void/disposer, never a plain object')

  // Entry point #1: Left sidebar menu -> full console in main view.
  assert.ok(registeredSlots.some((s) => s.spec.name === 'sidebar.panellist' && s.spec.id === 'stet'))
  assert.ok(registeredSlots.some((s) => s.spec.name === 'main' && s.spec.key === 'stet'))

  // Entry point #2: Thread right side panel tab + header button.
  assert.equal(registeredTabDefs.length, 1)
  assert.equal(registeredTabDefs[0].id, STET_THREAD_TAB_ID)
  assert.equal(registeredTabDefs[0].kind, STET_THREAD_TAB_KIND)
  assert.equal(registeredTabDefs[0].multiple, false)
  assert.equal(registeredTabDefs[0].guide[0].title(), 'Stet subgraph')
  assert.ok(registeredSlots.some((s) => s.spec.name === 'sidebar.right.pane.tab' && s.spec.key === STET_THREAD_TAB_ID))
  assert.ok(registeredSlots.some((s) => s.spec.name === 'sidebar.right.pane.tab.title' && s.spec.key === STET_THREAD_TAB_ID))
  const headerEntry = registeredSlots.find((s) => s.spec.name === 'conversation.session.header.actions' && s.spec.id === 'stet-thread-subgraph-btn')
  assert.ok(headerEntry)

  // Exercise header button click in JSDOM: opens tab first time, then focuses existing tab.
  const dom = new JSDOM('<!doctype html><html><body><div id="hdr"></div></body></html>')
  const prevDoc = globalThis.document
  const prevWin = globalThis.window
  globalThis.document = dom.window.document
  globalThis.window = dom.window
  try {
    const root = createRoot(dom.window.document.getElementById('hdr'))
    React.act(() => {
      root.render(React.createElement(headerEntry.component, { sessionId: 'sess_42' }))
    })
    const btn = dom.window.document.querySelector('[data-stet-header-subgraph-btn]')
    assert.ok(btn)
    btn.click()
    assert.equal(openedTabs.length, 1)
    assert.equal(openedTabs[0].sid, 'sess_42')
    assert.equal(openedTabs[0].kind, STET_THREAD_TAB_KIND)

    fakeSidebarRight.expanded = false
    btn.click()
    assert.equal(fakeSidebarRight.expanded, true)
    assert.deepEqual(focusedTabs, ['tab_1'])
    React.act(() => { root.unmount() })
  } finally {
    globalThis.document = prevDoc
    globalThis.window = prevWin
  }
  assert.equal(selectedMainPanel, null)
})

test('ThreadBreakdownPanel uses ONLY bounded RPCs (0 field_state calls), switches lenses/tabs, inspects 1-hop arrows, and bridges to Full Console & Draft', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="app"></div></body></html>')
  const prevDoc = globalThis.document
  const prevWin = globalThis.window
  const prevCustomEvent = globalThis.CustomEvent
  globalThis.document = dom.window.document
  globalThis.window = dom.window
  globalThis.CustomEvent = dom.window.CustomEvent

  const fx = makeFixtureData()
  const rpcCalls = []
  const openedDraftDocs = []
  let fullConsoleOpened = 0

  const disposeBridge = registerDraftBridge((docId) => {
    openedDraftDocs.push(docId)
  })

  const callV8 = async (method, params) => {
    rpcCalls.push({ method, params })
    if (method === 'composition_sync') return fx.compositionSync
    if (method === 'get_session_turns') return fx.sessionTurns
    if (method === 'burst_graph') return fx.burstGraph
    if (method === 'get_nodes_by_ids') return { nodes: [fx.boundDocNode] }
    if (method === 'walk_arrows') return { ...fx.walkResult, lens: params.lens || 'default' }
    if (method === 'get_node_subgraph') {
      return { node: fx.boundDocNode, outgoing: [{ arrow: { id: 'a1' } }], incoming: [] }
    }
    throw new Error(`unexpected RPC ${method}`)
  }

  try {
    const ThreadPanel = createThreadBreakdownPanel(React, {
      callV8,
      onOpenFullConsole: () => { fullConsoleOpened += 1 },
    })
    const host = dom.window.document.getElementById('app')
    const root = createRoot(host)

    await React.act(async () => {
      root.render(React.createElement(ThreadPanel, { sessionId: 'sess_42', tabVisible: true }))
    })
    await React.act(async () => {
      await new Promise((r) => setTimeout(r, 30))
    })

    // Zero unbounded field_state dumps!
    assert.equal(rpcCalls.some((c) => c.method === 'field_state'), false)
    assert.ok(rpcCalls.some((c) => c.method === 'get_session_turns' && c.params.session_id === 'sess_42'))
    assert.ok(rpcCalls.some((c) => c.method === 'walk_arrows' && c.params.lens === 'default'))

    // SVG subgraph + stats rendered.
    assert.ok(host.querySelector('[data-stet-tp-svg]'))
    assert.ok(host.querySelectorAll('[data-stet-tp-node]').length >= 6)
    assert.match(host.querySelector('[data-stet-tp-stats]').textContent, /2 prompts · 2 #memes · 2 context/)

    // Switch lens to Tensions (`spar`) and verify walk_arrows re-runs.
    await React.act(async () => {
      host.querySelector('[data-stet-tp-lens="spar"]').click()
    })
    await React.act(async () => {
      await new Promise((r) => setTimeout(r, 30))
    })
    assert.ok(rpcCalls.some((c) => c.method === 'walk_arrows' && c.params.lens === 'spar'))

    // Inspect 1-hop vault arrows on selected node.
    const expandBtn = host.querySelector('[data-stet-tp-expand-1hop]')
    assert.ok(expandBtn)
    await React.act(async () => { expandBtn.click() })
    await React.act(async () => { await new Promise((r) => setTimeout(r, 20)) })
    assert.ok(rpcCalls.some((c) => c.method === 'get_node_subgraph'))
    assert.match(host.querySelector('[data-stet-tp-1hop-result]').textContent, /1 out · 0 in/)

    // Switch across Prompts, Draft, and Context breakdown tabs.
    await React.act(async () => { host.querySelector('[data-stet-tp-tab="prompts"]').click() })
    assert.equal(host.querySelectorAll('[data-stet-tp-prompt-card]').length, 2)

    await React.act(async () => { host.querySelector('[data-stet-tp-tab="draft"]').click() })
    assert.ok(host.querySelector('[data-stet-tp-draft-summary="doc_essay_1"]'))

    await React.act(async () => { host.querySelector('[data-stet-tp-tab="context"]').click() })
    assert.equal(host.querySelectorAll('[data-stet-tp-collision-card]').length, 2)

    // Header actions bridge cleanly to Open Draft and Full Console.
    host.querySelector('[data-stet-tp-open-draft="doc_essay_1"]').click()
    assert.deepEqual(openedDraftDocs, ['doc_essay_1'])

    host.querySelector('[data-stet-tp-open-console]').click()
    assert.equal(fullConsoleOpened, 1)

    await React.act(async () => { root.unmount() })
  } finally {
    disposeBridge()
    globalThis.document = prevDoc
    globalThis.window = prevWin
    globalThis.CustomEvent = prevCustomEvent
  }
})

test('createConsolePlugin activates cleanly in real @deepseek-ai/cordis without TypeError: Invalid effect', async (t) => {
  const cordisPath = join(
    dirname(dirname(process.execPath)),
    'lib',
    'node_modules',
    '@deepseek-ai',
    'dsh',
    'node_modules',
    '@deepseek-ai',
    'cordis',
    'lib',
    'index.js',
  )
  if (!existsSync(cordisPath)) {
    t.skip('@deepseek-ai/cordis not installed alongside active Node prefix')
    return
  }

  const { Context } = await import(pathToFileURL(cordisPath).href)
  for (const deferSidebar of [false, true]) {
    const root = new Context()
    const loggedErrors = []
    root.logger = {
      error: (...args) => loggedErrors.push(args),
      warn() {},
      info() {},
    }
    const registeredSlots = []
    const registeredTabs = []
    root.provide('slots')
    root.set('slots', {
      inject(_name, cb) { return cb() },
      register(spec) { registeredSlots.push(spec); return () => {} },
    })
    root.provide('layout')
    root.set('layout', { selectPanel() {} })
    if (!deferSidebar) {
      root.provide('sidebarRight')
      root.set('sidebarRight', { tabsIn: () => [], openTabIn() {} })
      root.provide('sidebarRightTabs')
      root.set('sidebarRightTabs', {
        register(def) { registeredTabs.push(def); return () => {} },
      })
    }

    const fiber = root.plugin(createConsolePlugin(React))
    await fiber.await()
    assert.equal(fiber._error, undefined, `expected clean activation (deferSidebar=${deferSidebar})`)
    assert.equal(loggedErrors.length, 0, `expected zero Cordis errors (deferSidebar=${deferSidebar})`)

    if (deferSidebar) {
      root.provide('sidebarRight')
      root.set('sidebarRight', { tabsIn: () => [], openTabIn() {} })
      root.provide('sidebarRightTabs')
      root.set('sidebarRightTabs', {
        register(def) { registeredTabs.push(def); return () => {} },
      })
      await new Promise((resolve) => setTimeout(resolve, 20))
    }

    assert.ok(registeredSlots.some((s) => s.name === 'sidebar.panellist' && s.id === PANEL_ID))
    assert.ok(registeredTabs.some((d) => d.id === STET_THREAD_TAB_ID && d.kind === STET_THREAD_TAB_KIND))
  }
})
