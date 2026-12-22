import assert from 'node:assert/strict'
import test from 'node:test'

import { createStetArrowTools, createStetReadTools } from '../host/arrow-tools.js'

const proposed = {
  edge_id: 'e_1',
  source_post_id: 'p_a',
  target_post_id: 'p_b',
  edge_type: 'next',
  author_pubkey: 'b'.repeat(64),
  rationale: 'read order',
  status: 'proposed',
  created_at: 1,
  votes: { up: 0, down: 0, score: 0, mine: 0 },
  walks: { out: 0, in: 0, total: 0 },
}

test('stet_link is the only agent Arrow writer and calls proposeEdge', async () => {
  const calls = []
  const tools = createStetArrowTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: true, value: proposed }
  })

  assert.deepEqual(tools.map((tool) => tool.name), ['stet_link'])
  const [tool] = tools
  assert.equal(tool.host, 'independent')
  assert.deepEqual(tool.parameters.required, ['source_post_id', 'target_post_id', 'edge_type'])
  assert.deepEqual(tool.parameters.properties.edge_type.enum, ['subtag_of', 'next', 'starts'])
  assert.doesNotMatch(tool.description, /\btag\b/, 'the dissolved tag Arrow is not offered')
  assert.match(tool.description, /subtag_of/)
  assert.equal(tool.output.schema.type, 'object')

  const value = await tool.execute({
    source_post_id: 'p_a',
    target_post_id: 'p_b',
    edge_type: 'next',
    rationale: 'read order',
  })
  assert.deepEqual(value, proposed)
  assert.deepEqual(calls, [{
    method: 'proposeEdge',
    params: {
      source_post_id: 'p_a',
      target_post_id: 'p_b',
      edge_type: 'next',
      rationale: 'read order',
    },
  }])
})

test('stet_link omits an absent rationale and surfaces the host error code', async () => {
  const calls = []
  const tools = createStetArrowTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: false, error: { code: 'post_not_found', message: 'post not found: p_missing' } }
  })
  await assert.rejects(
    () => tools[0].execute({ source_post_id: 'p_a', target_post_id: 'p_missing', edge_type: 'subtag_of' }),
    (error) => error.code === 'post_not_found' && /post not found/.test(error.message),
  )
  assert.deepEqual(calls[0], {
    method: 'proposeEdge',
    params: { source_post_id: 'p_a', target_post_id: 'p_missing', edge_type: 'subtag_of' },
  })
})

test('stet_link surfaces the store conflict and privacy codes unchanged', async () => {
  for (const code of ['edge_conflict', 'vault_only']) {
    const tools = createStetArrowTools(async () => ({
      ok: false,
      error: { code, message: 'refused: ' + code },
    }))
    await assert.rejects(
      () => tools[0].execute({ source_post_id: 'p_a', target_post_id: 'p_b', edge_type: 'next' }),
      (error) => error.code === code && error.message === 'refused: ' + code,
    )
  }
})

// What the host's `agentState` returns: the store already dropped the private subtree and the
// pruned post, and the Arrows touching them. The read tools must never go around it via `state`.
const agentState = {
  author_pubkey: 'a'.repeat(64),
  active_profile: 'summoned',
  posts: [
    {
      post_id: 'p_a', parent_post_id: null, visibility: 'canon', created_at: 20,
      nodes: [{ text: 'Alpha first line' }],
    },
    {
      post_id: 'p_b', parent_post_id: 'p_a', visibility: 'canon', created_at: 10,
      nodes: [{ text: 'Beta\nsecond line' }],
    },
  ],
  edges: [
    proposed,
    { ...proposed, edge_id: 'e_2', source_post_id: 'p_b', target_post_id: 'p_a', edge_type: 'subtag_of', status: 'canon' },
  ],
}

const readState = {
  posts: [
    ...agentState.posts,
    { post_id: 'p_c', parent_post_id: null, visibility: 'pruned', created_at: 30, nodes: [] },
    { post_id: 'p_secret', parent_post_id: null, visibility: 'canon', vault_only: true, created_at: 40, nodes: [{ text: 'private' }] },
  ],
  edges: [
    ...agentState.edges,
    { ...proposed, edge_id: 'e_3', source_post_id: 'p_c', target_post_id: 'p_a', edge_type: 'next', status: 'proposed' },
    { ...proposed, edge_id: 'e_4', source_post_id: 'p_a', target_post_id: 'p_secret', edge_type: 'subtag_of', status: 'canon', rationale: 'private rationale' },
  ],
}

test('stet_posts reads agentState, never the unfiltered state', async () => {
  const calls = []
  const tools = createStetReadTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: true, value: method === 'agentState' ? agentState : readState }
  })
  const posts = tools.find((tool) => tool.name === 'stet_posts')
  assert.ok(posts)

  const found = await posts.execute({ query: 'alpha' })
  assert.deepEqual(calls[0], { method: 'agentState', params: {} })
  assert.equal(found.total, 1)
  assert.equal(found.truncated, false)
  assert.equal(found.posts[0].post_id, 'p_a')
  assert.equal(found.posts[0].parent_post_id, null)
  assert.equal(found.posts[0].excerpt, 'Alpha first line')
  assert.equal('nodes' in found.posts[0], false)

  const limited = await posts.execute({ limit: 1 })
  assert.equal(limited.total, 2)
  assert.equal(limited.truncated, true)
  assert.equal(limited.posts.length, 1)
  assert.equal(limited.posts[0].post_id, 'p_b', 'creation order puts p_b first')
  await assert.rejects(() => posts.execute({ limit: 0 }), /limit/)

  // The tool is a pass-through over the export projection: nothing private or pruned can appear
  // because it never asks for `state`.
  const all = await posts.execute({})
  assert.deepEqual(all.posts.map((post) => post.post_id), ['p_b', 'p_a'])
  assert.ok(calls.every((call) => call.method === 'agentState'))
})

test('stet_arrows reads agentState, filters by status and endpoint, and reports truncation', async () => {
  const calls = []
  const tools = createStetReadTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: true, value: method === 'agentState' ? agentState : readState }
  })
  const arrows = tools.find((tool) => tool.name === 'stet_arrows')
  assert.ok(arrows)

  const byPost = await arrows.execute({ post_id: 'p_b' })
  assert.deepEqual(calls[0], { method: 'agentState', params: {} })
  assert.equal(byPost.total, 2)
  assert.equal(byPost.truncated, false)
  assert.deepEqual(byPost.edges.map((edge) => edge.edge_id), ['e_1', 'e_2'])
  assert.deepEqual(byPost.edges[0].votes, proposed.votes)
  assert.deepEqual(byPost.edges[0].walks, proposed.walks)

  const proposedEdges = await arrows.execute({ status: 'proposed' })
  assert.deepEqual(proposedEdges.edges.map((edge) => edge.edge_id), ['e_1'])
  assert.equal(proposedEdges.total, 1)

  const one = await arrows.execute({ limit: 1 })
  assert.equal(one.total, 2)
  assert.equal(one.truncated, true)
  assert.equal(one.edges.length, 1)
  await assert.rejects(() => arrows.execute({ limit: 1001 }), /limit/)

  // Asking for a private or pruned endpoint yields nothing: those Arrows are not in agentState.
  const secret = await arrows.execute({ post_id: 'p_secret' })
  assert.deepEqual(secret, { total: 0, truncated: false, edges: [] })
  const prunedPost = await arrows.execute({ post_id: 'p_c' })
  assert.deepEqual(prunedPost.edges, [])
  assert.ok(calls.every((call) => call.method === 'agentState'))
})
