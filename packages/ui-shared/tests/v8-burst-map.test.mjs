import assert from 'node:assert/strict'
import test from 'node:test'
import { JSDOM } from 'jsdom'
import React from 'react'
import { act } from 'react'
import { createRoot } from 'react-dom/client'

import {
  BURST_MAP_STAGE_HEIGHT_KEY,
  buildBurstGraphModel,
  computeBurstGraphLayout,
  createV8BurstMap,
} from '../src/v8-burst-map.js'

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function sampleMemeGraphFieldState() {
  return {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [
      {
        id: 'doc_1',
        kind: 'motif',
        parent_id: null,
        content: '# Sovereign Memory',
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: JSON.stringify({ essay: true, title: 'Sovereign Memory' }),
        created_at: 1000,
      },
      {
        id: 'burst_1',
        kind: 'snapshot',
        parent_id: 'doc_1',
        content: 'Cloud servers mediate rough drafts.',
        visibility: 'staged',
        meta_json: JSON.stringify({
          snapshot_role: 'l2_burst',
          burst: {
            burst_ord: 0,
            block_id: 'b_1',
            duration_ms: 1450,
            close_reason: 'pause',
            chars_inserted: 35,
            chars_deleted: 0,
            high_friction: false,
            is_revision: false,
            rollover_rate: 0.31,
            posture: 'rollover',
            inserted_text: 'Cloud servers mediate rough drafts.',
            deleted_text: '',
          },
        }),
        local_meta_json: '{"board":"burst"}',
        created_at: 1100,
      },
      {
        id: 'burst_2',
        kind: 'snapshot',
        parent_id: 'doc_1',
        content: '+ Local SQLCipher vaults preserve rough thought.  (− Cloud servers mediate rough drafts.)',
        visibility: 'staged',
        meta_json: JSON.stringify({
          snapshot_role: 'l2_burst',
          burst: {
            burst_ord: 1,
            block_id: 'b_1',
            duration_ms: 2100,
            close_reason: 'big_delete',
            chars_inserted: 46,
            chars_deleted: 35,
            high_friction: true,
            is_revision: true,
            posture: 'friction',
            inserted_text: 'Local SQLCipher vaults preserve rough thought.',
            deleted_text: 'Cloud servers mediate rough drafts.',
          },
        }),
        local_meta_json: '{"board":"burst"}',
        created_at: 1200,
      },
      {
        id: 'meme_local',
        kind: 'meme',
        parent_id: null,
        content: 'local sqlcipher',
        visibility: 'staged',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 1210,
      },
      {
        id: 'meme_cloud_ghost',
        kind: 'meme',
        parent_id: null,
        content: 'cloud servers',
        visibility: 'staged',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 1211,
      },
      {
        id: 'blk_settled_1',
        kind: 'block',
        parent_id: 'doc_1',
        content: 'Local SQLCipher vaults preserve rough thought.',
        visibility: 'public',
        meta_json: JSON.stringify({
          settled_from: { doc_id: 'doc_1', block_id: 'b_1', edition: 1 },
          trace: { schema: 'stet.trace.v1', burst_count: 2 },
        }),
        local_meta_json: '{}',
        created_at: 1300,
      },
    ],
    arrows: [
      {
        id: 'arr_sup_burst',
        source_id: 'burst_2',
        target_id: 'burst_1',
        role: 'associative',
        type: 'supersedes',
        status: 'canon',
        weight: 1.0,
        canon_hits: 1,
        ghost_hits: 0,
        meta_json: '{"origin":"burst_rewrite"}',
        created_at: 1201,
      },
      {
        id: 'arr_tag_old_burst',
        source_id: 'burst_1',
        target_id: 'meme_cloud_ghost',
        role: 'associative',
        type: 'tagged_with',
        status: 'proposed',
        weight: 0.25,
        canon_hits: 1,
        ghost_hits: 0,
        meta_json: '{"origin":"burst_concept","survived":true}',
        created_at: 1105,
      },
      {
        id: 'arr_tag_canon',
        source_id: 'burst_2',
        target_id: 'meme_local',
        role: 'associative',
        type: 'tagged_with',
        status: 'proposed',
        weight: 0.25,
        canon_hits: 1,
        ghost_hits: 0,
        meta_json: '{"origin":"burst_concept","survived":true}',
        created_at: 1202,
      },
      {
        id: 'arr_tag_ghost',
        source_id: 'burst_2',
        target_id: 'meme_cloud_ghost',
        role: 'associative',
        type: 'tagged_with',
        status: 'proposed',
        weight: 0.25,
        canon_hits: 0,
        ghost_hits: 1,
        meta_json: '{"origin":"negative_space_cut","survived":false}',
        created_at: 1203,
      },
      {
        id: 'arr_meme_supersedes',
        source_id: 'meme_local',
        target_id: 'meme_cloud_ghost',
        role: 'associative',
        type: 'supersedes',
        status: 'proposed',
        weight: 0.6,
        canon_hits: 0,
        ghost_hits: 0,
        rationale: 'kept #local sqlcipher superseded deleted #cloud servers',
        meta_json: '{"origin":"burst_rewrite_supersedes"}',
        created_at: 1204,
      },
    ],
    dpo_pairs: [
      {
        id: 'dpo_1',
        meme_or_node_id: 'burst_2',
        prompt_context: 'block:b_1 burst:2',
        preferred_text: 'Local SQLCipher vaults preserve rough thought.',
        rejected_text: 'Cloud servers mediate rough drafts.',
        signal_source: 'burst_rewrite',
      },
    ],
  }
}

