// DSH tools for the Arrow layer.
//
// The agent's only Arrow-writing tool is `stet_link`. It calls the host's `proposeEdge`
// method, which uses the local bot actor: the vault therefore stores the edge as
// `proposed`. A human canonizes or prunes it in the Stet panel (the HTTP route is the
// human's path). There is deliberately no agent-facing status tool.
//
// The read tools call `agentState`, never `state`: `state` is the local UI's unfiltered view
// (it includes posts inside a `vault_only` closure and pruned posts), while `agentState` is the
// store's export projection with those rows, and every Arrow touching them, already removed.
// The same store refuses a bot Arrow into a private post (`vault_only`), so the model can
// neither see nor attach to private content.

const VOTES_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['up', 'down', 'score', 'mine'],
  properties: {
    up: { type: 'number' },
    down: { type: 'number' },
    score: { type: 'number' },
    mine: { type: 'number' },
  },
}

const WALKS_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['out', 'in', 'total'],
  properties: {
    out: { type: 'number' },
    in: { type: 'number' },
    total: { type: 'number' },
  },
}

const EDGE_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: [
    'edge_id',
    'source_post_id',
    'target_post_id',
    'edge_type',
    'author_pubkey',
    'rationale',
    'status',
    'created_at',
    'votes',
    'walks',
  ],
  properties: {
    edge_id: { type: 'string' },
    source_post_id: { type: 'string' },
    target_post_id: { type: 'string' },
    edge_type: { type: 'string' },
    author_pubkey: { type: 'string' },
    rationale: { type: 'string' },
    status: { type: 'string', enum: ['proposed', 'canon', 'pruned'] },
    created_at: { type: 'number' },
    votes: VOTES_SCHEMA,
    walks: WALKS_SCHEMA,
  },
}

const EDGE_OUTPUT = {
  schema: EDGE_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

const NULLABLE_STRING = { oneOf: [{ type: 'string' }, { type: 'null' }] }

const POST_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['post_id', 'excerpt', 'parent_post_id', 'visibility', 'created_at'],
  properties: {
    post_id: { type: 'string' },
    excerpt: { type: 'string' },
    parent_post_id: NULLABLE_STRING,
    visibility: { type: 'string' },
    created_at: { type: 'number' },
  },
}

const POSTS_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['total', 'truncated', 'posts'],
  properties: {
    total: { type: 'number' },
    truncated: { type: 'boolean' },
    posts: { type: 'array', items: POST_SCHEMA },
  },
}

const ARROWS_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['total', 'truncated', 'edges'],
  properties: {
    total: { type: 'number' },
    truncated: { type: 'boolean' },
    edges: { type: 'array', items: EDGE_SCHEMA },
  },
}

