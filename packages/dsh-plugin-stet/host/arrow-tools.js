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
//
// The retrieval tools (`stet_search`, `stet_walk`, `stet_context`) call the host's schema-v7 read
// methods `search`, `walk` and `buildContext`. They are pass-throughs: the output schemas mirror
// the host's JSON exactly, so they must change together with the host's `edge_json`, `search`,
// `walk` and `build_context` handlers. Like `agentState`, these methods only ever read the export
// projection (non-exportable posts are never indexed, and a walk or expansion drops them). The
// tool layer bounds the inputs (DSH's schema subset has no min/max keywords) and leaves omitted
// parameters to the host defaults; `buildContext`'s `now_ms` is deliberately not exposed.

const NULLABLE_STRING = { oneOf: [{ type: 'string' }, { type: 'null' }] }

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
    'anchor_node_id',
    'data_json',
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
    // Schema v6 Arrow fields. The host's `edge_json` always emits both keys: the source-side
    // node anchor (`null` for a post-level Arrow) and the JSON object holding the evidence.
    anchor_node_id: NULLABLE_STRING,
    data_json: { type: 'string' },
    votes: VOTES_SCHEMA,
    walks: WALKS_SCHEMA,
  },
}

const EDGE_OUTPUT = {
  schema: EDGE_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

// An Arrow as `walk` returns it: the `edge_json` shape plus the direction the walk travelled it
// (`out` = source -> target). Derived from EDGE_SCHEMA so the two cannot drift apart.
const WALK_EDGE_SCHEMA = {
  ...EDGE_SCHEMA,
  required: [...EDGE_SCHEMA.required, 'direction'],
  properties: {
    ...EDGE_SCHEMA.properties,
    direction: { type: 'string', enum: ['out', 'in'] },
  },
}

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

// ---- retrieval outputs: exact mirrors of the host's `search`, `walk` and `build_context` JSON ----

const SEARCH_HIT_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['post_id', 'node_id', 'kind', 'rank', 'score', 'bm25', 'excerpt', 'role', 'board'],
  properties: {
    post_id: { type: 'string' },
    node_id: { type: 'string' },
    kind: { type: 'string' },
    rank: { type: 'number' },
    score: { type: 'number' },
    bm25: { type: 'number' },
    excerpt: { type: 'string' },
    role: { type: 'string' },
    board: { type: 'string' },
  },
}

const SEARCH_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['hits', 'total', 'terms', 'limit'],
  properties: {
    hits: { type: 'array', items: SEARCH_HIT_SCHEMA },
    total: { type: 'number' },
    terms: { type: 'array', items: { type: 'string' } },
    limit: { type: 'number' },
  },
}

const WALK_NODE_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: [
    'post_id',
    'depth',
    'role',
    'board',
    'visibility',
    'created_at',
    'source_ref',
    'title',
    'via_edge_id',
  ],
  properties: {
    post_id: { type: 'string' },
    depth: { type: 'number' },
    role: { type: 'string' },
    board: { type: 'string' },
    visibility: { type: 'string' },
    created_at: { type: 'number' },
    source_ref: NULLABLE_STRING,
    title: { type: 'string' },
    via_edge_id: NULLABLE_STRING,
  },
}

const WALK_HOP_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['from', 'to', 'edge_type', 'edge_id', 'status'],
  properties: {
    from: { type: 'string' },
    to: { type: 'string' },
    edge_type: { type: 'string' },
    edge_id: { type: 'string' },
    status: { type: 'string' },
  },
}

const WALK_PATH_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['post_id', 'depth', 'hops'],
  properties: {
    post_id: { type: 'string' },
    depth: { type: 'number' },
    hops: { type: 'array', items: WALK_HOP_SCHEMA },
  },
}

const WALK_STATS_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: [
    'seeds',
    'dropped_seeds',
    'nodes',
    'edges',
    'candidates',
    'max_depth_reached',
    'truncated_by_nodes',
    'skipped_by_degree',
  ],
  properties: {
    seeds: { type: 'number' },
    dropped_seeds: { type: 'number' },
    nodes: { type: 'number' },
    edges: { type: 'number' },
    candidates: { type: 'number' },
    max_depth_reached: { type: 'number' },
    truncated_by_nodes: { type: 'boolean' },
    skipped_by_degree: { type: 'number' },
  },
}

const WALK_APPLIED_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['direction', 'edge_types', 'max_depth', 'max_nodes', 'max_degree', 'include_proposed'],
  properties: {
    direction: { type: 'string', enum: ['out', 'in', 'both'] },
    // `"all"` when the request named the lift-everything entry, otherwise the effective type list.
    edge_types: { oneOf: [{ type: 'string' }, { type: 'array', items: { type: 'string' } }] },
    max_depth: { type: 'number' },
    max_nodes: { type: 'number' },
    max_degree: { type: 'number' },
    include_proposed: { type: 'boolean' },
  },
}