test('buildBurstGraphModel & computeBurstGraphLayout build a pure #meme graph with ghost memes and [deleted] <-- supersedes -- [kept]', () => {
  const state = sampleMemeGraphFieldState()
  const model = buildBurstGraphModel(state, null, 'doc_1')

  // Only #meme nodes populate the graph (no bursts, blocks, or turns as canvas nodes)
  assert.equal(model.memes.length, 2)
  const kept = model.memes.find((m) => m.id === 'meme_local')
  const ghost = model.memes.find((m) => m.id === 'meme_cloud_ghost')
  assert.equal(kept.status, 'kept')
  assert.equal(ghost.status, 'ghost')
  assert.equal(ghost.isPureGhost, true)
  assert.equal(ghost.isSuperseded, true)

  // `[deleted version] <-- supersedes -- [kept version]` edge (`source = kept`, `target = deleted`)
  const sup = model.edges.find((e) => e.type === 'supersedes')
  assert.ok(sup, 'supersedes edge between kept and deleted meme is present')
  assert.equal(sup.sourceId, 'meme_local')
  assert.equal(sup.targetId, 'meme_cloud_ghost')

  // Layout puts deleted/ghost version left of kept version so the supersedes arrow points left
  const layoutAll = computeBurstGraphLayout(model, { showGhostMemes: true })
  assert.equal(layoutAll.nodes.length, 2, 'only meme nodes are positioned in layout')
  assert.equal(layoutAll.nodesById.has('burst_1'), false)
  assert.equal(layoutAll.nodesById.has('blk_settled_1'), false)
  assert.ok(layoutAll.nodesById.has('meme_local'))
  assert.ok(layoutAll.nodesById.has('meme_cloud_ghost'))
  assert.ok(
    layoutAll.nodesById.get('meme_cloud_ghost').x < layoutAll.nodesById.get('meme_local').x,
    'deleted version sits left of kept version: [deleted] <-- supersedes -- [kept]',
  )
  assert.equal(layoutAll.edges.length, 1)
  assert.equal(layoutAll.edges[0].label, 'supersedes')

  // Hiding ghosts hides pure negative-space ghost memes and their incident supersedes edge
  const layoutNoGhost = computeBurstGraphLayout(model, { showGhostMemes: false })
  assert.equal(layoutNoGhost.nodesById.has('meme_cloud_ghost'), false)
  assert.equal(layoutNoGhost.nodesById.has('meme_local'), true)
  assert.equal(layoutNoGhost.edges.length, 0)
})

test('buildBurstGraphModel infers [deleted] <-- supersedes -- [kept] on legacy rewrite bursts lacking persisted meme arrows', () => {
  const state = sampleMemeGraphFieldState()
  // Strip persisted meme->meme supersedes arrow to simulate pre-existing vault bursts
  state.arrows = state.arrows.filter((a) => a.id !== 'arr_meme_supersedes')

  const model = buildBurstGraphModel(state, null, 'doc_1')
  const sup = model.edges.find((e) => e.type === 'supersedes')
  assert.ok(sup, 'inferred supersedes edge bridges kept meme -> deleted ghost meme')
  assert.equal(sup.sourceId, 'meme_local')
  assert.equal(sup.targetId, 'meme_cloud_ghost')
  assert.equal(sup.inferred, true)
})