const POSTS_OUTPUT = {
  schema: POSTS_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

const ARROWS_OUTPUT = {
  schema: ARROWS_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

function unwrapEnvelope(result) {
  if (result !== null && typeof result === 'object' && result.ok === true) return result.value
  const error = result !== null && typeof result === 'object' && result.error
    ? result.error
    : {}
  const failure = new Error(error.message || 'The Stet host refused the request.')
  if (typeof error.code === 'string' && error.code.length > 0) failure.code = error.code
  throw failure
}

/**
 * Build the Arrow tools for one Stet host call function.
 * @param {(method: string, params: object) => Promise<{ok: true, value: unknown} | {ok: false, error: {code?: string, message?: string}}>} call
 */
export function createStetArrowTools(call) {
  if (typeof call !== 'function') throw new TypeError('createStetArrowTools requires a call function')

  return [{
    name: 'stet_link',
    host: 'independent',
    description:
      'Propose a typed Arrow (a relation between two Stet posts). The edge is bot-authored and starts as proposed; a human must click Canonize in the Stet panel for it to count. Use subtag_of to file a post under a concept post (post -> concept; several parents are fine, no loops), next for the thread reading order (current -> next post, one per source, no loops), or starts for a thread post -> its first post (one per source). The store refuses a conflicting or looping Arrow (edge_conflict) and any Arrow touching a vault_only post (vault_only). Always give a short rationale.',
    parameters: {
      type: 'object',
      additionalProperties: false,
      required: ['source_post_id', 'target_post_id', 'edge_type'],
      properties: {
        source_post_id: { type: 'string', description: 'The Stet post id the Arrow starts at.' },
        target_post_id: { type: 'string', description: 'The Stet post id the Arrow points to.' },
        edge_type: {
          type: 'string',
          enum: ['subtag_of', 'next', 'starts'],
          description: 'The relation: subtag_of (post -> concept post it is filed under), next (thread reading order), or starts (thread post -> first post).',
        },
        rationale: { type: 'string', description: 'One short sentence saying why this relation exists.' },
      },
    },
    output: EDGE_OUTPUT,
    async execute(args) {
      const params = {
        source_post_id: args.source_post_id,
        target_post_id: args.target_post_id,
        edge_type: args.edge_type,
      }
      if (typeof args.rationale === 'string') params.rationale = args.rationale
      return unwrapEnvelope(await call('proposeEdge', params))
    },
  }]
}

function postExcerpt(post) {
  const nodes = Array.isArray(post && post.nodes) ? post.nodes : []
  for (const node of nodes) {
    if (node && typeof node.text === 'string' && node.text.trim() !== '') {
      return node.text.trim().replace(/\s+/g, ' ').slice(0, 160)
    }
  }
  return ''
}

function optionalLimit(value, fallback, maximum) {
  if (value === undefined || value === null) return fallback
  if (!Number.isSafeInteger(value) || value < 1 || value > maximum) {
    throw new Error('limit must be an integer from 1 through ' + maximum)
  }
  return value
}

/**
 * Read-only list/search tools for finding Stet posts and Arrows.
 *
 * Both read `agentState`: the host's export projection. Posts inside a `vault_only` closure
 * and pruned posts are never in it, and neither is an Arrow touching either, so the model
 * cannot reach private or hidden content through a post id, an excerpt, or an Arrow rationale.
 * @param {(method: string, params: object) => Promise<{ok: true, value: unknown} | {ok: false, error: {code?: string, message?: string}}>} call
 */
export function createStetReadTools(call) {
  if (typeof call !== 'function') throw new TypeError('createStetReadTools requires a call function')

  return [
    {
      name: 'stet_posts',
      host: 'independent',
      description:
        'List Stet posts so you can find ids for stet_link or stet_arrows. Returns short excerpts, not full bodies. Optional query is a case-insensitive substring over the excerpt and post id; limit defaults to 100 (max 500). vault_only and pruned posts are never listed.',
      parameters: {
        type: 'object',
        additionalProperties: false,
        properties: {
          query: { type: 'string', description: 'Optional case-insensitive substring filter.' },
          limit: { type: 'integer', description: 'Maximum posts to return, 1 through 500. Defaults to 100.' },
        },
      },
      output: POSTS_OUTPUT,
      async execute(args) {
        const limit = optionalLimit(args.limit, 100, 500)
        const state = unwrapEnvelope(await call('agentState', {}))
        const query = typeof args.query === 'string' ? args.query.trim().toLowerCase() : ''
        const rows = (Array.isArray(state && state.posts) ? state.posts : [])
          .filter((post) => post && typeof post.post_id === 'string')
          .map((post) => ({
            post_id: post.post_id,
            excerpt: postExcerpt(post),
            parent_post_id: typeof post.parent_post_id === 'string' ? post.parent_post_id : null,
            visibility: typeof post.visibility === 'string' ? post.visibility : 'unknown',
            created_at: Number(post.created_at) || 0,
          }))
          .filter((post) => query === '' || post.post_id.toLowerCase().includes(query) ||
            post.excerpt.toLowerCase().includes(query))
          .sort((left, right) => left.created_at - right.created_at ||
            left.post_id.localeCompare(right.post_id))
        return {
          total: rows.length,
          truncated: rows.length > limit,
          posts: rows.slice(0, limit),
        }
      },
    },
    {
      name: 'stet_arrows',
      host: 'independent',
      description:
        'List Stet Arrows (post_edges) after optional filters: edge_type, status, or post_id (matches either endpoint). Returns the arrows with votes and walks; limit defaults to 200 (max 1000). Read-only. Arrows touching a vault_only or pruned post are never listed.',
      parameters: {
        type: 'object',
        additionalProperties: false,
        properties: {
          edge_type: { type: 'string', description: 'Exact relation type, e.g. subtag_of, next, starts, supports.' },
          status: { type: 'string', enum: ['proposed', 'canon', 'pruned'], description: 'Exact standing filter.' },
          post_id: { type: 'string', description: 'Only arrows incident to this post id.' },
          limit: { type: 'integer', description: 'Maximum arrows to return, 1 through 1000. Defaults to 200.' },
        },
      },
      output: ARROWS_OUTPUT,
      async execute(args) {
        const limit = optionalLimit(args.limit, 200, 1000)
        const state = unwrapEnvelope(await call('agentState', {}))
        const rows = (Array.isArray(state && state.edges) ? state.edges : [])
          .filter((edge) => edge && typeof edge === 'object')
          .filter((edge) => args.edge_type === undefined || edge.edge_type === args.edge_type)
          .filter((edge) => args.status === undefined || edge.status === args.status)
          .filter((edge) => args.post_id === undefined ||
            edge.source_post_id === args.post_id || edge.target_post_id === args.post_id)
        return {
          total: rows.length,
          truncated: rows.length > limit,
          edges: rows.slice(0, limit),
        }
      },
    },
  ]
}