const WALK_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['nodes', 'edges', 'paths', 'stats', 'applied'],
  properties: {
    nodes: { type: 'array', items: WALK_NODE_SCHEMA },
    edges: { type: 'array', items: WALK_EDGE_SCHEMA },
    paths: { type: 'array', items: WALK_PATH_SCHEMA },
    stats: WALK_STATS_SCHEMA,
    applied: WALK_APPLIED_SCHEMA,
  },
}

const CONTEXT_ITEM_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: [
    'id',
    'post_id',
    'node_id',
    'role',
    'board',
    'excerpt',
    'score',
    'hop',
    'why',
    'standing',
    'tokens',
  ],
  properties: {
    id: { type: 'string' },
    post_id: { type: 'string' },
    node_id: { type: 'string' },
    role: { type: 'string' },
    board: { type: 'string' },
    excerpt: { type: 'string' },
    score: { type: 'number' },
    hop: { type: 'number' },
    why: { type: 'string' },
    // Standing of the Arrow that reached the post; `null` for a seed.
    standing: NULLABLE_STRING,
    tokens: { type: 'number' },
  },
}

const CONTEXT_STATS_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: [
    'tokens',
    'budget',
    'candidates',
    'seeds',
    'dropped_seeds',
    'nodes',
    'max_hop',
    'items',
    'dropped_budget',
    'dropped_proposed_chain',
    'dropped_no_text',
  ],
  properties: {
    tokens: { type: 'number' },
    budget: { type: 'number' },
    candidates: { type: 'number' },
    seeds: { type: 'number' },
    dropped_seeds: { type: 'number' },
    nodes: { type: 'number' },
    max_hop: { type: 'number' },
    items: { type: 'number' },
    dropped_budget: { type: 'number' },
    dropped_proposed_chain: { type: 'number' },
    dropped_no_text: { type: 'number' },
  },
}

const CONTEXT_SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['packet', 'items', 'stats'],
  properties: {
    packet: { type: 'string' },
    items: { type: 'array', items: CONTEXT_ITEM_SCHEMA },
    stats: CONTEXT_STATS_SCHEMA,
  },
}

