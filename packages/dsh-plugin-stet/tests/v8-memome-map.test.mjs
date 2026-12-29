import assert from 'node:assert/strict'
import test from 'node:test'
import { JSDOM } from 'jsdom'
import React from 'react'
import { act } from 'react'
import { createRoot } from 'react-dom/client'

import {
  buildRadialHasseModel,
  choosePrefixedAnchors,
  computeRadialHasseLayout,
  createV8MemomeMap,
  placeRadialLabels,
  stepRadialForceLayout,
} from '../src/v8-memome-map.js'

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function sampleMemeWeb() {
  return {
    essays: [
      {
        doc_id: 'doc_credo_1',
        title: 'Credo — Jesus Is Lord',
        date_iso: '2026-12-24',
        meme_count: 4,
        thesis_meme_ids: ['m_synthesis'],
        traced: true,
      },
      {
        doc_id: 'doc_credo_dup',
        title: 'Credo — Jesus Is Lord',
        date_iso: '2026-12-24',
        meme_count: 2,
        thesis_meme_ids: [],
        traced: false,
      },
      {
        doc_id: 'doc_extropy',
        title: 'Extropy',
        date_iso: '2026-04-01',
        meme_count: 2,
        thesis_meme_ids: ['m_axiom_b'],
        traced: false,
      },
    ],
    memes: [
      {
        id: 'm_axiom_a',
        label: 'logos precedes god as relational ground',
        definition: 'Relational order is ontologically primary.',
        formula: 'Logos -> Ground',
        grounding: 'human_traced',
        essays: ['Credo — Jesus Is Lord'],
        thesis_of_essays: [],
        quotes: [{ quote: 'In the beginning was the Logos.', essay: 'Credo — Jesus Is Lord' }],
      },
      {
        id: 'm_axiom_b',
        label: 'gradients produce both entropy and extropy',
        definition: 'Thermodynamic gradients build local structure.',
        formula: 'dG -> (S, E)',
        grounding: 'human_voiced',
        essays: ['Extropy', 'Credo — Jesus Is Lord'],
        thesis_of_essays: ['Extropy'],
        quotes: [{ quote: 'Gradients build extropy alongside entropy.', essay: 'Extropy' }],
      },
      {
        id: 'm_mid',
        label: 'christ is the logos made flesh',
        definition: 'Incarnation binds abstract Logos to lived body.',
        formula: '',
        grounding: 'human_traced',
        essays: ['Credo — Jesus Is Lord'],
        thesis_of_essays: [],
        quotes: [],
      },
      {
        id: 'm_synthesis',
        label: 'i must walk as he walked',
        definition: 'Embodied enactment converges theology and practice.',
        formula: '',
        grounding: 'human_traced',
        essays: ['Credo — Jesus Is Lord'],
        thesis_of_essays: ['Credo — Jesus Is Lord'],
        quotes: [{ quote: 'Walk as he walked, not merely assent.', essay: 'Credo — Jesus Is Lord' }],
      },
      {
        id: 'm_old_frame',
        label: 'purely private contemplation',
        definition: 'Earlier solitary framing.',
        formula: '',
        grounding: 'human_voiced',
        essays: ['Extropy'],
        thesis_of_essays: [],
        quotes: [],
      },
    ],
    edges: [
      {
        id: 'e1',
        source_id: 'm_axiom_a',
        target_id: 'm_mid',
        relation: 'stet:premise_of',
        rationale: 'Logos grounds incarnation',
        essays: ['Credo — Jesus Is Lord'],
      },
      {
        id: 'e2',
        source_id: 'm_mid',
        target_id: 'm_synthesis',
        relation: 'stet:entails',
        rationale: 'Incarnation entails embodied walk',
        essays: ['Credo — Jesus Is Lord'],
      },
      {
        id: 'e3',
        source_id: 'm_axiom_b',
        target_id: 'm_synthesis',
        relation: 'synthesizes',
        rationale: 'Local structure converges into embodied enactment',
        essays: ['Credo — Jesus Is Lord'],
      },
      {
        id: 'e4',
        source_id: 'm_synthesis',
        target_id: 'm_old_frame',
        relation: 'contradicts',
        rationale: 'Embodied walk rejects purely private disengagement',
        essays: ['Credo — Jesus Is Lord'],
      },
    ],
    chronology_findings: [
      {
        arrow_id: 'e4',
        kind: 'contradiction',
        relation: 'contradicts',
        older_meme_id: 'm_old_frame',
        older_meme_label: 'purely private contemplation',
        older_essay: 'Extropy',
        newer_meme_id: 'm_synthesis',
        newer_meme_label: 'i must walk as he walked',
        newer_essay: 'Credo — Jesus Is Lord',
        rationale: 'Shifted from solitary contemplation to embodied practice.',
      },
    ],
  }
}

function sampleStrandsReport() {
  return {
    slice_id: 'solo',
    total_meme_and_motif_nodes: 5,
    singleton_count: 0,
    strand_count: 1,
    strands: [
      {
        strand_id: 'memosome_main',
        size: 5,
        depth: 2,
        redundant_edge_count: 1,
        axiomatic_roots: ['m_axiom_a', 'm_axiom_b'],
        frontier_leaves: ['m_synthesis'],
        nodes: [
          { id: 'm_axiom_a', kind: 'meme', label: 'logos precedes god as relational ground', depth_layer: 0, in_degree: 0, out_degree: 2 },
          { id: 'm_axiom_b', kind: 'meme', label: 'gradients produce both entropy and extropy', depth_layer: 0, in_degree: 0, out_degree: 2 },
          { id: 'm_mid', kind: 'meme', label: 'christ is the logos made flesh', depth_layer: 1, in_degree: 1, out_degree: 1 },
          { id: 'm_synthesis', kind: 'meme', label: 'i must walk as he walked', depth_layer: 2, in_degree: 2, out_degree: 0 },
          { id: 'motif_pair', kind: 'motif', label: '#logos × #extropy', depth_layer: 1, in_degree: 2, out_degree: 0 },
        ],
        hasse_edges: [
          { source_id: 'm_axiom_a', target_id: 'm_mid', relation: 'stet:premise_of' },
          { source_id: 'm_mid', target_id: 'm_synthesis', relation: 'stet:entails' },
          { source_id: 'm_axiom_b', target_id: 'm_synthesis', relation: 'synthesizes' },
          { source_id: 'm_axiom_a', target_id: 'motif_pair', relation: 'member_of' },
          { source_id: 'm_axiom_b', target_id: 'motif_pair', relation: 'member_of' },
        ],
      },
    ],
  }
}