test('BurstSemanticMap renders pure #meme SVG with visible supersedes label, zero initial dimming, provenance inspector, and horizontal resize bar', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>')
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  try {
    const state = sampleMemeGraphFieldState()
    const storageMap = new Map()
    const storage = {
      getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
      setItem: (k, v) => { storageMap.set(k, String(v)) },
    }
    const attested = []
    const BurstSemanticMap = createV8BurstMap(React)
    const host = dom.window.document.getElementById('root')
    const root = createRoot(host)

    await act(async () => {
      root.render(
        React.createElement(BurstSemanticMap, {
          state,
          activeDocId: 'doc_1',
          sessionId: 'sess_meme_graph',
          panelMode: true,
          storage,
          callV8: async (method, params) => {
            if (method === 'attest_arrow') {
              attested.push(params)
              return { ok: true }
            }
            if (method === 'get_session_turns') {
              return { session_id: 'sess_meme_graph', nodes: [], arrows: [] }
            }
            if (method === 'burst_graph') {
              return {
                doc_id: 'doc_1',
                burst_nodes: state.nodes.filter((n) => n.kind === 'snapshot'),
                meme_nodes: state.nodes.filter((n) => n.kind === 'meme'),
                block_nodes: state.nodes.filter((n) => n.kind === 'block'),
                arrows: state.arrows,
                witnesses: [
                  { content_node_id: 'burst_2', arrow_id: 'arr_tag_canon', survived: true, session_day: '2026-12-31' },
                  { content_node_id: 'burst_2', arrow_id: 'arr_tag_ghost', survived: false, session_day: '2026-12-31' },
                ],
                dpo_pairs: state.dpo_pairs,
                open_burst: null,
              }
            }
            return null
          },
        }),
      )
      await new Promise((r) => setTimeout(r, 30))
    })

    const svg = host.querySelector('[data-stet-bmap-svg]')
    assert.ok(svg, '2D Meme Graph SVG renders')
    assert.ok(svg.querySelector('[data-stet-bmap-meme-node="local sqlcipher"]'), 'kept #meme node renders')
    assert.ok(svg.querySelector('[data-stet-bmap-meme-node="cloud servers"]'), 'ghost #meme node renders')
    assert.equal(svg.querySelector('[data-stet-bmap-burst-node]'), null, 'burst nodes are never drawn on meme graph')
    assert.equal(svg.querySelector('[data-stet-bmap-turn-node]'), null, 'turn nodes are never drawn on meme graph')
    assert.ok(svg.querySelector('[data-stet-bmap-edge="supersedes"]'), 'supersedes edge renders')
    assert.match(svg.textContent, /supersedes/, 'supersedes relation label renders directly on edge')

    // Zero initial dimming on open (both nodes at full opacity)
    assert.equal(svg.querySelector('[data-stet-bmap-meme-node="local sqlcipher"]').getAttribute('opacity'), '1')
    assert.equal(svg.querySelector('[data-stet-bmap-meme-node="cloud servers"]').getAttribute('opacity'), '1')

    // Click ghost meme -> inspector shows ghost status, superseded-by link, and deleted text provenance
    await act(async () => {
      svg.querySelector('[data-stet-bmap-meme-node="cloud servers"]').dispatchEvent(
        new dom.window.MouseEvent('click', { bubbles: true }),
      )
    })
    const inspectorText = host.querySelector('[data-stet-bmap-inspector]').textContent
    assert.match(inspectorText, /#cloud servers/)
    assert.match(inspectorText, /superseded by ← #local sqlcipher/)
    assert.match(inspectorText, /Cloud servers mediate rough drafts/)

    // Click kept meme -> inspector shows supersedes -> #cloud servers and kept text provenance
    await act(async () => {
      svg.querySelector('[data-stet-bmap-meme-node="local sqlcipher"]').dispatchEvent(
        new dom.window.MouseEvent('click', { bubbles: true }),
      )
    })
    const keptInsp = host.querySelector('[data-stet-bmap-inspector]').textContent
    assert.match(keptInsp, /supersedes → #cloud servers/)
    assert.match(keptInsp, /Local SQLCipher vaults preserve rough thought/)

    // Click ✓ attest button on proposed supersedes arrow
    const attestBtn = Array.from(host.querySelectorAll('[data-stet-bmap-inspector] button'))
      .find((b) => b.textContent.trim() === '✓')
    assert.ok(attestBtn, 'proposed supersedes arrow exposes 1-click attest button')
    await act(async () => {
      attestBtn.click()
      await new Promise((r) => setTimeout(r, 15))
    })
    assert.equal(attested.length, 1)
    assert.equal(attested[0].arrow_id, 'arr_meme_supersedes')

    // Clicking SVG canvas background clears selection
    await act(async () => {
      svg.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true }))
    })
    assert.equal(host.querySelector('[data-stet-bmap-inspector]').getAttribute('data-stet-bmap-inspector'), 'overview')

    // Horizontal resize bar: drag down by +120px, verify stage height updates & persists
    const stageEl = host.querySelector('[data-stet-bmap-stage]')
    const resizeBar = host.querySelector('[data-stet-bmap-resize-bar]')
    assert.ok(stageEl && resizeBar, 'horizontal resize bar renders below stage')
    assert.equal(resizeBar.getAttribute('aria-orientation'), 'horizontal')
    assert.equal(stageEl.style.height, '340px')

    await act(async () => {
      resizeBar.dispatchEvent(new dom.window.MouseEvent('mousedown', { bubbles: true, cancelable: true, button: 0, clientY: 300 }))
      dom.window.dispatchEvent(new dom.window.MouseEvent('mousemove', { bubbles: true, clientY: 420 }))
      dom.window.dispatchEvent(new dom.window.MouseEvent('mouseup', { bubbles: true, clientY: 420 }))
    })
    assert.equal(stageEl.style.height, '460px')
    assert.equal(storageMap.get(BURST_MAP_STAGE_HEIGHT_KEY), '460')

    await act(async () => {
      resizeBar.dispatchEvent(new dom.window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'ArrowUp' }))
    })
    assert.equal(stageEl.style.height, '436px')
    await act(async () => {
      resizeBar.dispatchEvent(new dom.window.MouseEvent('dblclick', { bubbles: true }))
    })
    assert.equal(stageEl.style.height, '340px')

    await act(async () => { root.unmount() })
  } finally {
    globalThis.window = prevWin
    globalThis.document = prevDoc
  }
})

