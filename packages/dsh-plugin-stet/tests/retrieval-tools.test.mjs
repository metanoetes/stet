// Step 3B: the Arrow schema fix for the host's v6 `edge_json`, the retrieval read tools
// (`stet_search`, `stet_walk`, `stet_context`) and their place on the browser-callable allowlist.
//
// The host-shaped fixtures below are copied from the JSON the Rust handlers build
// (`stet-vault-host.rs`: `edge_json`, `search`, `walk`, `build_context`) so the output schemas are
// proven against the real response shapes, not against whatever the tool happens to echo back.
//
// DSH enforces a JSON Schema subset on tool output (`type`, `oneOf`, `properties`, `required`,
// boolean `additionalProperties`, `items`, `enum`, `const` + annotations) and rejects any keyword
// outside it at registration. The miniature at the top of this file mirrors that subset so the
// tests run without importing the DSH runtime.

import assert from 'node:assert/strict'
import test from 'node:test'

import { createStetArrowTools, createStetReadTools } from '../host/arrow-tools.js'
import { STET_METHODS, createApiHandler } from '../host/route.js'

// ---- a miniature of DSH's output-schema subset -----------------------------------------------

const SUBSET_KEYWORDS = new Set([
  'type', 'oneOf', 'properties', 'required', 'additionalProperties', 'items', 'enum', 'const',
  'description', 'title', 'default', 'examples',
])

/** Every keyword must be one DSH accepts, otherwise the tool cannot register. */
function assertSubset(schema, path = 'schema') {
  assert.ok(schema !== null && typeof schema === 'object' && !Array.isArray(schema), `${path} is a schema object`)
  for (const key of Object.keys(schema)) {
    assert.ok(SUBSET_KEYWORDS.has(key), `${path}.${key} is not in the DSH subset`)
  }
  assert.ok(!('type' in schema && 'oneOf' in schema), `${path} declares type or oneOf, not both`)
  if ('oneOf' in schema) {
    assert.ok(Array.isArray(schema.oneOf) && schema.oneOf.length >= 2, `${path}.oneOf has at least two branches`)
    schema.oneOf.forEach((branch, index) => assertSubset(branch, `${path}.oneOf[${index}]`))
  }
  if ('enum' in schema) {
    assert.ok(Array.isArray(schema.enum) && schema.enum.length > 0, `${path}.enum is not empty`)
  }
  if (schema.type === 'object') {
    assert.equal(schema.additionalProperties, false, `${path} is closed`)
    for (const key of schema.required ?? []) {
      assert.ok(key in (schema.properties ?? {}), `${path}.required lists a declared property`)
    }
    for (const [key, child] of Object.entries(schema.properties ?? {})) {
      assertSubset(child, `${path}.properties.${key}`)
    }
  }
  if (schema.type === 'array' && 'items' in schema) assertSubset(schema.items, `${path}.items`)
}

/** Return every violation of `value` against `schema` (empty means valid). */
function violations(schema, value, path = 'value') {
  if ('oneOf' in schema) {
    const matched = schema.oneOf.filter((branch) => violations(branch, value, path).length === 0).length
    return matched === 1 ? [] : [`${path} must match exactly one oneOf branch (matched ${matched})`]
  }
  if (!('type' in schema)) return []
  const fail = (why) => [`${path} ${why}`]
  const scalar = () => {
    if ('enum' in schema && !schema.enum.some((entry) => Object.is(entry, value))) {
      return fail(`must be one of ${JSON.stringify(schema.enum)}`)
    }
    return []
  }
  switch (schema.type) {
    case 'object': {
      if (value === null || typeof value !== 'object' || Array.isArray(value)) return fail('must be an object')
      const out = []
      for (const key of schema.required ?? []) {
        if (!(key in value)) out.push(`${path}.${key} is missing`)
      }
      for (const [key, child] of Object.entries(schema.properties ?? {})) {
        if (key in value) out.push(...violations(child, value[key], `${path}.${key}`))
      }
      if (schema.additionalProperties === false) {
        for (const key of Object.keys(value)) {
          if (!(key in (schema.properties ?? {}))) out.push(`${path}.${key} is not a declared property`)
        }
      }
      return out
    }
    case 'array':
      if (!Array.isArray(value)) return fail('must be an array')
      return 'items' in schema
        ? value.flatMap((entry, index) => violations(schema.items, entry, `${path}[${index}]`))
        : []
    case 'string': return typeof value === 'string' ? scalar() : fail('must be a string')
    case 'number': return typeof value === 'number' && Number.isFinite(value) ? scalar() : fail('must be a number')
    case 'integer':
      return Number.isInteger(value) ? scalar() : fail('must be an integer')
    case 'boolean': return typeof value === 'boolean' ? scalar() : fail('must be a boolean')
    case 'null': return value === null ? [] : fail('must be null')
    default: throw new Error('miniature validator does not know type ' + schema.type)
  }
}