function sampleInbox() {
  return {
    unread_count: 1,
    surfaced_count: 0,
    total_returned: 1,
    items: [
      {
        arrow_id: 'arr_wen_1',
        finding_node_id: 'node_wen_1',
        anchor_id: 'm_synthesis',
        anchor_excerpt: 'i must walk as he walked',
        species: 'wen',
        finding_kind: 'chinese_gloss',
        inbox_state: 'unread',
        summary: '【文 · 典引】践形 (jiàn xíng) — 《孟子·尽心上》',
      },
    ],
  }
}

test('buildRadialHasseModel & computeRadialHasseLayout compute concentric Hasse depths, reconvergence diamonds, and essay dedup', () => {
  const model = buildRadialHasseModel({
    memeWeb: sampleMemeWeb(),
    strandsReport: sampleStrandsReport(),
    flags: [{ target_id: 'm_axiom_a', mark_kind: 'affinity', polarity: 'promote', strength: 2.5 }],
    inbox: sampleInbox(),
    lens: 'argument',
  })

  // Duplicate essay row is collapsed cleanly
  assert.equal(model.essays.length, 2)
  assert.equal(model.nodes.length, 5)

  const byId = new Map(model.nodes.map((n) => [n.id, n]))
  assert.equal(byId.get('m_axiom_a').depth, 0)
  assert.equal(byId.get('m_axiom_a').isAxiom, true)
  assert.equal(byId.get('m_axiom_a').flagState, 'promoted')
  assert.equal(byId.get('m_mid').depth, 1)
  assert.equal(byId.get('m_synthesis').depth, 2)
  assert.equal(byId.get('m_synthesis').isDiamond, true, '2-parent convergence node is marked as a diamond')
  assert.equal(byId.get('m_synthesis').inboxItems.length, 1)

  const layout = computeRadialHasseLayout(model, { size: 740 })
  assert.equal(layout.rings.length, 3, '3 concentric rings for depths 0..2')
  const r0 = layout.nodesById.get('m_axiom_a').radius
  const r1 = layout.nodesById.get('m_mid').radius
  const r2 = layout.nodesById.get('m_synthesis').radius
  assert.ok(r0 < r1 && r1 < r2, `concentric radii must expand outward (${r0} < ${r1} < ${r2})`)
})

test('Hasse Strands lens hides #a×#b motif clutter by default and restores it when includeMotifs is true', () => {
  const clean = buildRadialHasseModel({
    memeWeb: sampleMemeWeb(),
    strandsReport: sampleStrandsReport(),
    lens: 'strands',
    includeMotifs: false,
  })
  assert.equal(clean.nodes.some((n) => n.id === 'motif_pair'), false)
  assert.equal(clean.edges.some((e) => e.relation === 'member_of'), false)

  const withMotifs = buildRadialHasseModel({
    memeWeb: sampleMemeWeb(),
    strandsReport: sampleStrandsReport(),
    lens: 'strands',
    includeMotifs: true,
  })
  assert.equal(withMotifs.nodes.some((n) => n.id === 'motif_pair'), true)
  assert.equal(withMotifs.edges.some((e) => e.relation === 'member_of'), true)
})

test('Focus Cone isolates selected node lineage and falls back gracefully to field_state when bounded RPCs are absent', () => {
  const cone = buildRadialHasseModel({
    memeWeb: sampleMemeWeb(),
    lens: 'argument',
    focusNodeId: 'm_mid',
  })
  const coneIds = new Set(cone.nodes.map((n) => n.id))
  assert.equal(coneIds.has('m_axiom_a'), true, 'keeps ancestor axiom')
  assert.equal(coneIds.has('m_mid'), true, 'keeps focal node')
  assert.equal(coneIds.has('m_synthesis'), true, 'keeps entailed descendant')
  assert.equal(coneIds.has('m_old_frame'), false, 'excludes unrelated lateral node')

  // Fallback when bounded RPCs are unavailable
  const fallback = buildRadialHasseModel({
    fieldState: {
      nodes: [
        { id: 'n1', kind: 'meme', content: 'first axiom', meta_json: '{}', local_meta_json: '{}' },
        { id: 'n2', kind: 'meme', content: 'derived claim', meta_json: '{}', local_meta_json: '{}' },
      ],
      arrows: [
        { id: 'a1', source_id: 'n1', target_id: 'n2', role: 'associative', type: 'stet:entails', status: 'canon', meta_json: '{}' },
      ],
    },
  })
  assert.equal(fallback.sourceKind, 'field_fallback')
  assert.equal(fallback.nodes.length, 2)
  assert.equal(fallback.edges.length, 1)
  assert.equal(fallback.nodes.find((n) => n.id === 'n2').depth, 1)
})

