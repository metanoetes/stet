import assert from 'node:assert/strict'
import test from 'node:test'

import { createStetArrowTools } from '../host/arrow-tools.js'

const proposed = {
  edge_id: 'e_1',
  source_post_id: 'p_a',
  target_post_id: 'p_b',
  edge_type: 'next',
  author_pubkey: 'b'.repeat(64),
  rationale: 'read order',
  status: 'proposed',
  created_at: 1,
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