function assertValid(schema, value, label) {
  assert.deepEqual(violations(schema, value), [], label ?? 'the value satisfies the schema')
}

function assertInvalid(schema, value, pattern, label) {
  const found = violations(schema, value)
  assert.ok(found.length > 0, label ?? 'the value is rejected')
  assert.match(found.join('\n'), pattern)
}

// ---- host-shaped fixtures ----------------------------------------------------------------------

const EDGE_JSON_KEYS = [
  'edge_id', 'source_post_id', 'target_post_id', 'edge_type', 'author_pubkey', 'rationale',
  'status', 'created_at', 'anchor_node_id', 'data_json', 'votes', 'walks',
]

const edge = {
  edge_id: 'e_1',
  source_post_id: 'p_a',
  target_post_id: 'p_b',
  edge_type: 'supports',
  author_pubkey: 'b'.repeat(64),
  rationale: 'answers the question directly',
  status: 'canon',
  created_at: 1_700_000_000_000,
  anchor_node_id: 'n_a_1',
  data_json: '{"evidence":"the quoted line"}',
  votes: { up: 2, down: 0, score: 2, mine: 1 },
  walks: { out: 3, in: 1, total: 4 },
}
// A post-level Arrow: the host emits `anchor_node_id` as null and `data_json` as an object string.
const postLevelEdge = { ...edge, edge_id: 'e_2', source_post_id: 'p_b', target_post_id: 'p_c', anchor_node_id: null, data_json: '{}' }

const searchResponse = {
  hits: [
    {
      post_id: 'p_a', node_id: 'n_a_1', kind: 'heading', rank: 1, score: 0.8125, bm25: -4.3333,
      excerpt: '…a bounded walk over Arrows…', role: 'concept', board: 'default',
    },
    {
      post_id: 'p_b', node_id: 'n_b_2', kind: 'paragraph', rank: 2, score: 0.0152, bm25: -1.0e-06,
      excerpt: 'walk', role: 'dsh_response', board: 'default',
    },
  ],
  total: 7,
  terms: ['bounded', 'walk'],
  limit: 10,
}

const walkResponse = {
  nodes: [
    {
      post_id: 'p_a', depth: 0, role: 'concept', board: 'default', visibility: 'canon', created_at: 1,
      source_ref: null, title: 'Alpha', via_edge_id: null,
    },
    {
      post_id: 'p_b', depth: 1, role: 'post', board: 'default', visibility: 'open', created_at: 2,
      source_ref: 'dsh://session/1#turn/3', title: 'Beta', via_edge_id: 'e_1',
    },
    {
      post_id: 'p_c', depth: 2, role: 'post', board: 'default', visibility: 'collapsed', created_at: 3,
      source_ref: null, title: '', via_edge_id: 'e_2',
    },
  ],
  edges: [
    { ...edge, direction: 'out' },
    { ...postLevelEdge, direction: 'in' },
  ],
  paths: [
    { post_id: 'p_a', depth: 0, hops: [] },
    {
      post_id: 'p_b', depth: 1,
      hops: [{ from: 'p_a', to: 'p_b', edge_type: 'supports', edge_id: 'e_1', status: 'canon' }],
    },
    {
      post_id: 'p_c', depth: 2,
      hops: [
        { from: 'p_a', to: 'p_b', edge_type: 'supports', edge_id: 'e_1', status: 'canon' },
        { from: 'p_c', to: 'p_b', edge_type: 'next', edge_id: 'e_2', status: 'proposed' },
      ],
    },
  ],
  stats: {
    seeds: 1, dropped_seeds: 1, nodes: 3, edges: 2, candidates: 5, max_depth_reached: 2,
    truncated_by_nodes: false, skipped_by_degree: 2,
  },
  applied: {
    direction: 'both',
    edge_types: ['subtag_of', 'alias_of', 'answers', 'next', 'supports', 'contradicts', 'depends_on', 'synthesizes', 'echoes'],
    max_depth: 2, max_nodes: 30, max_degree: 12, include_proposed: true,
  },
}
// `applied.edge_types` is the string "all" when the request named the lift-everything entry.
const walkAllResponse = {
  ...walkResponse,
  applied: { ...walkResponse.applied, direction: 'out', edge_types: 'all', max_depth: 1, max_nodes: 1, max_degree: 1, include_proposed: false },
}

