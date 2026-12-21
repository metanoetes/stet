// DSH tools for the Arrow layer.
//
// The agent's only Arrow-writing tool is `stet_link`. It calls the host's `proposeEdge`
// method, which uses the local bot actor: the vault therefore stores the edge as
// `proposed`. A human canonizes or prunes it in the Stet panel (the HTTP route is the
// human's path). There is deliberately no agent-facing status tool.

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
  },
}

const EDGE_OUTPUT = {
  schema: EDGE_SCHEMA,
  render: (_args, value) => [{ type: 'text', text: JSON.stringify(value) }],
}

function unwrapEnvelope(result) {
  if (result !== null && typeof result === 'object' && result.ok === true) return result.value
  const error = result !== null && typeof result === 'object' && result.error
    ? result.error
    : {}
  const failure = new Error(error.message || 'The Stet host refused the Arrow proposal.')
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
      'Propose a typed Arrow (a relation between two Stet posts). The edge is bot-authored and starts as proposed; a human must click Canonize in the Stet panel for it to count. Use tag to point at a trivial tag post, next for the thread reading order (current -> next post), or starts for a thread post -> its first post. Always give a short rationale.',
    parameters: {
      type: 'object',
      additionalProperties: false,
      required: ['source_post_id', 'target_post_id', 'edge_type'],
      properties: {
        source_post_id: { type: 'string', description: 'The Stet post id the Arrow starts at.' },
        target_post_id: { type: 'string', description: 'The Stet post id the Arrow points to.' },
        edge_type: {
          type: 'string',
          enum: ['tag', 'next', 'starts'],
          description: 'The relation: tag (post -> tag post), next (thread reading order), or starts (thread post -> first post).',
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
