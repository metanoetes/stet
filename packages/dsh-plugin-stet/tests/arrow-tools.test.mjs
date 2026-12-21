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
  assert.deepEqual(tool.parameters.properties.edge_type.enum, ['tag', 'next', 'starts'])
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
    () => tools[0].execute({ source_post_id: 'p_a', target_post_id: 'p_missing', edge_type: 'tag' }),
    (error) => error.code === 'post_not_found' && /post not found/.test(error.message),
  )
  assert.deepEqual(calls[0], {
    method: 'proposeEdge',
    params: { source_post_id: 'p_a', target_post_id: 'p_missing', edge_type: 'tag' },
  })
})

const readState = {
  posts: [
    {
      post_id: 'p_a', parent_post_id: null, visibility: 'canon', created_at: 20,
      nodes: [{ text: 'Alpha first line' }],
    },
    {
      post_id: 'p_b', parent_post_id: 'p_a', visibility: 'canon', created_at: 10,
      nodes: [{ text: 'Beta\nsecond line' }],
    },
    { post_id: 'p_c', parent_post_id: null, visibility: 'pruned', created_at: 30, nodes: [] },
  ],
  edges: [
    proposed,
    { ...proposed, edge_id: 'e_2', source_post_id: 'p_b', target_post_id: 'p_c', edge_type: 'tag', status: 'canon' },
    { ...proposed, edge_id: 'e_3', source_post_id: 'p_c', target_post_id: 'p_a', edge_type: 'next', status: 'proposed' },
  ],
}

test('stet_posts filters excerpts and limit without returning node bodies', async () => {
  const calls = []
  const tools = createStetReadTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: true, value: readState }
  })
  const posts = tools.find((tool) => tool.name === 'stet_posts')
  assert.ok(posts)

  const found = await posts.execute({ query: 'alpha' })
  assert.deepEqual(calls[0], { method: 'state', params: {} })
  assert.equal(found.total, 1)
  assert.equal(found.truncated, false)
  assert.equal(found.posts[0].post_id, 'p_a')
  assert.equal(found.posts[0].parent_post_id, null)
  assert.equal(found.posts[0].excerpt, 'Alpha first line')
  assert.equal('nodes' in found.posts[0], false)

  const limited = await posts.execute({ limit: 1 })
  assert.equal(limited.total, 3)
  assert.equal(limited.truncated, true)
  assert.equal(limited.posts.length, 1)
  assert.equal(limited.posts[0].post_id, 'p_b', 'creation order puts p_b first')
  await assert.rejects(() => posts.execute({ limit: 0 }), /limit/)
})

test('stet_arrows filters by status and endpoint and reports truncation', async () => {
  const calls = []
  const tools = createStetReadTools(async (method, params) => {
    calls.push({ method, params })
    return { ok: true, value: readState }
  })
  const arrows = tools.find((tool) => tool.name === 'stet_arrows')
  assert.ok(arrows)

  const byPost = await arrows.execute({ post_id: 'p_b' })
  assert.deepEqual(calls[0], { method: 'state', params: {} })
  assert.equal(byPost.total, 2)
  assert.equal(byPost.truncated, false)
  assert.deepEqual(byPost.edges.map((edge) => edge.edge_id), ['e_1', 'e_2'])
  assert.deepEqual(byPost.edges[0].votes, proposed.votes)
  assert.deepEqual(byPost.edges[0].walks, proposed.walks)

  const proposedEdges = await arrows.execute({ status: 'proposed' })
  assert.deepEqual(proposedEdges.edges.map((edge) => edge.edge_id), ['e_1', 'e_3'])
  assert.equal(proposedEdges.total, 2)

  const one = await arrows.execute({ limit: 1 })
  assert.equal(one.total, 3)
  assert.equal(one.truncated, true)
  assert.equal(one.edges.length, 1)
  await assert.rejects(() => arrows.execute({ limit: 1001 }), /limit/)
})