const contextResponse = {
  packet: [
    '<stet-context budget="1200" tokens="54">',
    '<item id="p_b#n_b_2" role="post" hop="1" why="hit:bounded hop:1 via e_1 (canon)"/>',
    'bounded walk over Arrows',
    '</stet-context>',
  ].join('\n'),
  items: [
    {
      id: 'p_b#n_b_2', post_id: 'p_b', node_id: 'n_b_2', role: 'post', board: 'default',
      excerpt: 'bounded walk over Arrows', score: 0.9, hop: 1, why: 'hit:bounded hop:1 via e_1 (canon)',
      standing: 'canon', tokens: 42,
    },
    {
      id: 'p_a#n_a_1', post_id: 'p_a', node_id: 'n_a_1', role: 'concept', board: 'default',
      excerpt: 'Alpha', score: 0.5, hop: 0, why: 'seed', standing: null, tokens: 12,
    },
  ],
  stats: {
    tokens: 54, budget: 1200, candidates: 3, seeds: 1, dropped_seeds: 0, nodes: 2, max_hop: 1,
    items: 2, dropped_budget: 0, dropped_proposed_chain: 1, dropped_no_text: 0,
  },
}
// Nothing qualified: the packet is "" and every counter is zero.
const emptyContextResponse = {
  packet: '',
  items: [],
  stats: {
    tokens: 0, budget: 1200, candidates: 0, seeds: 0, dropped_seeds: 0, nodes: 0, max_hop: 0,
    items: 0, dropped_budget: 0, dropped_proposed_chain: 0, dropped_no_text: 0,
  },
}

// ---- harness -----------------------------------------------------------------------------------

/** A recording host: `reply(method, params)` picks the envelope for a call. */
function recordingHost(reply) {
  const calls = []
  const call = async (method, params) => {
    calls.push({ method, params: structuredClone(params) })
    return reply(method, params)
  }
  return { calls, tools: [...createStetArrowTools(call), ...createStetReadTools(call)] }
}

const ok = (value) => async () => ({ ok: true, value })
const refuse = (code, message) => async () => ({ ok: false, error: { code, message } })

function toolNamed(tools, name) {
  const tool = tools.find((candidate) => candidate.name === name)
  assert.ok(tool, `${name} is registered`)
  return tool
}

/** Run `execute` expecting a rejection, and assert the host was never called. */
async function rejectsBeforeCall(calls, run, pattern) {
  await assert.rejects(run, pattern)
  assert.equal(calls.length, 0, 'invalid input never reaches the host')
}

// ---- 1. the Arrow schema fix ------------------------------------------------------------------

test('EDGE_SCHEMA declares the v6 Arrow fields exactly as the host edge_json emits them', () => {
  const { tools } = recordingHost(ok(null))
  const link = toolNamed(tools, 'stet_link')
  const arrows = toolNamed(tools, 'stet_arrows')
  const edgeSchema = arrows.output.schema.properties.edges.items

  // `stet_link` returns one Arrow and `stet_arrows` returns a list: both use the same schema.
  assert.equal(link.output.schema, edgeSchema)
  assert.deepEqual(Object.keys(edgeSchema.properties), EDGE_JSON_KEYS, 'no missing or extra edge_json field')
  assert.deepEqual([...edgeSchema.required].sort(), [...EDGE_JSON_KEYS].sort(), 'every edge_json field is required')
  assert.equal(edgeSchema.additionalProperties, false)
  assertSubset(edgeSchema)

  assert.deepEqual(edgeSchema.properties.anchor_node_id, { oneOf: [{ type: 'string' }, { type: 'null' }] })
  assert.equal(edgeSchema.properties.data_json.type, 'string')
})