const SEARCH_OUTPUT = {
  schema: SEARCH_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

const WALK_OUTPUT = {
  schema: WALK_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

const CONTEXT_OUTPUT = {
  schema: CONTEXT_SCHEMA,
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

// ---- retrieval input bounds ----
//
// DSH's parameter schemas have no min/max keywords, so every bound below is enforced here before
// the host is called. `undefined` and `null` both mean "not supplied": the key is then left out
// and the host default applies, so the host stays the single source of defaults.

/** The host's `MAX_QUERY_CHARS`, counted as Unicode scalar values like Rust's `chars().count()`. */
const MAX_QUERY_CHARS = 4096

function isMissing(value) {
  return value === undefined || value === null
}

function isNonBlankString(value) {
  return typeof value === 'string' && value.trim() !== ''
}

function assertQueryLength(value, key) {
  if (Array.from(value).length > MAX_QUERY_CHARS) {
    throw new Error(key + ' must be at most ' + MAX_QUERY_CHARS + ' characters')
  }
  return value
}

/** `search`'s required query: a non-blank string of at most 4096 characters. */
function requiredQuery(args, key) {
  const value = args[key]
  if (typeof value !== 'string') throw new Error(key + ' must be a string')
  if (value.trim() === '') throw new Error(key + ' must be a non-blank string')
  return assertQueryLength(value, key)
}

/**
 * `buildContext`'s optional query. The host drops a blank query (seeds only), so blank, `null`
 * and absent all mean "not supplied"; anything else must be a string of at most 4096 characters.
 */
function optionalQuery(args, key) {
  const value = args[key]
  if (isMissing(value)) return undefined
  if (typeof value !== 'string') throw new Error(key + ' must be a string')
  if (value.trim() === '') return undefined
  return assertQueryLength(value, key)
}

/** An optional integer bound. Omitted -> `undefined` (host default); otherwise `min`..`max`. */
function optionalInteger(value, key, min, max) {
  if (isMissing(value)) return undefined
  if (!Number.isSafeInteger(value) || value < min || value > max) {
    throw new Error(key + ' must be an integer from ' + min + ' through ' + max)
  }
  return value
}

function optionalBoolean(value, key) {
  if (isMissing(value)) return undefined
  if (typeof value !== 'boolean') throw new Error(key + ' must be a boolean')
  return value
}

function optionalEnum(value, key, allowed) {
  if (isMissing(value)) return undefined
  if (typeof value !== 'string' || !allowed.includes(value)) {
    throw new Error(key + ' must be one of: ' + allowed.join(', '))
  }
  return value
}

/**
 * An array of `min`..`max` non-blank strings. Omitted -> `undefined`; an empty array also means
 * "not supplied" when `allowEmpty` is set (for an optional list such as `buildContext`'s seeds).
 */
function optionalStringArray(value, key, min, max, allowEmpty = false) {
  if (isMissing(value)) return undefined
  if (!Array.isArray(value)) throw new Error(key + ' must be an array of strings')
  if (value.length === 0 && allowEmpty) return undefined
  if (value.length < min || value.length > max || !value.every(isNonBlankString)) {
    throw new Error(key + ' must be an array of ' + min + ' through ' + max + ' non-blank strings')
  }
  return [...value]
}

/**
 * Read-only tools for finding Stet posts, Arrows and context.
 *
 * `stet_posts` and `stet_arrows` read `agentState`: the host's export projection. Posts inside a
 * `vault_only` closure and pruned posts are never in it, and neither is an Arrow touching either,
 * so the model cannot reach private or hidden content through a post id, an excerpt, or an Arrow
 * rationale. `stet_search`, `stet_walk` and `stet_context` pass the host's `search`, `walk` and
 * `buildContext` responses through unchanged; those handlers read the same projection server-side.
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
    {
      name: 'stet_search',
      host: 'independent',
      description:
        'Full-text search over Stet post nodes (SQLite FTS5 with bm25 ranking; there are no embeddings or semantic similarity, so use the words the posts themselves use). Returns one hit per matching node, best first: post_id, node_id, kind, rank, score (bm25 normalised into [0, 1)), bm25, a short plain-text excerpt, role and board, plus total (every match before the limit), the terms the query was reduced to, and the limit applied. Only posts that are neither pruned nor vault_only are searched, so every excerpt is export-safe. query is required: non-blank, at most 4096 characters; punctuation and FTS syntax are harmless because it is reduced to alphanumeric terms (a query with no alphanumeric character is an empty result, not an error). limit defaults to 10 (1 through 100).',
      parameters: {
        type: 'object',
        additionalProperties: false,
        required: ['query'],
        properties: {
          query: {
            type: 'string',
            description: 'The words to match, at most 4096 characters. Reduced to alphanumeric terms; punctuation is ignored.',
          },
          limit: { type: 'integer', description: 'Maximum hits to return, 1 through 100. Defaults to 10.' },
        },
      },
      output: SEARCH_OUTPUT,
      async execute(args) {
        const params = { query: requiredQuery(args, 'query') }
        const limit = optionalInteger(args.limit, 'limit', 1, 100)
        if (limit !== undefined) params.limit = limit
        return unwrapEnvelope(await call('search', params))
      },
    },
    {
      name: 'stet_walk',
      host: 'independent',
      description:
        'Bounded, deterministic walk over Stet Arrows starting from seed posts. Results are in discovery order (breadth-first, seeds first) and are not ranked. seed_ids is required: 1 to 16 post ids (a missing post is post_not_found; a pruned or vault_only seed is dropped and counted in stats.dropped_seeds, never returned). Without edge_types the walk follows the semantic set subtag_of, alias_of, answers, next, supports, contradicts, depends_on, synthesizes, echoes; margin/discourse verbs such as follows_up are followed only when named, and the entry "all" follows every type. direction is out, in or both (default both). max_depth (hops from a seed, default 2, 1 through 5), max_nodes (posts returned, seeds included, default 30, 1 through 100) and max_degree (Arrows considered per node, default 12, 1 through 64) bound the traversal. include_proposed (default true) also follows proposed Arrows; pruned Arrows and Arrows touching a non-exportable post are never followed. Returns nodes (post_id, depth, role, board, visibility, created_at, source_ref, title, via_edge_id), the edges followed (the Arrow shape plus direction out/in), one path per node (the Arrows of the first path that reached it), stats counters, and the applied parameters.',
      parameters: {
        type: 'object',
        additionalProperties: false,
        required: ['seed_ids'],
        properties: {
          seed_ids: {
            type: 'array',
            items: { type: 'string' },
            description: '1 to 16 post ids to start from.',
          },
          edge_types: {
            type: 'array',
            items: { type: 'string' },
            description: 'Optional Arrow types to follow (up to 32); "all" follows every type. Omit for the semantic set.',
          },
          direction: {
            type: 'string',
            enum: ['out', 'in', 'both'],
            description: 'Which end of an Arrow to follow from the current post. Defaults to both.',
          },
          max_depth: { type: 'integer', description: 'Hops from a seed, 1 through 5. Defaults to 2.' },
          max_nodes: { type: 'integer', description: 'Posts returned, seeds included, 1 through 100. Defaults to 30.' },
          max_degree: { type: 'integer', description: 'Arrows considered per node, 1 through 64. Defaults to 12.' },
          include_proposed: {
            type: 'boolean',
            description: 'Also follow proposed Arrows. Defaults to true; false follows canon only.',
          },
        },
      },
      output: WALK_OUTPUT,
      async execute(args) {
        const seedIds = optionalStringArray(args.seed_ids, 'seed_ids', 1, 16)
        if (seedIds === undefined) throw new Error('seed_ids must be an array of 1 through 16 post ids')
        const params = { seed_ids: seedIds }
        const edgeTypes = optionalStringArray(args.edge_types, 'edge_types', 1, 32)
        if (edgeTypes !== undefined) params.edge_types = edgeTypes
        const direction = optionalEnum(args.direction, 'direction', ['out', 'in', 'both'])
        if (direction !== undefined) params.direction = direction
        const maxDepth = optionalInteger(args.max_depth, 'max_depth', 1, 5)
        if (maxDepth !== undefined) params.max_depth = maxDepth
        const maxNodes = optionalInteger(args.max_nodes, 'max_nodes', 1, 100)
        if (maxNodes !== undefined) params.max_nodes = maxNodes
        const maxDegree = optionalInteger(args.max_degree, 'max_degree', 1, 64)
        if (maxDegree !== undefined) params.max_degree = maxDegree
        const includeProposed = optionalBoolean(args.include_proposed, 'include_proposed')
        if (includeProposed !== undefined) params.include_proposed = includeProposed
        return unwrapEnvelope(await call('walk', params))
      },
    },
    {
      name: 'stet_context',
      host: 'independent',
      description:
        'Build a cited, token-budgeted context packet from Stet posts: the nodes that best match an optional query plus the posts Arrows reach from optional seed_ids, each item carrying its why-shown trace (hop, why, standing). Returns packet (plain text with an XML-like wrapper, one <item id="post#node" ... why="..."/> header per excerpt; empty when nothing qualified), items (the structured excerpts with score, hop, why, standing and tokens) and stats (tokens is always <= budget). Only exportable posts appear; proposed Arrows are followed but labelled, never promoted. This tool only returns the packet to you: it does not inject anything into the conversation, so read the returned packet yourself. A blank or absent query means seeds only; seed_ids may hold up to 8 post ids. token_budget defaults to 1200 (200 through 4000), candidate_limit (search hits considered) to 24 (1 through 100), expansion_depth (hops from a seed) to 2 (1 through 3), include_proposed to true.',
      parameters: {
        type: 'object',
        additionalProperties: false,
        properties: {
          query: {
            type: 'string',
            description: 'Optional words to match, at most 4096 characters. Blank or absent means seeds only.',
          },
          seed_ids: {
            type: 'array',
            items: { type: 'string' },
            description: 'Optional 1 to 8 post ids that seed the expansion directly.',
          },
          token_budget: { type: 'integer', description: 'Token budget for the packet, 200 through 4000. Defaults to 1200.' },
          candidate_limit: { type: 'integer', description: 'Search hits considered, 1 through 100. Defaults to 24.' },
          expansion_depth: { type: 'integer', description: 'Hops from a seed, 1 through 3. Defaults to 2.' },
          include_proposed: {
            type: 'boolean',
            description: 'Also expand through proposed Arrows (labelled, never promoted). Defaults to true.',
          },
        },
      },
      output: CONTEXT_OUTPUT,
      async execute(args) {
        const params = {}
        const query = optionalQuery(args, 'query')
        if (query !== undefined) params.query = query
        const seedIds = optionalStringArray(args.seed_ids, 'seed_ids', 1, 8, true)
        if (seedIds !== undefined) params.seed_ids = seedIds
        const tokenBudget = optionalInteger(args.token_budget, 'token_budget', 200, 4000)
        if (tokenBudget !== undefined) params.token_budget = tokenBudget
        const candidateLimit = optionalInteger(args.candidate_limit, 'candidate_limit', 1, 100)
        if (candidateLimit !== undefined) params.candidate_limit = candidateLimit
        const expansionDepth = optionalInteger(args.expansion_depth, 'expansion_depth', 1, 3)
        if (expansionDepth !== undefined) params.expansion_depth = expansionDepth
        const includeProposed = optionalBoolean(args.include_proposed, 'include_proposed')
        if (includeProposed !== undefined) params.include_proposed = includeProposed
        // `now_ms` (the host's recency clock) is deliberately not a parameter and never forwarded:
        // only the known keys above are copied, so the host always uses its own clock.
        return unwrapEnvelope(await call('buildContext', params))
      },
    },
  ]
}
