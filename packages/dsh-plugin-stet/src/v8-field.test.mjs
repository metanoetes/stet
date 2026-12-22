import assert from 'node:assert/strict'
import {
  buildFieldThread,
  groupArrowsByStanding,
  isPrunedNode,
  liveDraftBlocks,
  normalizeCensusDiff,
  normalizeCensusState,
  normalizeFieldState,
  parseTraceProvenance,
  readerNodeBody,
  summarizeCensusProgress,
} from './v8-field.js'

const { describe, it } = process.env.VITEST
  ? await import('vitest')
  : await import('node:test')

function node(id, extra = {}) {
  return {
    id,
    kind: 'block',
    author_pubkey: 'aa'.repeat(32),
    author_role: 'human',
    parent_id: null,
    span_start: null,
    span_end: null,
    content: `body of ${id}`,
    visibility: 'public',
    publish_after: null,
    meta_json: '{}',
    created_at: 1000,
    ...extra,
  }
}

function arrow(id, source, target, extra = {}) {
  return {
    id,
    source_id: source,
    target_id: target,
    role: 'causal',
    type: 'replies_to',
    votes: 0,
    weight: 1,
    canon_hits: 0,
    ghost_hits: 0,
    author_pubkey: 'bb'.repeat(32),
    status: 'canon',
    valid_from: 1000,
    valid_until: null,
    meta_json: '{}',
    created_at: 1000,
    ...extra,
  }
}

function state(nodes, arrows = [], live = []) {
  return normalizeFieldState({
    author_pubkey: 'cc'.repeat(32), schema_version: 8, nodes, arrows, live_projections: live,
  })
}