test('an Arrow carrying anchor_node_id and data_json validates, including a null anchor', () => {
  const { tools } = recordingHost(ok(null))
  const schema = toolNamed(tools, 'stet_arrows').output.schema

  assertValid(schema, { total: 2, truncated: false, edges: [edge, postLevelEdge] })
  assertValid(schema, { total: 0, truncated: false, edges: [] })
  assertValid(toolNamed(tools, 'stet_link').output.schema, edge)

  // The regression itself: before the fix these v6 rows were rejected as undeclared properties.
  assertInvalid(schema, { total: 1, truncated: false, edges: [{ ...edge, anchor_node_id: 7 }] }, /anchor_node_id/)
  assertInvalid(schema, { total: 1, truncated: false, edges: [{ ...edge, data_json: { evidence: 1 } }] }, /data_json/)
  // Closedness still cuts the other way too.
  assertInvalid(schema, { total: 1, truncated: false, edges: [{ ...edge, surprise: true }] }, /surprise is not a declared property/)
})

test('stet_arrows returns agentState edges that carry the v6 fields unchanged', async () => {
  const { tools } = recordingHost(async (method) => ({
    ok: true,
    value: method === 'agentState' ? { posts: [], edges: [edge, postLevelEdge] } : null,
  }))
  const arrows = toolNamed(tools, 'stet_arrows')
  const value = await arrows.execute({})
  assert.equal(value.total, 2)
  assert.deepEqual(value.edges[0], edge)
  assert.equal(value.edges[1].anchor_node_id, null)
  assert.equal(value.edges[1].data_json, '{}')
  assertValid(arrows.output.schema, value)
})

// ---- 2. the retrieval tools -------------------------------------------------------------------

const RETRIEVAL = ['stet_search', 'stet_walk', 'stet_context']

test('the retrieval tools exist as independent read tools with closed, subset-valid schemas', () => {
  const { tools } = recordingHost(ok(null))
  for (const name of RETRIEVAL) {
    const tool = toolNamed(tools, name)
    assert.equal(tool.host, 'independent', name)
    assert.equal(tool.parameters.type, 'object', name)
    assert.equal(tool.parameters.additionalProperties, false, name)
    assert.equal(tool.output.schema.type, 'object', name)
    assert.equal(typeof tool.output.render, 'function', name)
    assertSubset(tool.parameters, `${name}.parameters`)
    assertSubset(tool.output.schema, `${name}.output.schema`)
    for (const key of tool.parameters.required ?? []) {
      assert.ok(key in tool.parameters.properties, `${name}: required lists a declared parameter`)
    }
    // The host's recency clock is never a model-facing parameter.
    assert.equal('now_ms' in tool.parameters.properties, false, `${name} does not expose now_ms`)
  }
  // Full set of Stet tools, so an accidental rename or drop is caught.
  assert.deepEqual(tools.map((tool) => tool.name), [
    'stet_link', 'stet_posts', 'stet_arrows', 'stet_search', 'stet_walk', 'stet_context',
  ])
})

test('the descriptions say what each retrieval tool is and is not', () => {
  const { tools } = recordingHost(ok(null))
  const search = toolNamed(tools, 'stet_search').description
  assert.match(search, /full-text/i)
  assert.match(search, /no embeddings/i)
  assert.match(search, /export-safe/)
  assert.match(search, /bm25/)

  const walk = toolNamed(tools, 'stet_walk').description
  assert.match(walk, /bounded/i)
  assert.match(walk, /not ranked/)
  for (const type of ['subtag_of', 'alias_of', 'answers', 'next', 'supports', 'contradicts', 'depends_on', 'synthesizes', 'echoes']) {
    assert.ok(walk.includes(type), `walk description names the default type ${type}`)
  }
  assert.match(walk, /"all"/)

  const context = toolNamed(tools, 'stet_context').description
  assert.match(context, /why-shown/)
  assert.match(context, /does not inject/i)
  assert.match(context, /packet/)
})

