import assert from 'node:assert/strict'
import test from 'node:test'
import { JSDOM } from 'jsdom'
import React from 'react'
import { act } from 'react'
import { createRoot } from 'react-dom/client'

import {
  buildBurstGraphModel,
  computeBurstGraphLayout,
  createV8BurstMap,
} from '../src/v8-burst-map.js'

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function sampleBurstFieldState() {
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
            dwell_p50_us: 68000,
            flight_p50_us: 112000,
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
            rollover_rate: 0.12,
            dwell_p50_us: 82000,
            flight_p50_us: 185000,
            rhythm_breaks: 3,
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
        id: 'arr_fork',
        source_id: 'burst_2',
        target_id: 'burst_1',
        role: 'causal',
        type: 'forks_from',
        status: 'canon',
        weight: 1.0,
        canon_hits: 1,
        ghost_hits: 0,
        meta_json: '{"origin":"burst_trajectory"}',
        created_at: 1200,
      },
      {
        id: 'arr_sup',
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
        id: 'arr_compiles',
        source_id: 'blk_settled_1',
        target_id: 'burst_2',
        role: 'compilation',
        type: 'compiles_from',
        status: 'canon',
        weight: 1.0,
        canon_hits: 1,
        ghost_hits: 0,
        meta_json: '{"edition":1}',
        created_at: 1300,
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

test('buildBurstGraphModel & computeBurstGraphLayout position every burst, canon/ghost #meme, and settled block in 2D', () => {
  const state = sampleBurstFieldState()
  const model = buildBurstGraphModel(state, null, 'doc_1')
  assert.equal(model.bursts.length, 2)
  assert.equal(model.bursts[0].posture, 'rollover')
  assert.equal(model.bursts[1].posture, 'friction')
  assert.equal(model.memes.length, 2)
  assert.equal(model.dpoPairs.length, 1)

  const layoutAll = computeBurstGraphLayout(model, { showGhostMemes: true, showBlocks: true })
  assert.ok(layoutAll.nodesById.has('burst_1'))
  assert.ok(layoutAll.nodesById.has('burst_2'))
  assert.ok(layoutAll.nodesById.has('meme_local'))
  assert.ok(layoutAll.nodesById.has('meme_cloud_ghost'))
  assert.ok(layoutAll.nodesById.has('blk_settled_1'))
  assert.ok(
    layoutAll.nodesById.get('burst_2').x > layoutAll.nodesById.get('burst_1').x,
    'burst trajectory advances chronologically left-to-right',
  )
  assert.ok(
    layoutAll.nodesById.get('meme_local').y > layoutAll.nodesById.get('burst_2').y,
    'semantic #meme band sits below L2 burst trajectory band',
  )

  const layoutNoGhost = computeBurstGraphLayout(model, { showGhostMemes: false, showBlocks: true })
  assert.equal(layoutNoGhost.nodesById.has('meme_cloud_ghost'), false, 'ghost toggle hides pure negative-space cut memes')
  assert.equal(layoutNoGhost.nodesById.has('meme_local'), true)
})

test('BurstSemanticMap renders interactive 2D SVG nodes/edges and inspects burst biometrics & negative-space cuts on click', async () => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>')
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  try {
    const state = sampleBurstFieldState()
    const BurstSemanticMap = createV8BurstMap(React)
    const host = dom.window.document.getElementById('root')
    const root = createRoot(host)

    await act(async () => {
      root.render(
        React.createElement(BurstSemanticMap, {
          state,
          activeDocId: 'doc_1',
          callV8: async () => ({
            doc_id: 'doc_1',
            burst_nodes: state.nodes.filter((n) => n.kind === 'snapshot'),
            meme_nodes: state.nodes.filter((n) => n.kind === 'meme'),
            block_nodes: state.nodes.filter((n) => n.kind === 'block'),
            arrows: state.arrows,
            witnesses: [
              { content_node_id: 'burst_2', arrow_id: 'arr_tag_canon', survived: true, session_day: '2026-12-23' },
              { content_node_id: 'burst_2', arrow_id: 'arr_tag_ghost', survived: false, session_day: '2026-12-23' },
            ],
            dpo_pairs: state.dpo_pairs,
            open_burst: null,
          }),
        }),
      )
    })

    const svg = host.querySelector('[data-stet-bmap-svg]')
    assert.ok(svg, '2D SVG graph canvas is rendered')
    assert.ok(svg.querySelector('[data-stet-bmap-burst-node="burst_1"]'), 'fluent rollover burst_1 is drawn in SVG')
    assert.ok(svg.querySelector('[data-stet-bmap-burst-node="burst_2"]'), 'revision friction burst_2 is drawn in SVG')
    assert.ok(svg.querySelector('[data-stet-bmap-meme-node="local sqlcipher"]'), 'surviving canon #meme hub is drawn in SVG')
    assert.ok(svg.querySelector('[data-stet-bmap-meme-node="cloud servers"]'), 'negative-space ghost #meme hub is drawn in SVG')
    assert.ok(svg.querySelector('[data-stet-bmap-edge="forks_from"]'), 'fork trajectory Bezier path is drawn')
    assert.ok(svg.querySelector('[data-stet-bmap-ghost="true"]'), 'dashed negative-space ghost edge is drawn')

    // Click burst_2 -> inspector displays full inserted text, negative-space cut text, biometric dwell/flight, and DPO pair
    await act(async () => {
      svg.querySelector('[data-stet-bmap-burst-node="burst_2"]').dispatchEvent(
        new dom.window.MouseEvent('click', { bubbles: true }),
      )
    })
    const inspectorText = host.querySelector('[data-stet-bmap-inspector]').textContent
    assert.match(inspectorText, /Burst #2 · Paragraph b_1/)
    assert.match(inspectorText, /Local SQLCipher vaults preserve rough thought/)
    assert.match(inspectorText, /negative-space cut/)
    assert.match(inspectorText, /dwell p50: 82ms/)
    assert.match(inspectorText, /burst_rewrite DPO pair/)

    await act(async () => {
      root.unmount()
    })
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
    const state = sampleBurstFieldState()
    const BurstSemanticMap = createV8BurstMap(React)
    const host = dom.window.document.getElementById('root')
    const root = createRoot(host)

    const resolvers = []
    const callV8 = (_method, params) => new Promise((resolve) => {
      resolvers.push({ params, resolve })
    })

    await act(async () => {
      root.render(React.createElement(BurstSemanticMap, { state, activeDocId: 'doc_1', callV8 }))
    })
    assert.equal(resolvers.length, 1)

    // Switch to another doc_id before the first RPC resolves
    await act(async () => {
      root.render(React.createElement(BurstSemanticMap, { state, activeDocId: 'doc_2', callV8 }))
    })
    assert.equal(resolvers.length, 2)

    // Resolve newer request (#2) first with 0 bursts, then stale request (#1) with an open_burst
    await act(async () => {
      resolvers[1].resolve({ doc_id: 'doc_2', burst_nodes: [], meme_nodes: [], block_nodes: [], arrows: [], open_burst: null })
      await Promise.resolve()
      resolvers[0].resolve({
        doc_id: 'doc_1',
        burst_nodes: [],
        meme_nodes: [],
        block_nodes: [],
        arrows: [],
        open_burst: { post_id: 'doc_2', node_id: 'b_stale', text: { inserted: 'STALE_GHOST', deleted: '' } },
      })
      await Promise.resolve()
    })
    assert.equal(host.textContent.includes('STALE_GHOST'), false, 'stale out-of-order RPC must not overwrite newer burst map state')

    await act(async () => { root.unmount() })
  } finally {
    globalThis.window = prevWin
    globalThis.document = prevDoc
  }
})
