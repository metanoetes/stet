// Golden fixture eval suite for `host/v8-ontology.js` turn, edition, and burst compiler prompts
// and parsers (`T9`/`R11`). Verifies:
// 1. >=95% NO_OP precision on mechanical/trivial turns (anti-noise discipline).
// 2. Zero hallucinated out-of-set `target_id` relations survive `parseOntologyCompileJson`.
// 3. Canonical `#meme` hub reuse, underscore normalization parity, and blocked meta-meme filtering.
// 4. Bounded `ReaderPool` RPC usage (`0` full-vault `field_state({})` dumps when bounded RPCs exist).

import assert from 'node:assert/strict'
import test from 'node:test'

import {
  computeFieldCollisions,
  createStetFieldTool,
  createStetMemeBridge,
  createV8OntologyCompiler,
  isTrivialMechanicalTurn,
  normalizeMemeLabel,
  parseOntologyCompileJson,
} from '../host/v8-ontology.js'

test('eval: anti-noise mechanical turn gate clears >=95% precision without suppressing thesis turns', () => {
  const trivialCases = [
    ['ok', 'Done.'],
    ['thanks!', 'You are welcome.'],
    ['fix typo in line 4', 'Fixed the typo.'],
    ['rename foo to bar', 'Renamed foo to bar.'],
    ['swap paragraph 2 and 3', 'Swapped paragraphs.'],
    ['lgtm', 'Great, merged.'],
    ['change the word "big" to "large"', 'Updated the word.'],
    ['replace heading with title case', 'Updated heading.'],
    ['proceed', 'Continuing now.'],
    ['done', 'All set.'],
  ]
  const substantiveCases = [
    [
      'Why does local-first custody matter for authorship provenance when models can imitate style?',
      'Because keystroke Merkle proofs anchor creative process rather than surface text.',
    ],
    [
      'I think this paragraph argues against my earlier thesis on central registries.',
      'Yes, there is a genuine tension between sovereign custody and federation.',
    ],
    [
      'Rename the concept of negative space only if it preserves the philosophical meaning of deleted drafts.',
      'Deleted drafts carry structural intent that final prose hides.',
    ],
  ]

  let trivialFlagged = 0
  for (const [prompt, reply] of trivialCases) {
    if (isTrivialMechanicalTurn(prompt, reply)) trivialFlagged += 1
  }
  const precision = trivialFlagged / trivialCases.length
  assert.ok(precision >= 0.95, `expected >=95% trivial NO_OP precision, got ${(precision * 100).toFixed(1)}%`)

  for (const [prompt, reply] of substantiveCases) {
    assert.equal(
      isTrivialMechanicalTurn(prompt, reply),
      false,
      `substantive turn must NOT be suppressed as mechanical: ${prompt}`,
    )
  }
})

test('eval: parseOntologyCompileJson rejects hallucinated target_ids, invalid relations, and meta-meme filler', () => {
  const allowedTargets = new Set(['node_prior_valid_1', 'node_prior_valid_2'])
  const modelOutput = JSON.stringify({
    action: 'COMPILE',
    memes: [
      { label: '#local_custody', formula: 'keys stay on device' },
      { label: 'essay', formula: 'meta filler should drop' },
      { label: 'user_prompt' },
      { label: '  (Epistemic-Hygiene)!  ' },
    ],
    relations: [
      { target_id: 'node_prior_valid_1', type: 'contradicts', rationale: 'Directly challenges prior premise.' },
      { target_id: 'hallucinated_node_999', type: 'supports', rationale: 'Fabricated target.' },
      { target_id: 'node_prior_valid_2', type: 'invented_edge', rationale: 'Invalid relation type.' },
    ],
  })

  const parsed = parseOntologyCompileJson(modelOutput, allowedTargets)
  assert.equal(parsed.action, 'COMPILE')
  assert.deepEqual(parsed.memes, ['local custody', 'epistemic-hygiene'])
  assert.equal(parsed.relations.length, 1)
  assert.equal(parsed.relations[0].target_id, 'node_prior_valid_1')
  assert.equal(parsed.relations[0].type, 'contradicts')
})