test('stet_search calls `search` with the query and only a supplied limit, and passes the response through', async () => {
  const { calls, tools } = recordingHost(ok(searchResponse))
  const search = toolNamed(tools, 'stet_search')
  assert.deepEqual(search.parameters.required, ['query'])
  assert.deepEqual(Object.keys(search.parameters.properties), ['query', 'limit'])
  assert.equal(search.parameters.properties.limit.type, 'integer')

  const value = await search.execute({ query: 'bounded walk' })
  assert.deepEqual(calls, [{ method: 'search', params: { query: 'bounded walk' } }])
  assert.deepEqual(value, searchResponse, 'the host response is returned unchanged')

  await search.execute({ query: 'bounded walk', limit: 25 })
  assert.deepEqual(calls[1], { method: 'search', params: { query: 'bounded walk', limit: 25 } })

  // `null` is "not supplied" for an optional parameter: the host default (10) applies.
  await search.execute({ query: 'x', limit: null })
  assert.deepEqual(calls[2], { method: 'search', params: { query: 'x' } })
  assert.ok(calls.every((call) => call.method === 'search'))

  const rendered = search.output.render({ query: 'bounded walk' }, value)
  assert.deepEqual(rendered, [{ type: 'text', text: JSON.stringify(searchResponse) }])
})

test('stet_search rejects invalid input before calling the host', async () => {
  const { calls, tools } = recordingHost(ok(searchResponse))
  const search = toolNamed(tools, 'stet_search')

  await rejectsBeforeCall(calls, () => search.execute({}), /query must be a string/)
  await rejectsBeforeCall(calls, () => search.execute({ query: 42 }), /query must be a string/)
  await rejectsBeforeCall(calls, () => search.execute({ query: '   ' }), /non-blank/)
  await rejectsBeforeCall(calls, () => search.execute({ query: 'x'.repeat(4097) }), /at most 4096/)
  for (const limit of [0, 101, -1, 2.5, '10', true]) {
    await rejectsBeforeCall(calls, () => search.execute({ query: 'x', limit }), /limit must be an integer from 1 through 100/)
  }
  // The bounds are inclusive, and 4096 code points (not UTF-16 units) are accepted.
  await search.execute({ query: 'x', limit: 1 })
  await search.execute({ query: 'x', limit: 100 })
  await search.execute({ query: 'é'.repeat(4096) })
  assert.equal(calls.length, 3)
})

test('stet_search output schema accepts the host search response, hit list and all', () => {
  const { tools } = recordingHost(ok(null))
  const schema = toolNamed(tools, 'stet_search').output.schema
  assert.deepEqual(Object.keys(schema.properties), ['hits', 'total', 'terms', 'limit'])
  assert.deepEqual(Object.keys(schema.properties.hits.items.properties), [
    'post_id', 'node_id', 'kind', 'rank', 'score', 'bm25', 'excerpt', 'role', 'board',
  ])
  assertValid(schema, searchResponse)
  assertValid(schema, { hits: [], total: 0, terms: [], limit: 1 })
  assertValid(schema, { ...searchResponse, hits: [{ ...searchResponse.hits[0], score: 0 }] })
  assertInvalid(schema, { ...searchResponse, hits: [{ ...searchResponse.hits[0], text: 'full node text' }] }, /text is not a declared property/)
  assertInvalid(schema, { ...searchResponse, total: '7' }, /total must be a number/)
})