describe('v8 field view model', () => {
  it('normalizes the daemon payload defensively', () => {
    assert.deepEqual(
      normalizeFieldState({ nodes: [null, node('a')], arrows: [null], live_projections: [] }).nodes,
      [node('a')],
    )
    assert.doesNotThrow(() => normalizeFieldState({ nodes: {}, arrows: [] }))
    assert.throws(() => normalizeFieldState(null))
  })

  it('builds Reddit-shaped branches, multi-parent merges and associative backlinks', () => {
    const root = node('root', { created_at: 100 })
    const reply = node('reply', { parent_id: 'root', created_at: 200 })
    const merge = node('merge', { parent_id: 'root', created_at: 300 })
    const other = node('other', { created_at: 150 })
    const arrows = [
      arrow('e-merge', 'merge', 'other', { type: 'merges' }),
      arrow('e-support', 'reply', 'other', { role: 'associative', type: 'supports' }),
    ]
    const view = buildFieldThread(state([root, reply, merge, other], arrows))
    assert.deepEqual(view.roots.map((n) => n.id), ['root', 'other'])
    assert.deepEqual(view.childrenByParent.get('root').map((id) => id), ['reply', 'merge'])
    assert.deepEqual(view.childrenByParent.get('other').map((id) => id), ['merge'])
    assert.deepEqual(view.mergeParentsByNode.get('merge'), ['root', 'other'])
    assert.equal(view.backlinksByNode.get('reply')[0].node_id, 'other')
    assert.equal(view.backlinksByNode.get('other').some((entry) => entry.node_id === 'reply'), true)
  })

  it('keeps pruned nodes as stubs and keeps their children', () => {
    const root = node('root')
    const pruned = node('pruned', { parent_id: 'root', meta_json: '{"ui_state":"pruned"}' })
    const child = node('child', { parent_id: 'pruned' })
    const view = buildFieldThread(state([root, pruned, child]))
    assert.equal(view.prunedIds.has('pruned'), true)
    assert.deepEqual(view.childrenByParent.get('pruned'), ['child'])
    assert.equal(readerNodeBody(pruned, state([root, pruned, child]), view.prunedIds), '')
    assert.equal(readerNodeBody(child, state([root, pruned, child]), view.prunedIds), 'body of child')

    // A real pruned causal tombstone or local_meta_json standing is also a prune signal.
    const tombstone = [arrow('prune', 'pruned', 'root', { status: 'pruned', weight: -1 })]
    assert.equal(isPrunedNode(node('pruned'), tombstone), true)
    assert.equal(isPrunedNode(node('pruned2', { local_meta_json: '{"ui_state":"pruned"}' }), []), true)
    assert.equal(isPrunedNode(node('pruned3', { standing: 'pruned' }), []), true)
  })

  it('does not drop nodes that form a causal cycle; it exposes them as broken roots', () => {
    const a = node('a', { parent_id: 'b' })
    const b = node('b', { parent_id: 'a' })
    const view = buildFieldThread(state([a, b]))
    assert.equal(view.cycleBroken.length >= 1, true)
    assert.equal(view.roots.length > 0, true)
    assert.equal((view.childrenByParent.get('a') || []).includes('a'), false)
  })

  it('reports live draft blocks separately from settled immutable nodes', () => {
    const value = state([node('doc')], [], [
      { doc_id: 'doc', block_id: 'block-1', kind: 'paragraph', content: 'draft', head_hash: 'h', updated_at: 5 },
      { doc_id: 'missing', block_id: 'x', kind: 'paragraph', content: 'orphan', head_hash: 'h', updated_at: 5 },
    ])
    assert.deepEqual(liveDraftBlocks(value), [
      { doc_id: 'doc', block_id: 'block-1', kind: 'paragraph', content: 'draft', head_hash: 'h', updated_at: 5 },
    ])
  })

  it('parseTraceProvenance extracts stet.trace.v1 commitments and defaults to signed', () => {
    assert.deepEqual(parseTraceProvenance(null), { tier: 'signed' })
    assert.deepEqual(parseTraceProvenance(node('plain')), { tier: 'signed' })
    assert.deepEqual(
      parseTraceProvenance(node('wrong-schema', { meta_json: JSON.stringify({ trace: { schema: 'other.v0' } }) })),
      { tier: 'signed' },
    )

    const traced = node('traced-1', {
      meta_json: JSON.stringify({
        trace: {
          schema: 'stet.trace.v1',
          edit_span_ms: 482000,
          burst_count: 19,
          revision_count: 7,
          paste_ratio: 0.04,
          trace_root_hash: 'ef'.repeat(32),
        },
      }),
    })
    assert.deepEqual(parseTraceProvenance(traced), {
      tier: 'traced',
      editSpanMs: 482000,
      burstCount: 19,
      revisionCount: 7,
      pasteRatio: 0.04,
      traceRootHash: 'ef'.repeat(32),
    })

    // Also supports pre-parsed wire object `meta` and clamps out-of-range values.
    const wireNode = {
      id: 'wire-1',
      meta: {
        trace: {
          schema: 'stet.trace.v1',
          editSpanMs: -10,
          burstCount: 4.9,
          revisionCount: 2,
          pasteRatio: 1.5,
          traceRootHash: '12'.repeat(32),
        },
      },
    }
    assert.deepEqual(parseTraceProvenance(wireNode), {
      tier: 'traced',
      editSpanMs: 0,
      burstCount: 4,
      revisionCount: 2,
      pasteRatio: 1,
      traceRootHash: '12'.repeat(32),
    })
  })

  it('groupArrowsByStanding separates canon, proposed, and pruned/revoked arrows', () => {
    const c1 = arrow('c1', 'a', 'b', { status: 'canon' })
    const p1 = arrow('p1', 'a', 'c', { status: 'proposed' })
    const x1 = arrow('x1', 'b', 'c', { status: 'pruned' })
    const x2 = arrow('x2', 'c', 'a', { standing: 'revoked', status: 'canon' })
    const grouped = groupArrowsByStanding([null, c1, p1, x1, x2])
    assert.deepEqual(grouped.canon.map((a) => a.id), ['c1'])
    assert.deepEqual(grouped.proposed.map((a) => a.id), ['p1'])
    assert.deepEqual(grouped.pruned.map((a) => a.id), ['x1', 'x2'])
    assert.deepEqual(groupArrowsByStanding(null), { canon: [], proposed: [], pruned: [] })
  })

  it('summarizeCensusProgress computes per-tier counts, percentages, and seeded status', () => {
    const empty = summarizeCensusProgress({ seeded: false, prompts: [] })
    assert.equal(empty.seeded, false)
    assert.equal(empty.totalPrompts, 0)
    assert.equal(empty.answeredCount, 0)
    assert.equal(empty.completionPercent, 0)
    assert.equal(empty.tiers.length, 3)

    const prompts = [
      {
        id: 'p1',
        tier: 1,
        content: 'What earns epistemic trust?',
        options: [
          { id: 'opt1', content: 'Falsifiable predictions', preference: 'prefers' },
          { id: 'opt2', content: 'Institutional consensus' },
        ],
      },
      { id: 'p2', tier: 1, content: 'What repels you aesthetically?' },
      {
        id: 'p3',
        tier: 2,
        content: 'A belief you reversed and why',
        answers: [{ id: 'ans1', mode: 'state', content: 'Changed mind on central planning', visibility: 'staged' }],
      },
      {
        id: 'p4',
        tier: 3,
        content: 'What would you build with zero applause?',
      },
    ]
    const progress = summarizeCensusProgress({
      seeded: true,
      manifest_id: 'm_genesis_v1',
      prompts,
      votes: [{ prompt_id: 'p4', target_option_id: 'opt_inner', preference: 'prefers' }],
    })
    assert.equal(progress.seeded, true)
    assert.equal(progress.totalPrompts, 4)
    assert.equal(progress.answeredCount, 3)
    assert.equal(progress.completionPercent, 75)
    assert.equal(progress.byTier[1].total, 2)
    assert.equal(progress.byTier[1].answered, 1)
    assert.equal(progress.byTier[1].completionPercent, 50)
    assert.equal(progress.byTier[2].answered, 1)
    assert.equal(progress.byTier[3].answered, 1)
    assert.equal(progress.byTier[3].defaultVisibility, 'vault_only')

    const normalized = normalizeCensusState({ seeded: true, prompts })
    assert.equal(normalized.prompts[0].defaultVisibility, 'staged')
    assert.equal(normalized.prompts[3].defaultVisibility, 'vault_only')
  })

  it('normalizeCensusDiff normalizes shared prompts, agreements, divergences, and syntheses', () => {
    const diff = normalizeCensusDiff({
      peer_pubkey: 'dd'.repeat(32),
      shared_prompts: 6,
      agreements: [{ prompt_id: 'p1', summary: 'Both prefer falsifiability' }],
      productive_divergences: [{ prompt_id: 'p2', local: 'Minimalism', peer: 'Baroque density' }],
      synthesis_opportunities: [{ prompt_id: 'p3', rationale: 'Complementary failure modes' }],
    })
    assert.equal(diff.peerPubkey, 'dd'.repeat(32))
    assert.equal(diff.sharedPromptCount, 6)
    assert.equal(diff.agreements.length, 1)
    assert.equal(diff.divergences.length, 1)
    assert.equal(diff.synthesisOpportunities.length, 1)
  })
})
