import { describe, expect, it } from 'vitest'
import {
  buildFieldThread,
  COMPOSER_DRAFT_BLOCK,
  draftsByDocument,
  isPrunedNode,
  liveDraftBlocks,
  normalizeFieldState,
  readerNodeBody,
} from './v8-field.js'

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
    expect(normalizeFieldState({ nodes: [null, node('a')], arrows: [null], live_projections: [] }).nodes).toEqual([node('a')])
    expect(() => normalizeFieldState({ nodes: {}, arrows: [] })).not.toThrow()
    expect(() => normalizeFieldState(null)).toThrow()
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
    expect(view.roots.map((n) => n.id)).toEqual(['root', 'other'])
    expect(view.childrenByParent.get('root').map((id) => id)).toEqual(['reply', 'merge'])
    expect(view.childrenByParent.get('other').map((id) => id)).toEqual(['merge'])
    expect(view.mergeParentsByNode.get('merge')).toEqual(['root', 'other'])
    expect(view.backlinksByNode.get('reply')[0].node_id).toBe('other')
    expect(view.backlinksByNode.get('other').some((entry) => entry.node_id === 'reply')).toBe(true)
  })

  it('keeps pruned nodes as stubs and keeps their children', () => {
    const root = node('root')
    const pruned = node('pruned', { parent_id: 'root', meta_json: '{"ui_state":"pruned"}' })
    const child = node('child', { parent_id: 'pruned' })
    const view = buildFieldThread(state([root, pruned, child]))
    expect(view.prunedIds.has('pruned')).toBe(true)
    expect(view.childrenByParent.get('pruned')).toEqual(['child'])
    expect(readerNodeBody(pruned, state([root, pruned, child]), view.prunedIds)).toBe('')
    expect(readerNodeBody(child, state([root, pruned, child]), view.prunedIds)).toBe('body of child')

    // A real pruned causal tombstone is also a prune signal.
    const tombstone = [arrow('prune', 'pruned', 'root', { status: 'pruned', weight: -1 })]
    expect(isPrunedNode(node('pruned'), tombstone)).toBe(true)
  })

  it('does not drop nodes that form a causal cycle; it exposes them as broken roots', () => {
    const a = node('a', { parent_id: 'b' })
    const b = node('b', { parent_id: 'a' })
    const view = buildFieldThread(state([a, b]))
    expect(view.cycleBroken.length).toBeGreaterThanOrEqual(1)
    expect(view.roots.length).toBeGreaterThan(0)
    expect(view.childrenByParent.get('a') || []).not.toContain('a')
  })

  it('reports live draft blocks separately from settled immutable nodes', () => {
    const value = state([node('doc')], [], [
      { doc_id: 'doc', block_id: 'block-1', kind: 'paragraph', content: 'draft', head_hash: 'h', updated_at: 5 },
      { doc_id: 'missing', block_id: 'x', kind: 'paragraph', content: 'orphan', head_hash: 'h', updated_at: 5 },
    ])
    expect(liveDraftBlocks(value)).toEqual([
      { doc_id: 'doc', block_id: 'block-1', kind: 'paragraph', content: 'draft', head_hash: 'h', updated_at: 5 },
    ])
  })

  it('groups live drafts under their document node, newest first, for the composer cards', () => {
    const value = state([node('doc'), node('kid', { parent_id: 'doc' })], [], [
      { doc_id: 'doc', block_id: 'n_0', kind: 'paragraph', content: 'older', head_hash: 'a', updated_at: 10 },
      { doc_id: 'doc', block_id: 'draft', kind: 'paragraph', content: 'newer', head_hash: 'b', updated_at: 30 },
      { doc_id: 'kid', block_id: 'n_1', kind: 'heading', content: 'child draft', head_hash: 'c', updated_at: 20 },
      { doc_id: 'missing', block_id: 'x', kind: 'paragraph', content: 'orphan', head_hash: 'd', updated_at: 99 },
    ])
    const groups = draftsByDocument(value)
    expect([...groups.keys()]).toEqual(['doc', 'kid'])
    expect(groups.get('doc').map((draft) => draft.block_id)).toEqual(['draft', 'n_0'])
    expect(groups.get('kid').map((draft) => draft.block_id)).toEqual(['n_1'])
    expect(COMPOSER_DRAFT_BLOCK).toBe('draft')
  })
})