test('stet_walk calls `walk` with the seeds and only the supplied optional keys', async () => {
  const { calls, tools } = recordingHost(ok(walkResponse))
  const walk = toolNamed(tools, 'stet_walk')
  assert.deepEqual(walk.parameters.required, ['seed_ids'])
  assert.deepEqual(Object.keys(walk.parameters.properties), [
    'seed_ids', 'edge_types', 'direction', 'max_depth', 'max_nodes', 'max_degree', 'include_proposed',
  ])
  assert.deepEqual(walk.parameters.properties.direction.enum, ['out', 'in', 'both'])

  // Nothing optional supplied: only the seeds travel, so every host default applies.
  const value = await walk.execute({ seed_ids: ['p_a'] })
  assert.deepEqual(calls[0], { method: 'walk', params: { seed_ids: ['p_a'] } })
  assert.deepEqual(value, walkResponse, 'the host response is returned unchanged')

  // Every optional supplied: each is forwarded under its host name, byte for byte.
  const full = {
    seed_ids: ['p_a', 'p_b'],
    edge_types: ['next', 'supports', 'all'],
    direction: 'in',
    max_depth: 5,
    max_nodes: 100,
    max_degree: 64,
    include_proposed: false,
  }
  await walk.execute(full)
  assert.deepEqual(calls[1], { method: 'walk', params: full })

  // `null` optionals are left out, and the params object is a copy (mutating args later is inert).
  const args = { seed_ids: ['p_a'], direction: null, max_depth: null }
  await walk.execute(args)
  assert.deepEqual(calls[2], { method: 'walk', params: { seed_ids: ['p_a'] } })
  args.seed_ids.push('p_z')
  assert.deepEqual(calls[2].params.seed_ids, ['p_a'])
  assert.ok(calls.every((call) => call.method === 'walk'))
})

test('stet_walk rejects invalid input before calling the host', async () => {
  const { calls, tools } = recordingHost(ok(walkResponse))
  const walk = toolNamed(tools, 'stet_walk')

  // Seeds are required: absent and null say so in so many words.
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: undefined }), /seed_ids must be an array of 1 through 16 post ids/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: null }), /seed_ids must be an array of 1 through 16 post ids/)
  // Wrong shape (not an array) is reported as such.
  for (const seeds of [{}, 'p_a']) {
    await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: seeds }), /seed_ids must be an array of strings/)
  }
  // Wrong length or content.
  for (const seeds of [[], ['p_a', 7], ['p_a', ' ']]) {
    await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: seeds }), /seed_ids must be an array of 1 through 16/)
  }
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: Array.from({ length: 17 }, (_, i) => 'p_' + i) }), /1 through 16/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], edge_types: 'next' }), /edge_types must be an array of strings/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], edge_types: [] }), /edge_types must be an array of 1 through 32/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], edge_types: [''] }), /edge_types must be an array of 1 through 32/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], direction: 'sideways' }), /direction must be one of: out, in, both/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], direction: 2 }), /direction must be one of: out, in, both/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], max_depth: 0 }), /max_depth must be an integer from 1 through 5/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], max_depth: 6 }), /max_depth must be an integer from 1 through 5/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], max_nodes: 101 }), /max_nodes must be an integer from 1 through 100/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], max_degree: 65 }), /max_degree must be an integer from 1 through 64/)
  await rejectsBeforeCall(calls, () => walk.execute({ seed_ids: ['p_a'], include_proposed: 'yes' }), /include_proposed must be a boolean/)

  // Inclusive bounds pass: 16 seeds, 5 deep, 100 nodes, 64 degree.
  await walk.execute({ seed_ids: Array.from({ length: 16 }, (_, i) => 'p_' + i), max_depth: 5, max_nodes: 100, max_degree: 64 })
  assert.equal(calls.length, 1)
})

test('stet_walk output schema accepts host walk responses, with a type list or "all" applied', () => {
  const { tools } = recordingHost(ok(null))
  const schema = toolNamed(tools, 'stet_walk').output.schema
  assert.deepEqual(Object.keys(schema.properties), ['nodes', 'edges', 'paths', 'stats', 'applied'])
  // A walked Arrow is the edge_json shape plus `direction`.
  const edgeSchema = schema.properties.edges.items
  assert.deepEqual(Object.keys(edgeSchema.properties), [...EDGE_JSON_KEYS, 'direction'])
  assert.deepEqual(edgeSchema.properties.direction.enum, ['out', 'in'])

  assertValid(schema, walkResponse)
  assertValid(schema, walkAllResponse)
  assertValid(schema, {
    nodes: [], edges: [], paths: [],
    stats: { seeds: 0, dropped_seeds: 1, nodes: 0, edges: 0, candidates: 0, max_depth_reached: 0, truncated_by_nodes: false, skipped_by_degree: 0 },
    applied: { direction: 'out', edge_types: ['next'], max_depth: 1, max_nodes: 1, max_degree: 1, include_proposed: false },
  })
  assertInvalid(schema, { ...walkResponse, edges: [{ ...edge, direction: 'both' }] }, /direction must be one of/)
  assertInvalid(schema, { ...walkResponse, applied: { ...walkResponse.applied, edge_types: 3 } }, /applied\.edge_types must match exactly one/)
  assertInvalid(schema, { ...walkResponse, nodes: [{ ...walkResponse.nodes[0], text: 'body' }] }, /text is not a declared property/)
})