test('RadialHasseMemome renders interactive SVG astrolabe, walks nodes, flags chromatin, and resolves inbox items', async (t) => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  const calls = []
  let inboxState = sampleInbox()
  const flagState = []

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return flagState
    if (method === 'get_subconscious_inbox') return inboxState
    if (method === 'get_chronology_findings') return { findings: sampleMemeWeb().chronology_findings }
    if (method === 'set_memome_flag') {
      flagState.push({ target_id: params.target_id, mark_kind: params.mark_kind, polarity: params.polarity })
      return flagState[flagState.length - 1]
    }
    if (method === 'resolve_inbox_item') {
      inboxState = { unread_count: 0, surfaced_count: 0, total_returned: 0, items: [] }
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw Object.assign(new Error(`unknown ${method}`), { code: 'unknown_method' })
  }

  const RadialHasseMemome = createV8MemomeMap(React)
  const host = dom.window.document.getElementById('root')
  const root = createRoot(host)
  t.after(async () => {
    await act(async () => { root.unmount() })
    globalThis.window = prevWin
    globalThis.document = prevDoc
    dom.window.close()
  })

  await act(async () => {
    root.render(React.createElement(RadialHasseMemome, { callV8 }))
    await new Promise((r) => setTimeout(r, 25))
  })

  const click = (el) => {
    assert.ok(el, 'expected element to click')
    el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }

  assert.ok(host.querySelector('[data-stet-hasse-svg]'), 'Radial Hasse SVG renders')
  assert.ok(host.querySelector('[data-stet-hasse-rings]'), 'Concentric rings render')
  assert.equal(host.querySelectorAll('[data-stet-hasse-node]').length, 5)
  assert.equal(
    host.querySelector('[data-stet-hasse-node="m_synthesis"]').getAttribute('data-stet-hasse-diamond'),
    'true',
  )

  // Click m_synthesis -> inspector shows quotes and epigenetic controls
  await act(async () => {
    click(host.querySelector('[data-stet-hasse-node="m_synthesis"]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  const inspector = host.querySelector('[data-stet-hasse-inspector="m_synthesis"]')
  assert.ok(inspector)
  assert.match(inspector.textContent, /Walk as he walked/)

  // Click Promote -> calls set_memome_flag
  await act(async () => {
    click(host.querySelector('[data-stet-memome-flag-promote="m_synthesis"]'))
    await new Promise((r) => setTimeout(r, 25))
  })
  const flagCall = calls.find((c) => c.method === 'set_memome_flag')
  assert.ok(flagCall)
  assert.equal(flagCall.params.target_id, 'm_synthesis')
  assert.equal(flagCall.params.polarity, 'promote')

  // Dismiss crawler inbox item -> calls resolve_inbox_item
  assert.ok(host.querySelector('[data-stet-memome-inbox-item="arr_wen_1"]'))
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-dismiss="arr_wen_1"]'))
    await new Promise((r) => setTimeout(r, 25))
  })
  const resolveCall = calls.find((c) => c.method === 'resolve_inbox_item')
  assert.ok(resolveCall)
  assert.equal(resolveCall.params.arrow_id, 'arr_wen_1')
  assert.equal(resolveCall.params.action, 'dismiss')

  // Switch to Hasse Strands lens and confirm motif toggle works
  await act(async () => {
    click(host.querySelector('[data-stet-memome-lens-btn="strands"]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(host.querySelector('[data-stet-v8-memome-map]').getAttribute('data-stet-memome-lens'), 'strands')
  assert.equal(host.querySelector('[data-stet-hasse-node="motif_pair"]'), null, 'pair-motif hidden by default')
  await act(async () => {
    click(host.querySelector('[data-stet-memome-toggle-motifs]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.ok(host.querySelector('[data-stet-hasse-node="motif_pair"]'), 'pair-motif visible after toggle')
})

async function mountMemomeMap(t, { callV8, onChanged, onNotice, onError } = {}) {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  const RadialHasseMemome = createV8MemomeMap(React)
  const host = dom.window.document.getElementById('root')
  const root = createRoot(host)
  let unmounted = false
  const unmount = async () => {
    if (unmounted) return
    unmounted = true
    await act(async () => { root.unmount() })
  }
  t.after(async () => {
    await unmount()
    globalThis.window = prevWin
    globalThis.document = prevDoc
    dom.window.close()
  })

  await act(async () => {
    root.render(React.createElement(RadialHasseMemome, {
      callV8,
      onChanged,
      onNotice,
      onError,
    }))
    await new Promise((r) => setTimeout(r, 25))
  })

  const click = (el) => {
    assert.ok(el, 'expected element to click')
    el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }

  return { dom, host, click, unmount }
}

function makeInboxItem(species, findingIndex, suffix = '') {
  const fid = `node_${species}_${findingIndex}`
  const aid = `arr_${species}_${findingIndex}${suffix}`
  return {
    arrow_id: aid,
    finding_node_id: fid,
    anchor_id: 'm_synthesis',
    anchor_excerpt: 'i must walk as he walked',
    species,
    finding_kind: `${species}_finding`,
    inbox_state: 'unread',
    summary: `[${species}] finding #${findingIndex}${suffix}`,
  }
}

test('Subconscious inbox fetches limit 150, shows species filter pills + PAUSED (25/25) badge, and paginates with Show more', async (t) => {
  const calls = []
  const items = []
  // 25 distinct chiasma findings + 1 extra anchor arrow for finding #1 => 26 items, 25 distinct => PAUSED
  for (let i = 1; i <= 25; i += 1) items.push(makeInboxItem('chiasma', i))
  items.push(makeInboxItem('chiasma', 1, '_b'))
  // 24 distinct pioneer findings + 2 extra anchor arrows => 26 items, only 24 distinct => NOT PAUSED
  for (let i = 1; i <= 24; i += 1) items.push(makeInboxItem('pioneer', i))
  items.push(makeInboxItem('pioneer', 1, '_b'))
  items.push(makeInboxItem('pioneer', 2, '_b'))
  // 3 distinct wen findings
  for (let i = 1; i <= 3; i += 1) items.push(makeInboxItem('wen', i))

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, { callV8 })

  // 1. Verify get_subconscious_inbox called with limit: 150
  const inboxCall = calls.find((c) => c.method === 'get_subconscious_inbox')
  assert.ok(inboxCall, 'expected get_subconscious_inbox call')
  assert.deepEqual(inboxCall.params, { limit: 150 })

  // 2. Verify species filter pills and PAUSED badge computed over distinct findings
  const allPill = host.querySelector('[data-stet-inbox-species-filter="all"]')
  const chiasmaPill = host.querySelector('[data-stet-inbox-species-filter="chiasma"]')
  const pioneerPill = host.querySelector('[data-stet-inbox-species-filter="pioneer"]')
  const wenPill = host.querySelector('[data-stet-inbox-species-filter="wen"]')
  assert.ok(allPill && chiasmaPill && pioneerPill && wenPill)

  assert.equal(allPill.getAttribute('aria-pressed'), 'true')
  assert.equal(allPill.textContent, 'All (55)')

  assert.equal(chiasmaPill.getAttribute('aria-pressed'), 'false')
  assert.equal(chiasmaPill.getAttribute('data-stet-inbox-species-paused'), 'chiasma')
  assert.match(chiasmaPill.textContent, /chiasma \(25\/25 · PAUSED\)/)

  assert.equal(pioneerPill.getAttribute('data-stet-inbox-species-paused'), null, '24 distinct findings must not be PAUSED even with 26 items')
  assert.equal(pioneerPill.textContent, 'pioneer (24)')

  assert.equal(wenPill.getAttribute('data-stet-inbox-species-paused'), null)
  assert.equal(wenPill.textContent, 'wen (3)')

  // Batch ack label on 'all' filter
  const batchAllBtn = host.querySelector('[data-stet-inbox-batch-ack]')
  assert.ok(batchAllBtn)
  assert.equal(batchAllBtn.textContent, 'Ack 25 shown')

  // 3. Initial pagination shows 12 cards and Show more expands by 12
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 12)
  const showMore1 = host.querySelector('[data-stet-inbox-show-more]')
  assert.ok(showMore1)
  assert.equal(showMore1.textContent, 'Show more (43 remaining)')

  await act(async () => {
    click(showMore1)
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 24)
  assert.equal(host.querySelector('[data-stet-inbox-show-more]').textContent, 'Show more (31 remaining)')

  // 4. Switching species filter filters cards and resets pagination back to 12
  await act(async () => {
    click(chiasmaPill)
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelector('[data-stet-inbox-species-filter="chiasma"]').getAttribute('aria-pressed'), 'true')
  assert.equal(host.querySelector('[data-stet-inbox-species-filter="all"]').getAttribute('aria-pressed'), 'false')
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 12)
  assert.equal(host.querySelector('[data-stet-inbox-show-more]').textContent, 'Show more (14 remaining)')
  for (const card of host.querySelectorAll('[data-stet-memome-inbox-item]')) {
    assert.match(card.textContent, /\[chiasma\]/)
  }

  // Expand twice to reveal all 26 chiasma cards; Show more disappears once exhausted
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-show-more]'))
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 24)
  assert.equal(host.querySelector('[data-stet-inbox-show-more]').textContent, 'Show more (2 remaining)')

  await act(async () => {
    click(host.querySelector('[data-stet-inbox-show-more]'))
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 26)
  assert.equal(host.querySelector('[data-stet-inbox-show-more]'), null)

  // Switch to wen (3 items): shows 3 wen cards, no Show more
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-species-filter="wen"]'))
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 3)
  assert.equal(host.querySelector('[data-stet-inbox-show-more]'), null)
  for (const card of host.querySelectorAll('[data-stet-memome-inbox-item]')) {
    assert.match(card.textContent, /\[wen\]/)
  }
})

test('Per-card Ack button invokes resolve_inbox_item with action acknowledge and reloads inbox', async (t) => {
  const calls = []
  const notices = []
  let changedCount = 0
  let items = [makeInboxItem('wen', 1), makeInboxItem('pioneer', 1)]

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    if (method === 'resolve_inbox_item') {
      items = items.filter((it) => it.finding_node_id !== params.finding_node_id)
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, {
    callV8,
    onNotice: (msg) => notices.push(msg),
    onChanged: () => { changedCount += 1 },
  })

  // Initially 2 items => batch Ack visible and per-card Ack visible
  assert.ok(host.querySelector('[data-stet-inbox-batch-ack]'))
  const ackBtn = host.querySelector('[data-stet-inbox-ack="arr_wen_1"]')
  assert.ok(ackBtn, 'expected per-card Ack button')

  await act(async () => {
    click(ackBtn)
    await new Promise((r) => setTimeout(r, 25))
  })

  const resolveCalls = calls.filter((c) => c.method === 'resolve_inbox_item')
  assert.equal(resolveCalls.length, 1)
  assert.deepEqual(resolveCalls[0].params, {
    arrow_id: 'arr_wen_1',
    finding_node_id: 'node_wen_1',
    action: 'acknowledge',
  })

  const inboxCalls = calls.filter((c) => c.method === 'get_subconscious_inbox')
  assert.equal(inboxCalls.length, 2, 'reloads inbox after Ack')
  assert.deepEqual(inboxCalls[1].params, { limit: 150 })
  assert.equal(changedCount, 1)
  assert.match(notices[0] || '', /Acknowledged/i)

  // Only 1 card left => batch Ack button hidden
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 1)
  assert.equal(host.querySelector('[data-stet-inbox-batch-ack]'), null)
})

test('Batch Ack acknowledges filtered unique findings sequentially (capped at 25), shows progress, survives per-item errors, and refreshes', async (t) => {
  const calls = []
  const notices = []
  const errors = []
  let changedCount = 0

  // 27 distinct chiasma findings (with finding #1 duplicated on two arrows => 28 items) + 2 wen findings
  let items = [makeInboxItem('chiasma', 1), makeInboxItem('chiasma', 1, '_dup')]
  for (let i = 2; i <= 27; i += 1) items.push(makeInboxItem('chiasma', i))
  items.push(makeInboxItem('wen', 1), makeInboxItem('wen', 2))

  let releaseFirstAck
  const firstAckGate = new Promise((resolve) => { releaseFirstAck = resolve })
  let firstAckStarted = false

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    if (method === 'resolve_inbox_item') {
      if (!firstAckStarted) {
        firstAckStarted = true
        await firstAckGate
      }
      // Simulate transient per-item failure on finding #3; batch must continue gracefully
      if (params.finding_node_id === 'node_chiasma_3') {
        throw new Error('simulated sqlite busy on #3')
      }
      items = items.filter((it) => it.finding_node_id !== params.finding_node_id)
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, {
    callV8,
    onNotice: (msg) => notices.push(msg),
    onError: (msg) => errors.push(msg),
    onChanged: () => { changedCount += 1 },
  })

  // Filter to chiasma first
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-species-filter="chiasma"]'))
    await new Promise((r) => setTimeout(r, 10))
  })

  const batchBtn = host.querySelector('[data-stet-inbox-batch-ack]')
  assert.ok(batchBtn)
  assert.equal(batchBtn.textContent, 'Ack 25 chiasma')
  assert.equal(host.querySelector('[data-stet-inbox-species-filter="chiasma"]').getAttribute('data-stet-inbox-species-paused'), 'chiasma')

  // Start batch ack and verify in-flight progress label + disabled state
  await act(async () => {
    click(batchBtn)
    await new Promise((r) => setTimeout(r, 10))
  })
  const inFlightBtn = host.querySelector('[data-stet-inbox-batch-ack]')
  assert.equal(inFlightBtn.disabled, true)
  assert.equal(inFlightBtn.textContent, 'Acking 1/25…')

  // Release gate and wait for all 25 sequential calls + reload
  await act(async () => {
    releaseFirstAck()
    await new Promise((r) => setTimeout(r, 60))
  })

  const resolveCalls = calls.filter((c) => c.method === 'resolve_inbox_item')
  assert.equal(resolveCalls.length, 25, 'batch ack capped at 25 unique findings')
  assert.ok(resolveCalls.every((c) => c.params.action === 'acknowledge'))
  assert.ok(resolveCalls.every((c) => c.params.finding_node_id.startsWith('node_chiasma_')), 'only acknowledges filtered species')

  const ackedFindingIds = new Set(resolveCalls.map((c) => c.params.finding_node_id))
  assert.equal(ackedFindingIds.size, 25, 'deduplicates multi-anchor findings before capping at 25')
  assert.equal(ackedFindingIds.has('node_chiasma_1'), true)
  assert.equal(ackedFindingIds.has('node_chiasma_25'), true)
  assert.equal(ackedFindingIds.has('node_chiasma_26'), false, 'does not exceed 25 cap')
  assert.equal(ackedFindingIds.has('node_chiasma_27'), false)

  // Refreshes via loadMemome() + onChanged()
  const inboxCalls = calls.filter((c) => c.method === 'get_subconscious_inbox')
  assert.equal(inboxCalls.length, 2)
  assert.deepEqual(inboxCalls[1].params, { limit: 150 })
  assert.equal(changedCount, 1)
  assert.equal(errors.length, 0, 'partial per-item error reported via notice without crashing')
  assert.match(notices[0] || '', /24\/25.*1 failed/)

  // Remaining chiasma items: #3 (failed), #26, #27 => 3 items, no longer PAUSED
  const chiasmaPillAfter = host.querySelector('[data-stet-inbox-species-filter="chiasma"]')
  assert.ok(chiasmaPillAfter)
  assert.equal(chiasmaPillAfter.getAttribute('data-stet-inbox-species-paused'), null)
  assert.equal(chiasmaPillAfter.textContent, 'chiasma (3)')
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 3)

  // Wen items were untouched
  const wenPillAfter = host.querySelector('[data-stet-inbox-species-filter="wen"]')
  assert.equal(wenPillAfter.textContent, 'wen (2)')
})

