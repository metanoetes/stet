import { describe, expect, it } from 'vitest'
import {
  buildFieldThread,
  buildParagraphMarginAttachments,
  COMPOSER_DRAFT_BLOCK,
  draftsByDocument,
  extractVerbatimExcerpt,
  formatProvenanceBadge,
  isDshTurnNode,
  isPrunedNode,
  liveDraftBlocks,
  MARGIN_ATTACHMENT_TYPES,
  normalizeFieldState,
  readerNodeBody,
  splitDshFieldState,
  verifyPeerQuoteSubstring,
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

  it('breaks causal cycles reachable from a root so tree traversal stays strictly acyclic', () => {
    const root = node('root', { created_at: 100 })
    const a = node('a', { parent_id: 'root', created_at: 200 })
    const b = node('b', { parent_id: 'a', created_at: 300 })
    const arrows = [
      arrow('back-edge', 'a', 'b', { type: 'replies_to' }), // makes b -> a while a -> b already exists
    ]
    const view = buildFieldThread(state([root, a, b], arrows))
    expect(view.cycleBroken.length).toBeGreaterThanOrEqual(1)
    expect(view.roots.map((n) => n.id)).toEqual(['root'])
    // Verify DFS from every root terminates cleanly with no back-edge
    const visiting = new Set()
    const dfs = (id) => {
      expect(visiting.has(id)).toBe(false)
      visiting.add(id)
      for (const cid of view.childrenByParent.get(id) || []) dfs(cid)
      visiting.delete(id)
    }
    for (const r of view.roots) dfs(r.id)
  })

  it('classifies all turn_user/turn_assistant nodes as chat turns and preserves server console counts', () => {
    const cliPrompt = node('p1', { kind: 'turn_user', content: 'Captured CLI prompt', meta_json: '{}' })
    const cliReply = node('r1', { kind: 'turn_assistant', content: 'Assistant turn', meta_json: '{}' })
    const block = node('b1', { kind: 'block', content: 'Crafted note' })
    expect(isDshTurnNode(cliPrompt)).toBe(true)
    expect(isDshTurnNode(cliReply)).toBe(true)
    expect(isDshTurnNode(block)).toBe(false)

    const split = splitDshFieldState(normalizeFieldState({
      author_pubkey: 'cc'.repeat(32),
      schema_version: 8,
      scoped: 'console',
      counts: { dsh_turn_count: 420, burst_count: 15, total_matching_nodes: 1, total_matching_arrows: 0 },
      nodes: [block],
      arrows: [],
    }), false, false)
    expect(split.dshTurnCount).toBe(420)
    expect(split.burstCount).toBe(15)
    expect(split.state.nodes.map((n) => n.id)).toEqual(['b1'])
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

  it('builds typed AI, CROSSOVER (homology/fault_line), and SELF_ECHO paragraph margin attachments with verified verbatim peer quotes', () => {
    const peerText = 'Autonomous summarization removes the productive friction that forces clear prose.'
    const s = normalizeFieldState({
      author_pubkey: 'aa'.repeat(32),
      schema_version: 8,
      nodes: [
        node('doc1', { kind: 'motif', content: '# Friction\n\nProductive friction sharpens prose.' }),
        node('meme1', { kind: 'meme', content: 'productive friction' }),
        node('old_blk', {
          parent_id: 'doc1',
          content: 'Superseded draft: friction slows writing without helping prose.',
          meta_json: JSON.stringify({ settled_from: { block_id: 'b_1', edition: 1 } }),
        }),
      ],
      arrows: [
        arrow('a_tag', 'doc1', 'meme1', { role: 'associative', type: 'tagged_with', canon_hits: 2 }),
        arrow('a_sup', 'doc1', 'old_blk', { role: 'associative', type: 'supersedes' }),
      ],
      live_projections: [
        { doc_id: 'doc1', block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Friction', head_hash: 'h', updated_at: 10 },
        { doc_id: 'doc1', block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: 'Productive friction sharpens prose.', head_hash: 'h', updated_at: 20 },
      ],
      margin_cards: [
        { card_id: 'c1', node_id: 'doc1', target_block_id: 'b_1', action: 'COMMENT', body: 'Nice claim.', status: 'proposed', model: 'deepseek-chat' },
      ],
    })
    const peerSlices = [
      {
        slice_id: 'bob',
        label: 'bob',
        peer_pubkey: 'ee'.repeat(32),
        trust: 'untrusted_peer',
        memes: ['productive friction'],
        nodes: [{ id: 'p1', kind: 'block', author_pubkey: 'ee'.repeat(32), content: peerText, memes: ['productive friction'] }],
        arrows: [],
      },
    ]
    const result = buildParagraphMarginAttachments({
      docId: 'doc1',
      blocks: s.live_projections,
      state: s,
      peerSlices,
      superpositions: { bob: { cross_slice_diff: { constructive_memes: ['productive friction'], fault_lines: ['#productive friction'] } } },
      activeMemes: [{ label: 'productive friction' }],
    })
    const b1Items = result.byBlock.get('b_1')
    expect(b1Items.map((i) => i.type).sort()).toEqual([
      MARGIN_ATTACHMENT_TYPES.AI,
      MARGIN_ATTACHMENT_TYPES.CROSSOVER,
      MARGIN_ATTACHMENT_TYPES.SELF_ECHO,
    ])
    const xover = b1Items.find((i) => i.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER)
    expect(xover.subtype).toBe('fault_line')
    expect(xover.provenance_badge).toBe('[peer: @bob]')
    expect(verifyPeerQuoteSubstring(xover.peer_quote, peerText).verified).toBe(true)
    expect(extractVerbatimExcerpt(peerText, 48).length).toBeLessThanOrEqual(48)
    expect(verifyPeerQuoteSubstring(extractVerbatimExcerpt(peerText, 48), peerText).verified).toBe(true)
    expect(formatProvenanceBadge({ trust: 'untrusted_peer', peerLabel: 'bob' })).toBe('[peer: @bob]')
    expect(formatProvenanceBadge({ authorRole: 'human' })).toBe('[your canon]')
    expect(formatProvenanceBadge({ authorRole: 'bot', model: 'gpt-5' })).toBe('[bot: gpt-5]')

    // Inhibiting (b_1 / productive friction) suppresses the crossover immediately
    const inhibited = buildParagraphMarginAttachments({
      docId: 'doc1',
      blocks: s.live_projections,
      state: s,
      peerSlices,
      inhibitedLoci: new Set(['b_1::productive friction']),
      activeMemes: [{ label: 'productive friction' }],
    })
    expect(inhibited.byBlock.get('b_1').some((i) => i.type === MARGIN_ATTACHMENT_TYPES.CROSSOVER)).toBe(false)
  })
})