test('stet_context calls `buildContext` with only the supplied keys and never forwards now_ms', async () => {
  const { calls, tools } = recordingHost(ok(contextResponse))
  const context = toolNamed(tools, 'stet_context')
  assert.equal(context.parameters.required, undefined, 'every parameter is optional')
  assert.deepEqual(Object.keys(context.parameters.properties), [
    'query', 'seed_ids', 'token_budget', 'candidate_limit', 'expansion_depth', 'include_proposed',
  ])

  // Nothing supplied: an empty params object, so the host applies every default (and its clock).
  const value = await context.execute({})
  assert.deepEqual(calls[0], { method: 'buildContext', params: {} })
  assert.deepEqual(value, contextResponse, 'the host response is returned unchanged')

  const full = {
    query: 'bounded walk', seed_ids: ['p_a', 'p_b'], token_budget: 4000, candidate_limit: 50,
    expansion_depth: 3, include_proposed: false,
  }
  await context.execute(full)
  assert.deepEqual(calls[1], { method: 'buildContext', params: full })

  // A blank query and an empty seed list mean "not supplied" to the host; they are left out.
  await context.execute({ query: '  ', seed_ids: [] })
  assert.deepEqual(calls[2], { method: 'buildContext', params: {} })

  // Even a direct caller cannot smuggle the recency clock through: only known keys are copied.
  await context.execute({ query: 'x', now_ms: 1, token_budget: 300, surprise: true })
  assert.deepEqual(calls[3], { method: 'buildContext', params: { query: 'x', token_budget: 300 } })
  assert.ok(calls.every((call) => call.method === 'buildContext'))
  assert.ok(calls.every((call) => !('now_ms' in call.params)))
})

test('stet_context rejects invalid input before calling the host', async () => {
  const { calls, tools } = recordingHost(ok(contextResponse))
  const context = toolNamed(tools, 'stet_context')

  await rejectsBeforeCall(calls, () => context.execute({ query: 7 }), /query must be a string/)
  await rejectsBeforeCall(calls, () => context.execute({ query: 'x'.repeat(4097) }), /at most 4096/)
  await rejectsBeforeCall(calls, () => context.execute({ seed_ids: 'p_a' }), /seed_ids must be an array of strings/)
  await rejectsBeforeCall(calls, () => context.execute({ seed_ids: [null] }), /seed_ids must be an array of 1 through 8/)
  await rejectsBeforeCall(calls, () => context.execute({ seed_ids: Array.from({ length: 9 }, (_, i) => 'p_' + i) }), /1 through 8/)
  await rejectsBeforeCall(calls, () => context.execute({ token_budget: 199 }), /token_budget must be an integer from 200 through 4000/)
  await rejectsBeforeCall(calls, () => context.execute({ token_budget: 4001 }), /token_budget must be an integer from 200 through 4000/)
  await rejectsBeforeCall(calls, () => context.execute({ candidate_limit: 0 }), /candidate_limit must be an integer from 1 through 100/)
  await rejectsBeforeCall(calls, () => context.execute({ expansion_depth: 4 }), /expansion_depth must be an integer from 1 through 3/)
  await rejectsBeforeCall(calls, () => context.execute({ include_proposed: 1 }), /include_proposed must be a boolean/)

  // Inclusive bounds pass: 8 seeds, 200..4000 budget, 100 candidates, 3 deep.
  await context.execute({ seed_ids: Array.from({ length: 8 }, (_, i) => 'p_' + i), token_budget: 200, candidate_limit: 100, expansion_depth: 3 })
  await context.execute({ token_budget: 4000 })
  assert.equal(calls.length, 2)
})