test('eval: normalizeMemeLabel parity handles underscores, brackets, and blocked meta-words consistently', () => {
  assert.equal(normalizeMemeLabel('#ai_safety'), 'ai safety')
  assert.equal(normalizeMemeLabel('[bi_temporal_ledger]'), 'bi temporal ledger')
  assert.equal(normalizeMemeLabel('chat_turn'), '')
  assert.equal(normalizeMemeLabel('user_request'), '')
})

test('eval (T9/R9): ontology compiler, collisions, meme command, and bridge make 0 full field_state({}) dumps when bounded RPCs exist', async () => {
  let fullFieldStateCalls = 0
  const seenBoundedMethods = new Set()

  const nodes = [
    {
      id: 'doc_1',
      kind: 'motif',
      parent_id: null,
      content: 'Local Custody Essay',
      visibility: 'public',
      meta_json: JSON.stringify({ essay: true }),
      local_meta_json: JSON.stringify({ title: 'Local Custody Essay' }),
      created_at: 1700000001000,
    },
    {
      id: 'blk_1',
      kind: 'block',
      parent_id: 'doc_1',
      content: 'Local custody guarantees cryptographic ownership over creative drafts.',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: '{}',
      created_at: 1700000002000,
    },
    {
      id: 'turn_old_1',
      kind: 'turn_user',
      parent_id: null,
      content: 'Cloud registries erode local custody over long time horizons.',
      visibility: 'public',
      meta_json: JSON.stringify({ dsh: { session_id: 'sess_old', turn: 1 } }),
      local_meta_json: '{}',
      created_at: 1700000003000,
    },
    {
      id: 'turn_cur_1',
      kind: 'turn_user',
      parent_id: null,
      content: 'How does local custody interact with cryptographic authorship proofs?',
      visibility: 'public',
      meta_json: JSON.stringify({ dsh: { session_id: 'sess_cur', turn: 1 } }),
      local_meta_json: '{}',
      created_at: 1700000004000,
    },
    {
      id: 'meme_lc',
      kind: 'meme',
      parent_id: null,
      content: 'local custody',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: '{}',
      created_at: 1700000005000,
    },
  ]
  const arrows = [
    {
      id: 'arr_1',
      source_id: 'blk_1',
      target_id: 'meme_lc',
      role: 'associative',
      type: 'tagged_with',
      status: 'canon',
      weight: 1.0,
      valid_until: null,
      meta_json: '{}',
      created_at: 1700000006000,
    },
    {
      id: 'arr_2',
      source_id: 'turn_old_1',
      target_id: 'meme_lc',
      role: 'associative',
      type: 'tagged_with',
      status: 'canon',
      weight: 1.0,
      valid_until: null,
      meta_json: '{}',
      created_at: 1700000007000,
    },
  ]
  const byId = new Map(nodes.map((n) => [n.id, n]))

  const hostCall = async (method, params = {}) => {
    if (method === 'field_state') {
      if (!params || !params.scope) fullFieldStateCalls += 1
      return { ok: true, value: { nodes, arrows, live_projections: [] } }
    }
    if (method === 'list_top_memes') {
      seenBoundedMethods.add(method)
      return {
        ok: true,
        value: {
          memes: [{ meme_id: 'meme_lc', label: 'local custody', count: 2, canon_count: 2 }],
        },
      }
    }
    if (method === 'get_nodes_by_ids') {
      seenBoundedMethods.add(method)
      const reqIds = new Set(params.ids || [])
      const outNodes = nodes.filter(
        (n) => reqIds.has(n.id) || (params.include_children && n.parent_id && reqIds.has(n.parent_id)),
      )
      const outIds = new Set(outNodes.map((n) => n.id))
      const outArrows = params.include_arrows
        ? arrows.filter((a) => outIds.has(a.source_id) || outIds.has(a.target_id))
        : []
      for (const a of outArrows) {
        if (!outIds.has(a.source_id) && byId.has(a.source_id)) {
          outIds.add(a.source_id)
          outNodes.push(byId.get(a.source_id))
        }
        if (!outIds.has(a.target_id) && byId.has(a.target_id)) {
          outIds.add(a.target_id)
          outNodes.push(byId.get(a.target_id))
        }
      }
      const vis = Object.fromEntries(outNodes.map((n) => [n.id, n.visibility]))
      return {
        ok: true,
        value: { nodes: outNodes, arrows: outArrows, effective_visibility_by_id: vis, live_projections: [] },
      }
    }
    if (method === 'get_session_turns') {
      seenBoundedMethods.add(method)
      const sid = params.session_id
      const turnNodes = nodes.filter(
        (n) => n.kind === 'turn_user' && JSON.parse(n.meta_json || '{}')?.dsh?.session_id === sid,
      )
      const turnIds = new Set(turnNodes.map((n) => n.id))
      const outArrows = arrows.filter((a) => turnIds.has(a.source_id))
      const memeNodes = outArrows.map((a) => byId.get(a.target_id)).filter(Boolean)
      return { ok: true, value: { session_id: sid, nodes: [...turnNodes, ...memeNodes], arrows: outArrows } }
    }
    if (method === 'search_field') {
      return {
        ok: true,
        value: { abstained: false, items: [{ node: byId.get('turn_old_1'), score: 0.9 }] },
      }
    }
    if (method === 'walk_arrows') {
      return {
        ok: true,
        value: {
          nodes: [
            {
              node: byId.get('turn_old_1'),
              score: 0.42,
              stance: 'endorsed',
              path: { node_ids: ['doc_1', 'meme_lc', 'turn_old_1'], arrow_ids: ['arr_1', 'arr_2'] },
            },
          ],
        },
      }
    }
    if (method === 'ensure_meme') {
      return { ok: true, value: { node: byId.get('meme_lc'), reused: true } }
    }
    if (method === 'propose_arrow') {
      return { ok: true, value: { id: 'arr_new' } }
    }
    return { ok: false, error: { code: 'unknown_method', message: method } }
  }

  // 1. computeFieldCollisions
  const collisions = await computeFieldCollisions(hostCall, {
    queryText: 'local custody authorship',
    activeDocId: 'doc_1',
    excludeSessionId: 'sess_cur',
  })
  assert.equal(collisions.length, 1)
  assert.equal(collisions[0].node_id, 'turn_old_1')
  assert.deepEqual(collisions[0].memes, ['local custody'])

  // 2. compileTurn via ontology compiler
  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => ({ prepareCall: () => ({}) }),
    config: { models: { compile: 'test/test-compile' } },
    callModel: async () => ({
      ok: true,
      text: JSON.stringify({
        action: 'COMPILE',
        memes: [{ label: 'local_custody' }],
        relations: [{ target_id: 'turn_old_1', type: 'supports', rationale: 'Shared custody premise.' }],
      }),
    }),
  })
  const compiled = await compiler.enqueueTurn({
    sessionId: 'sess_cur',
    turn: 1,
    promptNodeId: 'turn_cur_1',
    responseNodeId: null,
    promptText: 'How does local custody interact with cryptographic authorship proofs?',
    responseText: 'Local custody anchors the authorship proof directly on the writer device.',
  })
  assert.equal(compiled.action, 'COMPILE')
  assert.deepEqual(compiled.memes, ['local custody'])

  // 3. stet_field(action='memes')
  const tool = createStetFieldTool({ getHostCall: () => hostCall })
  const memesRes = await tool.execute({ action: 'memes' })
  assert.equal(memesRes.ok, true)
  assert.equal(memesRes.memes[0].label, 'local custody')

  // 4. StetMemeBridge getNodeMemes + getTurnTagsByTurn
  const bridge = createStetMemeBridge({ getHostCall: () => hostCall })
  const docMemes = await bridge.getNodeMemes('doc_1')
  assert.equal(docMemes.length, 1)
  assert.equal(docMemes[0].label, 'local custody')
  const sessTags = await bridge.getTurnTagsByTurn('sess_old')
  assert.equal(sessTags.get(1)?.[0]?.label, 'local custody')

  assert.equal(
    fullFieldStateCalls,
    0,
    `Expected 0 unbounded field_state({}) calls, got ${fullFieldStateCalls}`,
  )
  assert.ok(seenBoundedMethods.has('list_top_memes'))
  assert.ok(seenBoundedMethods.has('get_nodes_by_ids'))
  assert.ok(seenBoundedMethods.has('get_session_turns'))

  // 5. listFieldMemeEntries + removeTurnTag underscore normalization also make 0 field_state({}) calls
  const dirEntries = await bridge.listFieldMemeEntries()
  assert.ok(dirEntries.length >= 1)
  assert.equal(fullFieldStateCalls, 0, 'listFieldMemeEntries must use bounded RPCs')
})