test('BurstSemanticMap discards stale out-of-order burst_graph RPC responses', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>')
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  try {
    const state = sampleMemeGraphFieldState()
    const BurstSemanticMap = createV8BurstMap(React)
    const host = dom.window.document.getElementById('root')
    const root = createRoot(host)

    const resolvers = []
    const callV8 = (method, params) => {
      if (method !== 'burst_graph') return Promise.resolve(null)
      return new Promise((resolve) => {
        resolvers.push({ params, resolve })
      })
    }

    await act(async () => {
      root.render(React.createElement(BurstSemanticMap, { state, activeDocId: 'doc_1', callV8 }))
    })
    assert.equal(resolvers.length, 1)

    await act(async () => {
      root.render(React.createElement(BurstSemanticMap, { state, activeDocId: 'doc_2', callV8 }))
    })
    assert.equal(resolvers.length, 2)

    await act(async () => {
      resolvers[1].resolve({ doc_id: 'doc_2', burst_nodes: [], meme_nodes: [], block_nodes: [], arrows: [], open_burst: null })
      await Promise.resolve()
      resolvers[0].resolve({
        doc_id: 'doc_1',
        burst_nodes: [],
        meme_nodes: [{ id: 'meme_stale', kind: 'meme', content: 'stale_ghost_meme', meta_json: '{}', created_at: 10 }],
        block_nodes: [],
        arrows: [],
        open_burst: null,
      })
      await Promise.resolve()
    })
    assert.equal(host.textContent.includes('stale_ghost_meme'), false, 'stale out-of-order RPC must not overwrite newer meme graph state')

    await act(async () => { root.unmount() })
  } finally {
    globalThis.window = prevWin
    globalThis.document = prevDoc
  }
})

test('BurstSemanticMap isolates unbound session threads from unrelated drafts and surfaces rejected-turn ghost memes', () => {
  const state = sampleMemeGraphFieldState()
  const sessionTurns = {
    session_id: 'sess_unbound',
    nodes: [
      {
        id: 'turn_a1',
        kind: 'turn_assistant',
        content: 'Try a centralized orchestrator.',
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 100,
      },
      {
        id: 'turn_u2',
        kind: 'turn_user',
        content: 'No, keep it local peer-to-peer.',
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 200,
      },
      {
        id: 'meme_central',
        kind: 'meme',
        content: 'centralized orchestrator',
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 101,
      },
      {
        id: 'meme_p2p',
        kind: 'meme',
        content: 'local peer-to-peer',
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 201,
      },
    ],
    arrows: [
      {
        id: 'arr_rej',
        source_id: 'turn_u2',
        target_id: 'turn_a1',
        role: 'preference',
        type: 'rejects',
        status: 'canon',
        meta_json: '{}',
        created_at: 200,
      },
      {
        id: 'arr_t1',
        source_id: 'turn_a1',
        target_id: 'meme_central',
        role: 'associative',
        type: 'tagged_with',
        status: 'proposed',
        meta_json: '{}',
        created_at: 102,
      },
      {
        id: 'arr_t2',
        source_id: 'turn_u2',
        target_id: 'meme_p2p',
        role: 'associative',
        type: 'tagged_with',
        status: 'proposed',
        meta_json: '{}',
        created_at: 202,
      },
    ],
  }

  // docId = null with sessionTurns: must NOT pull in unrelated doc_1 memes from fieldState
  const model = buildBurstGraphModel(state, null, null, sessionTurns)
  const ids = model.memes.map((m) => m.id).sort()
  assert.deepEqual(ids, ['meme_central', 'meme_p2p'])
  assert.equal(model.memes.find((m) => m.id === 'meme_central').status, 'ghost')
  const sup = model.edges.find((e) => e.type === 'supersedes')
  assert.ok(sup, 'rejected turn meme is superseded by user refinement meme')
  assert.equal(sup.sourceId, 'meme_p2p')
  assert.equal(sup.targetId, 'meme_central')
})