test('stet_context output schema accepts host buildContext responses, full and empty', () => {
  const { tools } = recordingHost(ok(null))
  const schema = toolNamed(tools, 'stet_context').output.schema
  assert.deepEqual(Object.keys(schema.properties), ['packet', 'items', 'stats'])
  assert.deepEqual(Object.keys(schema.properties.items.items.properties), [
    'id', 'post_id', 'node_id', 'role', 'board', 'excerpt', 'score', 'hop', 'why', 'standing', 'tokens',
  ])
  assert.deepEqual(Object.keys(schema.properties.stats.properties), [
    'tokens', 'budget', 'candidates', 'seeds', 'dropped_seeds', 'nodes', 'max_hop', 'items',
    'dropped_budget', 'dropped_proposed_chain', 'dropped_no_text',
  ])

  assertValid(schema, contextResponse)
  assertValid(schema, emptyContextResponse)
  assertValid(schema, { ...contextResponse, items: [{ ...contextResponse.items[0], standing: 'proposed' }] })
  assertInvalid(schema, { ...contextResponse, injected: true }, /injected is not a declared property/)
  assertInvalid(schema, { ...contextResponse, packet: null }, /packet must be a string/)
  assertInvalid(schema, { ...contextResponse, items: [{ ...contextResponse.items[0], standing: 1 }] }, /standing must match exactly one/)
})

test('the retrieval tools surface the host error code through the envelope', async () => {
  for (const [name, method, args] of [
    ['stet_search', 'search', { query: 'x' }],
    ['stet_walk', 'walk', { seed_ids: ['p_missing'] }],
    ['stet_context', 'buildContext', { seed_ids: ['p_missing'] }],
  ]) {
    const { calls, tools } = recordingHost(refuse('post_not_found', 'post not found: p_missing'))
    await assert.rejects(
      () => toolNamed(tools, name).execute(args),
      (error) => error.code === 'post_not_found' && error.message === 'post not found: p_missing',
    )
    assert.deepEqual(calls, [{ method, params: args }])
  }
  // A refusal without a code still rejects with the host message rather than returning junk.
  const { tools } = recordingHost(async () => ({ ok: false }))
  await assert.rejects(() => toolNamed(tools, 'stet_search').execute({ query: 'x' }), /The Stet host refused the request\./)
})

// ---- 3. the browser-callable allowlist --------------------------------------------------------

test('STET_METHODS carries the three retrieval reads and keeps the internals Host-only', () => {
  for (const method of ['search', 'walk', 'buildContext']) {
    assert.ok(STET_METHODS.includes(method), `${method} is browser-callable`)
  }
  assert.ok(Object.isFrozen(STET_METHODS))
  assert.equal(new Set(STET_METHODS).size, STET_METHODS.length, 'no duplicate methods')
  for (const method of ['shutdown', 'rebuildSearchIndex', 'activePrepare', 'activeAdvanceGate', 'lineagePrepare', 'importDshTurn']) {
    assert.equal(STET_METHODS.includes(method), false, `${method} stays Host-only`)
  }
})

test('createApiHandler forwards search, walk and buildContext to the request function with their params', async () => {
  const seen = []
  const call = createApiHandler({
    request: async (method, params) => {
      seen.push({ method, params })
      return method === 'search' ? searchResponse : method === 'walk' ? walkResponse : contextResponse
    },
    logger: { warn() {}, error() {} },
  })

  const searched = await call('search', { query: 'bounded walk', limit: 3 })
  assert.deepEqual(seen[0], { method: 'search', params: { query: 'bounded walk', limit: 3 } })
  assert.deepEqual(searched, { ok: true, value: searchResponse })

  assert.deepEqual(await call('walk', { seed_ids: ['p_a'] }), { ok: true, value: walkResponse })
  assert.deepEqual(await call('buildContext', {}), { ok: true, value: contextResponse })
  assert.deepEqual(seen.map((entry) => entry.method), ['search', 'walk', 'buildContext'])

  // The envelope the tools unwrap is the one the route produces, end to end.
  const { tools } = recordingHost(call)
  assert.deepEqual(await toolNamed(tools, 'stet_search').execute({ query: 'bounded walk', limit: 3 }), searchResponse)

  const unknown = await call('rebuildSearchIndex', {})
  assert.equal(unknown.ok, false)
  assert.equal(unknown.error.code, 'unknown_method')
  assert.equal(seen.length, 4, 'a refused method never reaches the request function')
})