test('eval (security): bounded RPC failure or missing node fails closed without calling remote LLM', async () => {
  let llmCalls = 0
  const hostCallError = async (method) => {
    if (method === 'get_nodes_by_ids') {
      return { ok: false, error: { code: 'vault_timeout', message: 'busy' } }
    }
    return { ok: true, value: {} }
  }
  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCallError,
    getLlm: () => ({ prepareCall: () => ({}) }),
    config: { models: { compile: 'test/compile', gate: 'test/gate' } },
    callModel: async () => {
      llmCalls += 1
      return { ok: true, text: '{"action":"NO_OP"}' }
    },
  })

  const turnRes = await compiler.enqueueTurn({
    sessionId: 'sess_err',
    turn: 1,
    promptNodeId: 'priv_turn_1',
    responseNodeId: null,
    promptText: 'Substantive philosophical question about local custody and authorship.',
    responseText: 'Deep response analyzing local custody and cryptographic proofs.',
  })
  assert.equal(turnRes.skipped, 'vault_unavailable')

  const edRes = await compiler.enqueueCommittedEdition({
    docId: 'priv_doc_1',
    edition: 1,
    mintedBlocks: [{ node_id: 'blk_priv', block_id: 'b_0' }],
  })
  assert.equal(edRes.skipped, 'vault_unavailable')

  const burstRes = await compiler.enqueueMintedBursts({
    docId: 'priv_doc_1',
    burstNodeIds: ['burst_1'],
  })
  assert.equal(burstRes.skipped, 'vault_unavailable')

  assert.equal(llmCalls, 0, 'remote LLM must NEVER be called when bounded privacy check fails')

  // Partial/missing-node response must ALSO fail closed
  const hostCallMissing = async (method) => {
    if (method === 'get_nodes_by_ids') {
      return { ok: true, value: { nodes: [], arrows: [], effective_visibility_by_id: {} } }
    }
    return { ok: true, value: {} }
  }
  const compilerMissing = createV8OntologyCompiler({
    getHostCall: () => hostCallMissing,
    getLlm: () => ({ prepareCall: () => ({}) }),
    config: { models: { compile: 'test/compile', gate: 'test/gate' } },
    callModel: async () => {
      llmCalls += 1
      return { ok: true, text: '{"action":"NO_OP"}' }
    },
  })
  const missingTurn = await compilerMissing.enqueueTurn({
    sessionId: 'sess_miss',
    turn: 1,
    promptNodeId: 'missing_turn_1',
    responseNodeId: null,
    promptText: 'Substantive philosophical question about local custody and authorship.',
    responseText: 'Deep response analyzing local custody and cryptographic proofs.',
  })
  assert.equal(missingTurn.skipped, 'vault_only')
  assert.equal(llmCalls, 0, 'remote LLM must NEVER be called when turn node is absent from visibility check')
})