test('BurstSemanticMap exposes inline Extractor LLM picker and ⚡ Extract manual batch trigger', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>')
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  try {
    const state = sampleMemeGraphFieldState()
    const calls = []
    let activeCompileRoute = ''
    const BurstSemanticMap = createV8BurstMap(React)
    const host = dom.window.document.getElementById('root')
    const root = createRoot(host)

    await act(async () => {
      root.render(
        React.createElement(BurstSemanticMap, {
          state,
          activeDocId: 'doc_1',
          sessionId: 'sess_llm_pick',
          panelMode: true,
          callV8: async (method, params) => {
            calls.push({ method, params })
            if (method === 'list_available_models') {
              return {
                providers: [
                  {
                    id: 'deepseek',
                    name: 'DeepSeek',
                    models: [{ id: 'deepseek-chat', route: 'deepseek/deepseek-chat' }],
                  },
                ],
                model_routing: {
                  config: activeCompileRoute ? { compile: { route: activeCompileRoute, enabled: true } } : {},
                  effective: activeCompileRoute ? { compile: { route: activeCompileRoute, enabled: true } } : {},
                },
              }
            }
            if (method === 'set_model_routing') {
              activeCompileRoute = params.compile?.route || ''
              return {
                config: { compile: params.compile },
                effective: { compile: { route: activeCompileRoute, enabled: true } },
              }
            }
            if (method === 'compile_meme_graph') {
              if (!activeCompileRoute) return { action: 'NO_MODEL', reason: 'no_compile_model_configured', wrote: 0 }
              return { action: 'COMPILE', wrote: 2, model: activeCompileRoute }
            }
            if (method === 'get_session_turns') return { session_id: 'sess_llm_pick', nodes: [], arrows: [] }
            if (method === 'burst_graph') {
              return {
                doc_id: 'doc_1',
                burst_nodes: state.nodes.filter((n) => n.kind === 'snapshot'),
                meme_nodes: state.nodes.filter((n) => n.kind === 'meme'),
                block_nodes: state.nodes.filter((n) => n.kind === 'block'),
                arrows: state.arrows,
                witnesses: [],
                dpo_pairs: [],
                open_burst: null,
              }
            }
            return null
          },
        }),
      )
      await new Promise((r) => setTimeout(r, 30))
    })

    // Clicking ⚡ Extract with no model configured opens the inline model picker
    await act(async () => {
      host.querySelector('[data-stet-bmap-compile]').click()
      await new Promise((r) => setTimeout(r, 20))
    })
    assert.ok(host.querySelector('[data-stet-bmap-model-picker]'), 'inline model picker opens when no compile LLM is set')

    // Pick deepseek/deepseek-chat from dropdown -> persists via set_model_routing
    const select = host.querySelector('[data-stet-bmap-model-select]')
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLSelectElement.prototype, 'value').set.call(select, 'deepseek/deepseek-chat')
      select.dispatchEvent(new dom.window.Event('change', { bubbles: true }))
      await new Promise((r) => setTimeout(r, 20))
    })
    assert.ok(calls.some((c) => c.method === 'set_model_routing' && c.params?.compile?.route === 'deepseek/deepseek-chat'))
    assert.match(host.querySelector('[data-stet-bmap-model-toggle]').textContent, /deepseek-chat/)

    // Clicking ⚡ Extract now runs compile_meme_graph and shows extracted count
    await act(async () => {
      host.querySelector('[data-stet-bmap-compile]').click()
      await new Promise((r) => setTimeout(r, 25))
    })
    assert.match(host.querySelector('[data-stet-bmap-compile-note]').textContent, /Extracted 2 meme links via deepseek\/deepseek-chat/)

    await act(async () => { root.unmount() })
  } finally {
    globalThis.window = prevWin
    globalThis.document = prevDoc
  }
})