test('Unmounting mid-batchAckInbox cancels remaining sequential RPCs and prevents post-unmount reloads or callbacks', async (t) => {
  const calls = []
  const notices = []
  const errors = []
  let changedCount = 0
  let items = [
    makeInboxItem('chiasma', 1),
    makeInboxItem('chiasma', 2),
    makeInboxItem('chiasma', 3),
    makeInboxItem('chiasma', 4),
  ]

  let releaseFirstAck
  const firstAckGate = new Promise((resolve) => { releaseFirstAck = resolve })
  let firstAckStarted = false

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    if (method === 'resolve_inbox_item') {
      if (!firstAckStarted) {
        firstAckStarted = true
        await firstAckGate
      }
      items = items.filter((it) => it.finding_node_id !== params.finding_node_id)
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click, unmount } = await mountMemomeMap(t, {
    callV8,
    onNotice: (msg) => notices.push(msg),
    onError: (msg) => errors.push(msg),
    onChanged: () => { changedCount += 1 },
  })

  const callsBeforeBatch = calls.length
  const batchBtn = host.querySelector('[data-stet-inbox-batch-ack]')
  assert.ok(batchBtn)

  // Start batch ack so item #1 is in-flight
  await act(async () => {
    click(batchBtn)
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(calls.filter((c) => c.method === 'resolve_inbox_item').length, 1)

  // Unmount mid-batch while item #1 is still pending, then resolve item #1
  await unmount()
  releaseFirstAck()
  await new Promise((r) => setTimeout(r, 40))

  // Subsequent sequential RPCs (#2, #3, #4) and post-unmount loadMemome RPCs must NOT fire
  assert.equal(calls.filter((c) => c.method === 'resolve_inbox_item').length, 1)
  assert.equal(calls.length, callsBeforeBatch + 1, 'no post-unmount resolve or loadMemome RPCs should fire')
  assert.equal(notices.length, 0, 'no post-unmount onNotice callback')
  assert.equal(errors.length, 0, 'no post-unmount onError callback')
  assert.equal(changedCount, 0, 'no post-unmount onChanged callback')
})

test('Same-tick double click on batch Ack starts only a single batch loop via synchronous busyRef lock', async (t) => {
  const calls = []
  const notices = []
  let changedCount = 0
  let items = [
    makeInboxItem('wen', 1),
    makeInboxItem('wen', 2),
    makeInboxItem('wen', 3),
    makeInboxItem('pioneer', 1),
  ]

  let releaseFirstAck
  const firstAckGate = new Promise((resolve) => { releaseFirstAck = resolve })
  let firstAckStarted = false

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    if (method === 'resolve_inbox_item') {
      if (!firstAckStarted) {
        firstAckStarted = true
        await firstAckGate
      }
      items = items.filter((it) => it.finding_node_id !== params.finding_node_id)
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, {
    callV8,
    onNotice: (msg) => notices.push(msg),
    onChanged: () => { changedCount += 1 },
  })

  // Filter to wen (3 items)
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-species-filter="wen"]'))
    await new Promise((r) => setTimeout(r, 10))
  })

  const batchBtn = host.querySelector('[data-stet-inbox-batch-ack]')
  assert.ok(batchBtn)
  assert.equal(batchBtn.textContent, 'Ack 3 wen')

  // Fire two clicks synchronously in the same tick before React can commit disabled state
  await act(async () => {
    click(batchBtn)
    click(batchBtn)
    await new Promise((r) => setTimeout(r, 10))
  })

  assert.equal(
    calls.filter((c) => c.method === 'resolve_inbox_item').length,
    1,
    'only one batch loop may start on same-tick double click',
  )

  await act(async () => {
    releaseFirstAck()
    await new Promise((r) => setTimeout(r, 40))
  })

  const resolveCalls = calls.filter((c) => c.method === 'resolve_inbox_item')
  assert.equal(resolveCalls.length, 3, 'exact single pass over the 3 wen items')
  assert.equal(calls.filter((c) => c.method === 'get_subconscious_inbox').length, 2)
  assert.equal(changedCount, 1)
  assert.equal(notices.length, 1)

  // Verify busyRef was released cleanly so subsequent per-card Ack succeeds
  const remainingAck = host.querySelector('[data-stet-inbox-ack="arr_pioneer_1"]')
  assert.ok(remainingAck)
  assert.equal(remainingAck.disabled, false)
  await act(async () => {
    click(remainingAck)
    await new Promise((r) => setTimeout(r, 25))
  })
  assert.equal(calls.filter((c) => c.method === 'resolve_inbox_item').length, 4)
})

test('Multi-anchor single-finding species hides redundant Ack 1 button and missing-ID card disables resolve buttons', async (t) => {
  const calls = []
  const items = [
    makeInboxItem('chiasma', 1, '_a'),
    makeInboxItem('chiasma', 1, '_b'),
    {
      anchor_id: 'm_synthesis',
      anchor_excerpt: 'i must walk as he walked',
      species: 'wen',
      finding_kind: 'wen_finding',
      inbox_state: 'unread',
      summary: '[wen] malformed item without arrow_id or finding_node_id',
    },
  ]

  const callV8 = async (method, params) => {
    calls.push({ method, params })
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') {
      return { unread_count: items.length, surfaced_count: 0, total_returned: items.length, items }
    }
    if (method === 'get_chronology_findings') return { findings: [] }
    if (method === 'resolve_inbox_item') {
      return { finding_node_id: params.finding_node_id, action: params.action }
    }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, { callV8 })

  // Across all items there is only 1 unique resolvable finding_node_id => no redundant Ack 1 button
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 3)
  assert.equal(host.querySelector('[data-stet-inbox-batch-ack]'), null)

  // Filter to chiasma: 2 anchor cards sharing 1 unique finding_node_id => no redundant Ack 1 chiasma button
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-species-filter="chiasma"]'))
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(host.querySelectorAll('[data-stet-memome-inbox-item]').length, 2)
  assert.equal(host.querySelector('[data-stet-inbox-batch-ack]'), null)

  // Filter to wen: missing-ID card disables Promote, Ack, Dismiss and cannot trigger resolve_inbox_item
  await act(async () => {
    click(host.querySelector('[data-stet-inbox-species-filter="wen"]'))
    await new Promise((r) => setTimeout(r, 10))
  })
  const promoteBtn = host.querySelector('[data-stet-inbox-promote="0"]')
  const ackBtn = host.querySelector('[data-stet-inbox-ack="0"]')
  const dismissBtn = host.querySelector('[data-stet-inbox-dismiss="0"]')
  assert.ok(promoteBtn && ackBtn && dismissBtn)
  assert.equal(promoteBtn.disabled, true)
  assert.equal(ackBtn.disabled, true)
  assert.equal(dismissBtn.disabled, true)
  await act(async () => {
    click(promoteBtn)
    click(ackBtn)
    click(dismissBtn)
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(calls.filter((c) => c.method === 'resolve_inbox_item').length, 0)
})

test('Radial Hasse performs real transitive reduction, isolates lateral/unlinked nodes on outer halo, trims edges to node rims, and preserves depth under density cap', () => {
  // 1. Transitive reduction: A -> B -> C plus redundant shortcut A -> C must elide A -> C
  const web = {
    essays: [],
    memes: [
      { id: 'a', label: 'axiom a', essays: [], thesis_of_essays: [], quotes: [] },
      { id: 'b', label: 'middle b', essays: [], thesis_of_essays: [], quotes: [] },
      { id: 'c', label: 'derived c', essays: [], thesis_of_essays: [], quotes: [] },
      { id: 'lat', label: 'lateral foil', essays: [], thesis_of_essays: [], quotes: [] },
      { id: 'iso', label: 'unlinked note', essays: [], thesis_of_essays: [], quotes: [] },
    ],
    edges: [
      { id: 'e_ab', source_id: 'a', target_id: 'b', relation: 'stet:premise_of' },
      { id: 'e_bc', source_id: 'b', target_id: 'c', relation: 'stet:entails' },
      { id: 'e_ac_shortcut', source_id: 'a', target_id: 'c', relation: 'stet:entails' },
      { id: 'e_tension', source_id: 'c', target_id: 'lat', relation: 'contradicts' },
    ],
    chronology_findings: [],
  }

  const model = buildRadialHasseModel({ memeWeb: web, lens: 'argument' })
  assert.equal(model.redundantEdgeCount, 1, 'redundant transitive shortcut A->C is elided')
  assert.equal(model.edges.some((e) => e.id === 'e_ac_shortcut'), false)
  const byId = new Map(model.nodes.map((n) => [n.id, n]))
  assert.equal(byId.get('c').isDiamond, false, 'C has only 1 independent parent after transitive reduction')
  assert.equal(byId.get('a').isAxiom, true)
  assert.equal(byId.get('lat').isAxiom, false, 'lateral-only node must not masquerade as D0 Axiom')
  assert.equal(byId.get('lat').isUnlinked, true)
  assert.equal(byId.get('lat').isLateralOnly, true)
  assert.equal(byId.get('iso').isAxiom, false)
  assert.equal(byId.get('iso').isUnlinked, true)

  const layout = computeRadialHasseLayout(model, { width: 920, height: 780 })
  assert.ok(layout.haloRadius && layout.haloRadius > layout.rings[layout.rings.length - 1].radius,
    'unlinked/lateral concepts sit on a distinct outer halo outside D0..D_max rings')
  assert.equal(layout.nodesById.get('lat').ring, -1)
  assert.equal(layout.nodesById.get('iso').ring, -1)

  // Every directed edge terminates outside the destination node circle so arrowheads are visible
  for (const edge of layout.edges) {
    const dst = layout.nodesById.get(edge.toId)
    const distToDstCenter = Math.hypot(edge.endX - dst.x, edge.endY - dst.y)
    assert.ok(
      distToDstCenter >= dst.r * 0.9,
      `edge ${edge.id} endpoint must stop outside destination node radius (${distToDstCenter} >= ${dst.r})`,
    )
  }

  // Label placement stays strictly inside viewBox and prevents overlaps
  const placements = placeRadialLabels(layout.nodes, { width: layout.width, height: layout.height })
  const boxes = [...placements.values()].map((p) => p.box)
  assert.ok(boxes.length >= 4)
  for (const b of boxes) {
    assert.ok(b.x1 >= 0 && b.x2 <= layout.width, `label x [${b.x1}, ${b.x2}] within [0, ${layout.width}]`)
    assert.ok(b.y1 >= 0 && b.y2 <= layout.height, `label y [${b.y1}, ${b.y2}] within [0, ${layout.height}]`)
  }
  for (let i = 0; i < boxes.length; i += 1) {
    for (let j = i + 1; j < boxes.length; j += 1) {
      const a = boxes[i]
      const b = boxes[j]
      const overlaps = a.x1 < b.x2 && a.x2 > b.x1 && a.y1 < b.y2 && a.y2 > b.y1
      assert.equal(overlaps, false, `placed labels ${i} and ${j} must not collide`)
    }
  }

  // 2. Density cap preserves full-graph depth so trimmed-parent derived nodes don't become fake D0 Axioms
  const capped = buildRadialHasseModel({
    memeWeb: {
      essays: [],
      memes: [
        { id: 'n0', label: 'root', essays: [], thesis_of_essays: [], quotes: [] },
        { id: 'n1', label: 'step 1', essays: [], thesis_of_essays: [], quotes: [] },
        { id: 'n2', label: 'thesis leaf', essays: [], thesis_of_essays: ['Essay'], quotes: [] },
      ],
      edges: [
        { id: 'e01', source_id: 'n0', target_id: 'n1', relation: 'stet:entails' },
        { id: 'e12', source_id: 'n1', target_id: 'n2', relation: 'stet:entails' },
      ],
      chronology_findings: [],
    },
    maxNodes: 2,
  })
  const n2 = capped.nodes.find((n) => n.id === 'n2')
  assert.ok(n2)
  assert.equal(n2.depth, 2, 'derived node retains depth 2 even if an ancestor is clipped by maxNodes')
  assert.equal(n2.isAxiom, false)
})

test('RadialHasseMemome renders at full contrast on initial load (no silent dimming) and toggles highlight on click & background clear', async (t) => {
  const callV8 = async (method) => {
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') return { unread_count: 0, surfaced_count: 0, total_returned: 0, items: [] }
    if (method === 'get_chronology_findings') return { findings: sampleMemeWeb().chronology_findings }
    throw new Error(`unexpected ${method}`)
  }

  const { host, click } = await mountMemomeMap(t, { callV8 })

  // Initial load: EVERY node is at full opacity 1 (no silent auto-selection dimming)
  const initialNodes = [...host.querySelectorAll('[data-stet-hasse-node]')]
  assert.equal(initialNodes.length, 5)
  for (const el of initialNodes) {
    assert.equal(el.getAttribute('opacity'), '1', `node ${el.getAttribute('data-stet-hasse-node')} must not be dimmed on load`)
  }
  // Outer halo renders for lateral-only node `m_old_frame`
  assert.ok(host.querySelector('[data-stet-hasse-halo]'))
  assert.equal(host.querySelector('[data-stet-hasse-node="m_old_frame"]').getAttribute('data-stet-hasse-unlinked'), 'true')

  // Clicking `m_axiom_a` pins its lineage and dims unrelated `m_old_frame`
  await act(async () => {
    click(host.querySelector('[data-stet-hasse-node="m_axiom_a"]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(host.querySelector('[data-stet-hasse-node="m_axiom_a"]').getAttribute('opacity'), '1')
  assert.equal(host.querySelector('[data-stet-hasse-node="m_old_frame"]').getAttribute('opacity'), '0.24')
  assert.ok(host.querySelector('[data-stet-memome-clear-selection]'))

  // Clicking "Show all" clears selection and restores full brightness
  await act(async () => {
    click(host.querySelector('[data-stet-memome-clear-selection]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  for (const el of host.querySelectorAll('[data-stet-hasse-node]')) {
    assert.equal(el.getAttribute('opacity'), '1')
  }
})

test('Radial-Guided Force Layout pre-fixes only a sparse backbone, lets free nodes relax, and supports click/drag to fix & unpin/release/reset', async (t) => {
  // 1. Pure physics unit checks: selective pre-fixing (never everything!)
  const model = buildRadialHasseModel({
    memeWeb: sampleMemeWeb(),
    flags: [{ target_id: 'm_axiom_a', mark_kind: 'affinity', polarity: 'promote', strength: 2.5 }],
    lens: 'argument',
  })
  const anchors = choosePrefixedAnchors(model.nodes)
  assert.ok(anchors.size >= 1 && anchors.size < model.nodes.length, `expected sparse anchors (1..${model.nodes.length - 1}), got ${anchors.size}`)
  assert.equal(anchors.has('m_axiom_a'), true, 'primary foundational axiom is pre-fixed')
  assert.equal(anchors.has('m_synthesis'), false, 'derived diamond floats freely')

  const layout = computeRadialHasseLayout(model, { width: 920, height: 780 })
  const fixedNodes = layout.nodes.filter((n) => n.fixed)
  const freeNodes = layout.nodes.filter((n) => !n.fixed)
  assert.equal(fixedNodes.length, anchors.size)
  assert.ok(freeNodes.length >= 3, 'majority of nodes float freely under force physics')

  // Fixed nodes never move during force step; free nodes respond to forces
  const anchorNode = layout.nodesById.get('m_axiom_a')
  const freeNode = layout.nodesById.get('m_synthesis')
  const origAnchor = { x: anchorNode.x, y: anchorNode.y }
  freeNode.x += 60
  freeNode.y -= 40
  const perturbedFree = { x: freeNode.x, y: freeNode.y }
  stepRadialForceLayout(layout.nodes, model.edges, {
    width: layout.width,
    height: layout.height,
    cx: layout.cx,
    cy: layout.cy,
    alpha: 0.8,
    radialGravity: true,
  })
  assert.deepEqual({ x: anchorNode.x, y: anchorNode.y }, origAnchor, 'fixed anchor stays locked during simulation tick')
  assert.ok(
    freeNode.x !== perturbedFree.x || freeNode.y !== perturbedFree.y,
    'free node moves under force springs + radial gravity',
  )

  // 2. Interactive DOM test: click fixes node, drag moves & fixes node, double-click / button unpins, Release pins frees all, Reset restores defaults
  const callV8 = async (method) => {
    if (method === 'get_meme_web') return sampleMemeWeb()
    if (method === 'get_memome_strands') return sampleStrandsReport()
    if (method === 'list_memome_flags') return []
    if (method === 'get_subconscious_inbox') return { unread_count: 0, surfaced_count: 0, total_returned: 0, items: [] }
    if (method === 'get_chronology_findings') return { findings: [] }
    throw new Error(`unexpected ${method}`)
  }

  const { dom, host, click } = await mountMemomeMap(t, { callV8 })
  const svg = host.querySelector('[data-stet-hasse-svg]')
  assert.ok(svg)
  // Provide deterministic bounding rect for JSDOM coordinate conversion during drag
  svg.getBoundingClientRect = () => ({ left: 0, top: 0, width: 920, height: 780, right: 920, bottom: 780 })

  // Initially: sparse pre-fixed anchor exists (`auto`), while derived `m_synthesis` is floating (`false`)
  const fixedInitial = [...host.querySelectorAll('[data-stet-hasse-node][data-stet-hasse-fixed="true"]')]
  assert.ok(fixedInitial.length >= 1 && fixedInitial.length < 5, 'only a subset of nodes are pre-fixed on load')
  assert.equal(host.querySelector('[data-stet-hasse-node="m_synthesis"]').getAttribute('data-stet-hasse-fixed'), 'false')

  // Clicking `m_synthesis` selects AND fixes its location (`user` pin)
  await act(async () => {
    click(host.querySelector('[data-stet-hasse-node="m_synthesis"]'))
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(host.querySelector('[data-stet-hasse-node="m_synthesis"]').getAttribute('data-stet-hasse-fixed'), 'true')
  assert.equal(host.querySelector('[data-stet-hasse-node="m_synthesis"]').getAttribute('data-stet-hasse-pin-origin'), 'user')

  // Double-clicking `m_synthesis` unpins it back to floating
  await act(async () => {
    host.querySelector('[data-stet-hasse-node="m_synthesis"]').dispatchEvent(
      new dom.window.MouseEvent('dblclick', { bubbles: true, cancelable: true }),
    )
    await new Promise((r) => setTimeout(r, 20))
  })
  assert.equal(host.querySelector('[data-stet-hasse-node="m_synthesis"]').getAttribute('data-stet-hasse-fixed'), 'false')

  // Dragging `m_mid` moves it to the drop coordinate and fixes it as a `user` pin
  const midEl = host.querySelector('[data-stet-hasse-node="m_mid"]')
  const beforeTransform = midEl.getAttribute('transform')
  await act(async () => {
    const down = new dom.window.MouseEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 200, clientY: 200 })
    midEl.dispatchEvent(down)
    const move = new dom.window.MouseEvent('pointermove', { bubbles: true, cancelable: true, clientX: 610, clientY: 510 })
    dom.window.dispatchEvent(move)
    const up = new dom.window.MouseEvent('pointerup', { bubbles: true, cancelable: true, clientX: 610, clientY: 510 })
    dom.window.dispatchEvent(up)
    await new Promise((r) => setTimeout(r, 25))
  })
  const midAfter = host.querySelector('[data-stet-hasse-node="m_mid"]')
  assert.equal(midAfter.getAttribute('data-stet-hasse-fixed'), 'true')
  assert.equal(midAfter.getAttribute('data-stet-hasse-pin-origin'), 'user')
  assert.notEqual(midAfter.getAttribute('transform'), beforeTransform)
  assert.equal(midAfter.getAttribute('transform'), 'translate(610, 510)')

  // Clicking "Release pins" releases ALL fixed nodes (both user pins and pre-fixed anchors)
  const releaseBtn = host.querySelector('[data-stet-memome-release-pins]')
  assert.ok(releaseBtn)
  await act(async () => {
    click(releaseBtn)
    await new Promise((r) => setTimeout(r, 25))
  })
  assert.equal(host.querySelectorAll('[data-stet-hasse-node][data-stet-hasse-fixed="true"]').length, 0)

  // Clicking "Reset layout" restores default pre-fixed anchors
  const resetBtn = host.querySelector('[data-stet-memome-reset-layout]')
  assert.ok(resetBtn)
  await act(async () => {
    click(resetBtn)
    await new Promise((r) => setTimeout(r, 20))
  })
  const restoredFixed = host.querySelectorAll('[data-stet-hasse-node][data-stet-hasse-fixed="true"]')
  assert.ok(restoredFixed.length >= 1 && restoredFixed.length < 5)

  // Toggling Ring gravity switches cleanly between Radial Force and Free Force
  const gravBtn = host.querySelector('[data-stet-memome-toggle-gravity]')
  assert.equal(gravBtn.getAttribute('aria-pressed'), 'true')
  await act(async () => {
    click(gravBtn)
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(host.querySelector('[data-stet-memome-toggle-gravity]').getAttribute('aria-pressed'), 'false')

  // Scrollwheel zooms in (deltaY < 0) and out (deltaY > 0), preventing default page scroll, and clamps cleanly
  const stage = host.querySelector('[data-stet-hasse-stage]')
  const zoomBtn = () => host.querySelector('[data-stet-memome-zoom-reset]')
  assert.ok(stage)
  assert.equal(zoomBtn().textContent, '100%')

  let wheelUpEvent
  await act(async () => {
    wheelUpEvent = new dom.window.WheelEvent('wheel', { bubbles: true, cancelable: true, deltaY: -120, clientX: 460, clientY: 390 })
    stage.dispatchEvent(wheelUpEvent)
    await new Promise((r) => setTimeout(r, 15))
  })
  assert.equal(wheelUpEvent.defaultPrevented, true, 'wheel event calls preventDefault so page does not scroll')
  const zoomedInPct = Number(zoomBtn().textContent.replace('%', ''))
  assert.ok(zoomedInPct > 100 && zoomedInPct <= 300, `expected zoom > 100%, got ${zoomedInPct}%`)

  await act(async () => {
    for (let i = 0; i < 6; i += 1) {
      stage.dispatchEvent(new dom.window.WheelEvent('wheel', { bubbles: true, cancelable: true, deltaY: 120, clientX: 460, clientY: 390 }))
    }
    await new Promise((r) => setTimeout(r, 15))
  })
  const zoomedOutPct = Number(zoomBtn().textContent.replace('%', ''))
  assert.ok(zoomedOutPct >= 45 && zoomedOutPct < 100, `expected zoom in [45, 100)%, got ${zoomedOutPct}%`)

  // Reset returns to 100%
  await act(async () => {
    click(zoomBtn())
    await new Promise((r) => setTimeout(r, 10))
  })
  assert.equal(zoomBtn().textContent, '100%')
})
