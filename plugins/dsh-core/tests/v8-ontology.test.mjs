// Tests for Stet v8 Ontological Graph Compiler, PPR Field Collision Loop, `stet_field` tool,
// and Stet-backed Meme Bridge (`host/v8-ontology.js`).

import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import test from 'node:test'
import { pathToFileURL } from 'node:url'

import {
  STET_FIELD_TOOL_NAME,
  computeFieldCollisions,
  createStetFieldTool,
  createV8OntologyCompiler,
  isNodeVaultOnly,
  isTrivialMechanicalTurn,
  normalizeMemeLabel,
  parseOntologyCompileJson,
} from '../host/v8-ontology.js'

function createOntologyMockVault() {
  let seq = 0
  const nextId = (prefix) => `${prefix}_${(seq += 1)}`
  const state = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [],
    arrows: [],
    live_projections: [],
    friction: [],
  }

  const hostCall = async (method, params = {}) => {
    if (method === 'field_state') {
      return { ok: true, value: JSON.parse(JSON.stringify(state)) }
    }
    if (method === 'ensure_meme') {
      const clean = normalizeMemeLabel(params.label) || String(params.label || '').trim().toLowerCase()
      const existing = state.nodes.find((n) => n.kind === 'meme' && n.content === clean)
      if (existing) {
        if (typeof params.formula === 'string' && params.formula.trim()) {
          const local = JSON.parse(existing.local_meta_json || '{}')
          if (!local.formula || params.by_human) {
            local.formula = params.formula.trim()
            existing.local_meta_json = JSON.stringify(local)
          }
        }
        return { ok: true, value: { node: JSON.parse(JSON.stringify(existing)), reused: true } }
      }
      const localMeta = typeof params.formula === 'string' && params.formula.trim()
        ? JSON.stringify({ formula: params.formula.trim() })
        : '{}'
      const node = {
        id: nextId('meme'),
        kind: 'meme',
        author_role: params.by_human ? 'human' : 'bot',
        parent_id: null,
        content: clean,
        visibility: 'public',
        meta_json: '{}',
        local_meta_json: localMeta,
        created_at: 1700000000000 + seq,
        author_sig: 'bb'.repeat(64),
      }
      state.nodes.push(node)
      return { ok: true, value: { node: JSON.parse(JSON.stringify(node)), reused: false } }
    }
    if (method === 'propose_arrow' || method === 'create_arrow') {
      const isHuman = method === 'create_arrow'
      const dup = state.arrows.find(
        (a) =>
          a.source_id === params.source_id
          && a.target_id === params.target_id
          && a.role === params.role
          && a.type === params.type
          && a.status !== 'pruned',
      )
      if (dup && !isHuman) return { ok: true, value: JSON.parse(JSON.stringify(dup)) }
      const arrow = {
        id: nextId('arr'),
        source_id: params.source_id,
        target_id: params.target_id,
        role: params.role,
        type: params.type,
        status: isHuman ? 'canon' : 'proposed',
        weight: isHuman ? 1.0 : 0.25,
        valid_from: 1700000000000 + seq,
        valid_until: null,
        meta_json: JSON.stringify({ rationale: params.rationale || '' }),
        created_at: 1700000000000 + seq,
      }
      state.arrows.push(arrow)
      return { ok: true, value: JSON.parse(JSON.stringify(arrow)) }
    }
    if (method === 'attest_arrow') {
      const arrow = state.arrows.find((a) => a.id === params.arrow_id)
      if (!arrow) return { ok: false, error: { code: 'not_found', message: 'arrow not found' } }
      arrow.status = params.standing
      arrow.weight = params.standing === 'canon' ? 1.0 : 0.0
      return { ok: true, value: { arrow: JSON.parse(JSON.stringify(arrow)) } }
    }
    if (method === 'create_trace_gloss') {
      const node = {
        id: nextId('gloss'),
        kind: 'trace_gloss',
        author_role: 'bot',
        parent_id: params.doc_id,
        content: params.summary,
        visibility: 'public',
        meta_json: JSON.stringify({
          doc_id: params.doc_id,
          block_id: params.block_id,
          burst_id: params.burst_id,
          gloss_kind: params.gloss_kind,
        }),
        local_meta_json: '{}',
        created_at: 1700000000000 + seq,
        author_sig: 'cc'.repeat(64),
      }
      state.nodes.push(node)
      return { ok: true, value: { node: JSON.parse(JSON.stringify(node)), arrow_id: nextId('arr'), already_exists: false } }
    }
    if (method === 'get_recent_friction_events') {
      return { ok: true, value: { available: true, events: state.friction.filter((f) => f.doc_id === params.doc_id) } }
    }
    if (method === 'search_field') {
      const q = String(params.query || '').toLowerCase()
      const items = state.nodes
        .filter((n) => q.split(/\s+/).some((tok) => tok.length >= 3 && n.content.toLowerCase().includes(tok)))
        .map((node, idx) => ({ node, score: 0.9 - idx * 0.05, confidence: 0.9, routes: [] }))
      return { ok: true, value: { abstained: items.length === 0, items } }
    }
    if (method === 'walk_arrows') {
      // Simulate undirected 2-hop PPR across active arrows (seed -> shared meme -> colliding disparate text!)
      const active = state.arrows.filter((a) => a.status !== 'pruned' && !a.valid_until)
      const seeds = new Set(params.seed_ids || [])
      const scores = new Map()
      const paths = new Map()
      for (const s of seeds) {
        scores.set(s, 0.4)
        paths.set(s, { node_ids: [s], arrow_ids: [] })
      }
      const neighbors = (id) =>
        active
          .filter((a) => a.source_id === id || a.target_id === id)
          .map((a) => ({ other: a.source_id === id ? a.target_id : a.source_id, arrow: a }))

      for (const s of seeds) {
        for (const h1 of neighbors(s)) {
          const s1 = 0.25 * h1.arrow.weight
          if (s1 > (scores.get(h1.other) || 0)) {
            scores.set(h1.other, s1)
            paths.set(h1.other, { node_ids: [s, h1.other], arrow_ids: [h1.arrow.id] })
          }
          for (const h2 of neighbors(h1.other)) {
            if (seeds.has(h2.other)) continue
            const s2 = 0.16 * h1.arrow.weight * h2.arrow.weight
            if (s2 > (scores.get(h2.other) || 0)) {
              scores.set(h2.other, s2)
              paths.set(h2.other, {
                node_ids: [s, h1.other, h2.other],
                arrow_ids: [h1.arrow.id, h2.arrow.id],
              })
            }
          }
        }
      }
      const nodes = [...scores.entries()]
        .map(([id, score]) => ({
          node: state.nodes.find((n) => n.id === id),
          score,
          path: paths.get(id),
        }))
        .filter((item) => item.node)
        .sort((a, b) => b.score - a.score)
      return { ok: true, value: { abstained: nodes.length === 0, nodes, arrows: active, witnesses: [] } }
    }
    return { ok: false, error: { code: 'unknown_method', message: `unknown ${method}` } }
  }

  return { state, hostCall }
}

test('anti-noise pre-filter & meme normalizer reject trivial edits ("Sally to Susan") and meta-chat junk tags', () => {
  assert.equal(isTrivialMechanicalTurn('ok', 'Done.'), true)
  assert.equal(
    isTrivialMechanicalTurn('read the composition and change all the names Sally to Susan', 'Replaced 3 occurrences.'),
    true,
  )
  assert.equal(
    isTrivialMechanicalTurn(
      'Why does local-first custody matter for unfinished intellectual drafts?',
      'Because centralizing rough drafts inside third-party platforms induces self-censorship.',
    ),
    false,
  )

  assert.equal(normalizeMemeLabel('#Essay'), '')
  assert.equal(normalizeMemeLabel('user request'), '')
  assert.equal(normalizeMemeLabel('markdown'), '')
  assert.equal(normalizeMemeLabel('  #Epistemic Sovereignty! '), 'epistemic sovereignty')

  const parsed = parseOntologyCompileJson(
    '```json\n{"action":"COMPILE","memes":["Essay","Epistemic Sovereignty","epistemic sovereignty"],"relations":[{"target_id":"n_valid","type":"contradicts","rationale":"Challenges central custody."},{"target_id":"n_fake","type":"supports","rationale":"Not in allowed set."}]}\n```',
    new Set(['n_valid']),
  )
  assert.deepEqual(parsed, {
    action: 'COMPILE',
    memes: ['epistemic sovereignty'],
    relations: [{ target_id: 'n_valid', type: 'contradicts', rationale: 'Challenges central custody.' }],
  })
})

test('v8 Ontological Compiler links turns, committed essay blocks, and high-friction bursts onto shared #meme hubs and surfaces PPR collisions', async () => {
  const { state, hostCall } = createOntologyMockVault()

  // Seed an older chat turn in session A and an active essay + committed block in the vault
  state.nodes.push(
    {
      id: 'turn_old_u1',
      kind: 'turn_user',
      content: 'How does platform custody distort early-stage writing?',
      visibility: 'public',
      meta_json: JSON.stringify({ dsh: { session_id: 'sess_older', turn: 1 } }),
      local_meta_json: '{"board":"dsh"}',
      created_at: 1700000000100,
    },
    {
      id: 'turn_old_a1',
      kind: 'turn_assistant',
      parent_id: 'turn_old_u1',
      content: 'Cloud surveillance flattens risky rough drafts into consensus prose.',
      visibility: 'public',
      meta_json: JSON.stringify({ dsh: { session_id: 'sess_older', turn: 1 } }),
      local_meta_json: '{"board":"dsh"}',
      created_at: 1700000000110,
    },
    {
      id: 'essay_1',
      kind: 'motif',
      content: '# Private Cryptography for Rough Thought',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: JSON.stringify({ essay: true, title: 'Private Cryptography for Rough Thought' }),
      created_at: 1700000000200,
    },
    {
      id: 'blk_essay_1_b0',
      kind: 'block',
      parent_id: 'essay_1',
      content: 'Owning cryptographic keys protects rough hypotheses before publication.',
      visibility: 'public',
      meta_json: JSON.stringify({ settled_from: { doc_id: 'essay_1', block_id: 'b_0', edition: 1 } }),
      local_meta_json: '{}',
      created_at: 1700000000250,
    },
  )
  state.live_projections.push({
    doc_id: 'essay_1',
    block_id: 'b_0',
    ordinal: 0,
    kind: 'paragraph',
    content: 'Owning cryptographic keys protects rough hypotheses before publication.',
  })
  state.friction.push({
    doc_id: 'essay_1',
    burst_id: 42,
    block_id: 'b_0',
    high_friction: true,
    is_revision: true,
  })

  const fakeLlm = { prepareCall: () => ({}) }
  const modelPrompts = []
  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => fakeLlm,
    config: { models: { compile: 'zai/glm-5.4' } },
    callModel: async ({ prompt }) => {
      modelPrompts.push(prompt.user)
      if (prompt.user.includes('Burst telemetry:')) {
        return {
          ok: true,
          text: JSON.stringify({
            action: 'GLOSS',
            kind: 'structural_cut',
            summary: 'Cut hedging caveat to foreground cryptographic custody.',
            memes: ['epistemic sovereignty'],
          }),
        }
      }
      if (prompt.user.includes('Committed Edition')) {
        return {
          ok: true,
          text: JSON.stringify({
            action: 'COMPILE',
            blocks: [
              {
                node_id: 'blk_essay_1_b0',
                memes: ['epistemic sovereignty'],
                relations: [],
              },
            ],
          }),
        }
      }
      return {
        ok: true,
        text: JSON.stringify({
          action: 'COMPILE',
          memes: ['epistemic sovereignty', 'draft privacy'],
          relations: [],
        }),
      }
    },
  })

  // 1. Trivial turn ("change Sally to Susan") is skipped with ZERO LLM calls and ZERO bogus tags!
  const trivial = await compiler.enqueueTurn({
    promptNodeId: 'turn_trivial',
    responseNodeId: 'turn_trivial_a',
    sessionId: 'sess_now',
    turn: 1,
    promptText: 'read the composition and change all the names Sally to Susan',
    responseText: 'Replaced 3 occurrences of Sally with Susan.',
    provider: 'zai',
    model: 'glm-5.4',
  })
  assert.equal(trivial.skipped, 'trivial_turn')
  assert.equal(modelPrompts.length, 0)

  // 2. Substantive older turn compiles `#epistemic sovereignty` + `#draft privacy`
  const compiledTurn = await compiler.enqueueTurn({
    promptNodeId: 'turn_old_u1',
    responseNodeId: 'turn_old_a1',
    sessionId: 'sess_older',
    turn: 1,
    promptText: 'How does platform custody distort early-stage writing?',
    responseText: 'Cloud surveillance flattens risky rough drafts into consensus prose.',
    provider: 'zai',
    model: 'glm-5.4',
  })
  assert.equal(compiledTurn.action, 'COMPILE')

  // 3. Committing Edition 1 of `essay_1` reuses the exact same `#epistemic sovereignty` meme hub!
  const compiledEd = await compiler.enqueueCommittedEdition({
    docId: 'essay_1',
    edition: 1,
    mintedBlocks: [{ block_id: 'b_0', node_id: 'blk_essay_1_b0' }],
  })
  assert.equal(compiledEd.action, 'COMPILE')
  const memeNodes = state.nodes.filter((n) => n.kind === 'meme')
  assert.equal(
    memeNodes.filter((m) => m.content === 'epistemic sovereignty').length,
    1,
    'turn and essay converged onto the single shared #epistemic sovereignty meme node',
  )

  // 4. High-friction burst compiles an idempotent `trace_gloss` node linked to `#epistemic sovereignty`
  const glossRes = await compiler.enqueuePulseFriction({ docId: 'essay_1' })
  assert.equal(glossRes.action, 'GLOSS')
  assert.equal(state.nodes.filter((n) => n.kind === 'trace_gloss').length, 1)

  // 5. Pre-step PPR collision pass while working on `essay_1` in a brand-new chat `sess_current`
  //    collides directly with the disparate older chat turn `turn_old_u1` via `#epistemic sovereignty`!
  const collisions = await compiler.refreshPreStepCollisions({
    promptText: 'Expand the argument on owning keys.',
    activeDocId: 'essay_1',
    sessionId: 'sess_current',
  })
  assert.ok(collisions.some((c) => c.node_id === 'turn_old_u1'), 'disparate chat turn surfaced via PPR collision')
  const hit = collisions.find((c) => c.node_id === 'turn_old_u1')
  assert.ok(hit.memes.includes('epistemic sovereignty'))
  assert.match(compiler.getCollisionsPromptText(), /#epistemic sovereignty/)

  await compiler.dispose()
})

test('stet_field tool passes real @deepseek-ai/dsh-tools schema & output validation', async (t) => {
  const dshToolsPath = resolve(
    dirname(process.execPath),
    '../lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/dsh-tools/lib/index.js',
  )
  if (!existsSync(dshToolsPath)) {
    t.skip('@deepseek-ai/dsh-tools not installed')
    return
  }
  const ToolsMod = await import(pathToFileURL(dshToolsPath).href)
  const { hostCall } = createOntologyMockVault()
  const tool = createStetFieldTool({ getHostCall: () => hostCall, getActiveDocId: () => null })

  assert.equal(tool.name, STET_FIELD_TOOL_NAME)
  ToolsMod.assertObjectJsonSchema(tool.parameters)
  ToolsMod.assertSupportedJsonSchema(tool.output.schema)

  const outMemes = await tool.execute({ action: 'memes' })
  assert.deepEqual(ToolsMod.validateJsonSchemaValue(tool.output.schema, outMemes, ''), [])
  const outCollide = await tool.execute({ action: 'collide', query: 'sovereignty' })
  assert.deepEqual(ToolsMod.validateJsonSchemaValue(tool.output.schema, outCollide, ''), [])
})

test('enqueueMintedBursts compiles fluent zero-friction bursts into #meme hubs and cross-text relations', async () => {
  const { state, hostCall } = createOntologyMockVault()
  state.nodes.push(
    {
      id: 'prior_turn_1',
      kind: 'turn_user',
      content: 'Why keep biometric writing traces inside encrypted local storage?',
      visibility: 'public',
      meta_json: JSON.stringify({ dsh: { session_id: 'sess_1', turn: 1 } }),
      local_meta_json: '{"board":"dsh"}',
      created_at: 1700000000100,
    },
    {
      id: 'essay_fluent',
      kind: 'motif',
      content: '# Fluent Drafting',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: JSON.stringify({ essay: true }),
      created_at: 1700000000200,
    },
    {
      id: 'burst_fluent_1',
      kind: 'snapshot',
      parent_id: 'essay_fluent',
      content: 'Biometric keystroke rhythms belong strictly to the author inside local encrypted storage.',
      visibility: 'staged',
      meta_json: JSON.stringify({
        snapshot_role: 'l2_burst',
        burst: {
          burst_ord: 0,
          block_id: 'b_0',
          high_friction: false,
          is_revision: false,
          posture: 'rollover',
          inserted_text: 'Biometric keystroke rhythms belong strictly to the author inside local encrypted storage.',
          deleted_text: '',
        },
      }),
      local_meta_json: '{"board":"burst"}',
      created_at: 1700000000250,
    },
  )

  const fakeLlm = { prepareCall: () => ({}) }
  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => fakeLlm,
    config: { ontology: { model: { provider: 'deepseek', model: 'deepseek-chat' } } },
    callModel: async () => ({
      ok: true,
      text: JSON.stringify({
        action: 'COMPILE',
        blocks: [
          {
            node_id: 'burst_fluent_1',
            memes: ['biometric sovereignty'],
            relations: [
              {
                target_id: 'prior_turn_1',
                type: 'supports',
                rationale: 'Reinforces keeping biometric writing traces inside local encrypted storage.',
              },
            ],
          },
        ],
      }),
    }),
  })

  const res = await compiler.enqueueMintedBursts({
    docId: 'essay_fluent',
    burstNodeIds: ['burst_fluent_1'],
  })
  assert.equal(res.action, 'COMPILE')
  assert.equal(res.wrote, 2)
  assert.ok(state.nodes.some((n) => n.kind === 'meme' && n.content === 'biometric sovereignty'))
  assert.ok(
    state.arrows.some(
      (a) => a.source_id === 'burst_fluent_1' && a.target_id === 'prior_turn_1' && a.type === 'supports',
    ),
    'fluent zero-friction burst node is wired directly into cross-text semantic relations',
  )

  // Revision burst with both kept and deleted (ghost) text extracts ghost_memes + `[kept] --supersedes--> [deleted]`
  state.nodes.push({
    id: 'burst_rewrite_2',
    kind: 'snapshot',
    parent_id: 'essay_fluent',
    content: '+ Local encryption guarantees autonomy.  (− Cloud custody scales fast.)',
    visibility: 'staged',
    meta_json: JSON.stringify({
      snapshot_role: 'l2_burst',
      burst: {
        burst_ord: 1,
        block_id: 'b_0',
        high_friction: false,
        is_revision: true,
        posture: 'revision',
        inserted_text: 'Local encryption guarantees autonomy.',
        deleted_text: 'Cloud custody scales fast.',
      },
    }),
    local_meta_json: '{"board":"burst"}',
    created_at: 1700000000300,
  })

  const compilerGhost = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => fakeLlm,
    config: { ontology: { model: { provider: 'deepseek', model: 'deepseek-chat' } } },
    callModel: async ({ prompt }) => {
      assert.match(prompt.user, /Deleted \(ghost\): Cloud custody scales fast\./)
      return {
        ok: true,
        text: JSON.stringify({
          action: 'COMPILE',
          blocks: [
            {
              node_id: 'burst_rewrite_2',
              memes: ['local encryption'],
              ghost_memes: ['cloud custody'],
              meme_relations: [
                {
                  source: 'local encryption',
                  target: 'cloud custody',
                  type: 'supersedes',
                  rationale: 'Local encryption replaced abandoned cloud custody framing.',
                },
              ],
            },
          ],
        }),
      }
    },
  })

  const resGhost = await compilerGhost.enqueueMintedBursts({
    docId: 'essay_fluent',
    burstNodeIds: ['burst_rewrite_2'],
  })
  assert.equal(resGhost.action, 'COMPILE')
  const keptNode = state.nodes.find((n) => n.kind === 'meme' && n.content === 'local encryption')
  const ghostNode = state.nodes.find((n) => n.kind === 'meme' && n.content === 'cloud custody')
  assert.ok(keptNode && ghostNode, 'both kept and ghost #memes are ensured')
  assert.ok(
    state.arrows.some(
      (a) => a.source_id === keptNode.id && a.target_id === ghostNode.id && a.type === 'supersedes',
    ),
    'kept meme supersedes deleted ghost meme in vault arrows',
  )

  // Debounced episode batching: 3 rapid bursts coalesce into ONE single LLM batch call
  // passing current draft text + all 3 bursts, tagging kept (survived:true) & ghost (survived:false)!
  state.nodes.push(
    {
      id: 'burst_ep_1',
      kind: 'snapshot',
      parent_id: 'essay_fluent',
      content: 'First draft leans on centralized APIs.',
      visibility: 'staged',
      meta_json: JSON.stringify({
        snapshot_role: 'l2_burst',
        burst: { burst_ord: 2, block_id: 'b_1', posture: 'fluent', inserted_text: 'First draft leans on centralized APIs.', deleted_text: '' },
      }),
      local_meta_json: '{"board":"burst"}',
      created_at: 1700000000400,
    },
    {
      id: 'burst_ep_2',
      kind: 'snapshot',
      parent_id: 'essay_fluent',
      content: '[cut] − centralized APIs',
      visibility: 'staged',
      meta_json: JSON.stringify({
        snapshot_role: 'l2_burst',
        burst: { burst_ord: 3, block_id: 'b_1', posture: 'cut', inserted_text: '', deleted_text: 'centralized APIs' },
      }),
      local_meta_json: '{"board":"burst"}',
      created_at: 1700000000450,
    },
    {
      id: 'burst_ep_3',
      kind: 'snapshot',
      parent_id: 'essay_fluent',
      content: 'Local-first keys eliminate custody risk.',
      visibility: 'staged',
      meta_json: JSON.stringify({
        snapshot_role: 'l2_burst',
        burst: { burst_ord: 4, block_id: 'b_1', posture: 'fluent', inserted_text: 'Local-first keys eliminate custody risk.', deleted_text: '' },
      }),
      local_meta_json: '{"board":"burst"}',
      created_at: 1700000000500,
    },
  )

  let batchCallCount = 0
  let batchPromptUser = ''
  const proposedPayloads = []
  const batchCompiler = createV8OntologyCompiler({
    getHostCall: () => async (method, params) => {
      if (method === 'propose_arrow') proposedPayloads.push(params)
      return hostCall(method, params)
    },
    getLlm: () => fakeLlm,
    episodeDebounceMs: 35,
    config: { ontology: { model: { provider: 'deepseek', model: 'deepseek-chat' } } },
    callModel: async ({ prompt }) => {
      batchCallCount += 1
      batchPromptUser = prompt.user
      return {
        ok: true,
        text: JSON.stringify({
          action: 'COMPILE',
          memes: ['self-custody keys'],
          ghost_memes: ['centralized api dependency'],
          meme_relations: [
            {
              source: 'self-custody keys',
              target: 'centralized api dependency',
              type: 'supersedes',
              rationale: 'Self-custody keys replaced abandoned centralized API dependency.',
            },
          ],
        }),
      }
    },
  })

  batchCompiler.scheduleBurstEpisode({ docId: 'essay_fluent', burstNodeIds: ['burst_ep_1'] })
  batchCompiler.scheduleBurstEpisode({ docId: 'essay_fluent', burstNodeIds: ['burst_ep_2'] })
  batchCompiler.scheduleBurstEpisode({ docId: 'essay_fluent', burstNodeIds: ['burst_ep_3'] })
  await new Promise((r) => setTimeout(r, 90))
  await batchCompiler.dispose()

  assert.equal(batchCallCount, 1, '3 rapid bursts must coalesce into ONE debounced LLM episode batch')
  assert.match(batchPromptUser, /burst_ep_1/)
  assert.match(batchPromptUser, /burst_ep_2/)
  assert.match(batchPromptUser, /burst_ep_3/)
  assert.ok(proposedPayloads.some((p) => p.type === 'tagged_with' && p.survived === true))
  assert.ok(proposedPayloads.some((p) => p.type === 'tagged_with' && p.survived === false))
  assert.ok(proposedPayloads.some((p) => p.type === 'supersedes'))

  await compilerGhost.dispose()
  await compiler.dispose()
})

test('createV8SemanticEmbedder Matryoshka-normalizes 1536-d vectors to 384-d, backfills, and supplies query_embedding', async () => {
  const { createV8SemanticEmbedder, projectToUnit384 } = await import('../host/v8-embedder.js')
  const { computeFieldCollisions } = await import('../host/v8-ontology.js')

  const raw1536 = Array.from({ length: 1536 }, (_, i) => (i === 0 ? 3 : i === 1 ? 4 : 0.01))
  const unit384 = projectToUnit384(raw1536)
  assert.equal(unit384.length, 384)
  const norm = Math.sqrt(unit384.reduce((acc, v) => acc + v * v, 0))
  assert.ok(Math.abs(norm - 1.0) < 1e-5, 'projected 384-d vector is L2 unit-normalized')

  const upserted = []
  let capturedSearchParams = null
  const mockHostCall = async (method, params) => {
    if (method === 'list_unembedded_nodes') {
      return {
        ok: true,
        value: {
          model: params.model,
          items: [{ node_id: 'n_sem_1', kind: 'block', content: 'Leaving the startup behind.' }],
        },
      }
    }
    if (method === 'upsert_embedding') {
      upserted.push(params)
      return { ok: true, value: { ok: true, node_id: params.node_id } }
    }
    if (method === 'field_state') {
      return {
        ok: true,
        value: {
          nodes: [{ id: 'n_sem_1', kind: 'block', content: 'Leaving the startup behind.', visibility: 'public', meta_json: '{}', local_meta_json: '{}' }],
          arrows: [],
          live_projections: [],
        },
      }
    }
    if (method === 'search_field') {
      capturedSearchParams = params
      return { ok: true, value: { abstained: false, items: [{ node: { id: 'n_sem_1', kind: 'block', content: 'Leaving the startup behind.' }, score: 0.9 }] } }
    }
    if (method === 'walk_arrows') {
      return { ok: true, value: { abstained: false, nodes: [{ node: { id: 'n_sem_1', kind: 'block', content: 'Leaving the startup behind.', meta_json: '{}', local_meta_json: '{}' }, score: 0.85 }] } }
    }
    return { ok: true, value: null }
  }

  const embedder = createV8SemanticEmbedder({
    getHostCall: () => mockHostCall,
    config: { embedding: { model: 'test-mrl-1536' } },
    embedFn: async (texts) => texts.map(() => raw1536),
  })
  assert.equal(embedder.isActive(), true)

  const backfill = await embedder.backfillOnce()
  assert.equal(backfill.embedded, 1)
  assert.equal(upserted.length, 1)
  assert.equal(upserted[0].model, 'test-mrl-1536')
  assert.equal(upserted[0].embedding.length, 384)

  await computeFieldCollisions(mockHostCall, {
    queryText: 'walking away from my cofounder',
    semanticEmbedder: embedder,
  })
  assert.ok(Array.isArray(capturedSearchParams?.query_embedding), 'search_field receives 384-d query_embedding')
  assert.equal(capturedSearchParams.query_embedding.length, 384)
  embedder.dispose()
})

test('role-based model routing prevents frontier chat-model hijack, routes gloss to cheap gate slot, preserves formulas, and skips vault_only', async () => {
  const { state, hostCall } = createOntologyMockVault()
  state.nodes.push(
    {
      id: 'turn_public_u',
      kind: 'turn_user',
      content: 'How does coarse-graining commute with dynamical evolution across scales?',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: '{"board":"dsh"}',
      created_at: 1700000000100,
    },
    {
      id: 'turn_secret_u',
      kind: 'turn_user',
      content: 'Private journal entry that is marked vault_only and must never hit remote models.',
      visibility: 'vault_only',
      meta_json: '{}',
      local_meta_json: '{"board":"dsh"}',
      created_at: 1700000000120,
    },
    {
      id: 'essay_pub',
      kind: 'motif',
      content: '# Constellation Architecture',
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: JSON.stringify({ essay: true }),
      created_at: 1700000000200,
    },
  )
  state.live_projections.push({
    doc_id: 'essay_pub',
    block_id: 'b_0',
    ordinal: 0,
    kind: 'paragraph',
    content: 'A lawful perspective commutes with the system dynamics on the timescale that matters.',
  })
  state.friction.push({
    doc_id: 'essay_pub',
    burst_id: 7,
    block_id: 'b_0',
    high_friction: true,
    is_revision: true,
  })

  const fakeLlm = { prepareCall: () => ({}) }
  const invokedRoutes = []
  let dynamicRouting = null

  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => fakeLlm,
    getAgentDefaultModel: () => ({
      currentSelection: () => ({ provider: 'anthropic', model: 'claude-opus-4-6' }),
    }),
    getModelRouting: () => dynamicRouting,
    callModel: async ({ route, prompt }) => {
      invokedRoutes.push(`${route.provider}/${route.model}`)
      if (prompt.user.includes('Burst telemetry:')) {
        return {
          ok: true,
          text: JSON.stringify({
            action: 'GLOSS',
            kind: 'refinement',
            summary: 'Tightened lumpability definition.',
            memes: ['lumpability'],
          }),
        }
      }
      return {
        ok: true,
        text: JSON.stringify({
          action: 'COMPILE',
          memes: [
            {
              label: 'lumpability',
              formula: 'coarse_grain(evolve(s)) == evolve_macro(coarse_grain(s))',
            },
          ],
          relations: [],
        }),
      }
    },
  })

  // 1. With no `compile` slot configured, foreground `anthropic/claude-opus-4-6` is NEVER hijacked!
  const skippedHijack = await compiler.enqueueTurn({
    promptNodeId: 'turn_public_u',
    responseNodeId: 'turn_public_u',
    sessionId: 'sess_1',
    turn: 1,
    promptText: 'How does coarse-graining commute with dynamical evolution across scales?',
    responseText: 'Only lumpable partitions predict their own future state.',
    provider: 'anthropic',
    model: 'claude-opus-4-6',
  })
  assert.equal(skippedHijack.skipped, 'no_compile_model_configured')
  assert.equal(invokedRoutes.length, 0)

  // 2. Live-update vault routing: cheap `compile` + ultra-cheap `gate` take effect immediately!
  dynamicRouting = {
    config: {
      compile: { route: 'deepseek/deepseek-chat', enabled: true },
      gate: { route: 'google/gemini-2.5-flash-lite', enabled: true },
    },
  }

  // 3. `vault_only` turn is strictly skipped with 0 remote LLM calls!
  const skippedSecret = await compiler.enqueueTurn({
    promptNodeId: 'turn_secret_u',
    responseNodeId: 'turn_secret_u',
    sessionId: 'sess_secret',
    turn: 1,
    promptText: 'Private journal entry that is marked vault_only and must never hit remote models.',
    responseText: 'Private reflection.',
    provider: 'anthropic',
    model: 'claude-opus-4-6',
  })
  assert.equal(skippedSecret.skipped, 'vault_only')
  assert.equal(invokedRoutes.length, 0)

  // 4. Public turn compiles via `deepseek/deepseek-chat` and stores structural `formula` on `#lumpability`!
  const okTurn = await compiler.enqueueTurn({
    promptNodeId: 'turn_public_u',
    responseNodeId: 'turn_public_u',
    sessionId: 'sess_1',
    turn: 2,
    promptText: 'How does coarse-graining commute with dynamical evolution across scales?',
    responseText: 'Only lumpable partitions predict their own future state.',
    provider: 'anthropic',
    model: 'claude-opus-4-6',
  })
  assert.equal(okTurn.action, 'COMPILE')
  assert.equal(okTurn.model, 'deepseek/deepseek-chat')
  const lumpMeme = state.nodes.find((n) => n.kind === 'meme' && n.content === 'lumpability')
  assert.ok(lumpMeme)
  assert.equal(
    JSON.parse(lumpMeme.local_meta_json).formula,
    'coarse_grain(evolve(s)) == evolve_macro(coarse_grain(s))',
  )

  // 5. High-friction burst gloss routes to the ultra-cheap `gate` slot (`google/gemini-2.5-flash-lite`)!
  const okGloss = await compiler.enqueuePulseFriction({ docId: 'essay_pub' })
  assert.equal(okGloss.action, 'GLOSS')
  assert.equal(okGloss.model, 'google/gemini-2.5-flash-lite')
  assert.deepEqual(invokedRoutes, ['deepseek/deepseek-chat', 'google/gemini-2.5-flash-lite'])

  await compiler.dispose()
})

test('isNodeVaultOnly, meme visibility filtering, refDocs filtering, friction gloss check, and embedder model normalization hold under cycles & secret hubs', async () => {
  const { normalizeEmbeddingModelId, createV8SemanticEmbedder } = await import('../host/v8-embedder.js')
  assert.equal(normalizeEmbeddingModelId('ollama/nomic-embed-text'), 'nomic-embed-text')
  assert.equal(normalizeEmbeddingModelId('OLLAMA/bge-m3'), 'bge-m3')
  assert.equal(normalizeEmbeddingModelId('local/all-MiniLM-L6-v2'), 'all-MiniLM-L6-v2')
  assert.equal(normalizeEmbeddingModelId('text-embedding-3-small'), 'text-embedding-3-small')
  const emb = createV8SemanticEmbedder({ config: { embedding: { model: 'Ollama/nomic-embed-text' } } })
  assert.equal(emb.model, 'nomic-embed-text')
  emb.dispose()

  const { state, hostCall } = createOntologyMockVault()
  state.nodes.push(
    { id: 'pub_doc', kind: 'motif', parent_id: null, content: 'Public manifesto on sovereign tools.', visibility: 'public', meta_json: '{}', local_meta_json: '{"essay":true}', created_at: 100 },
    { id: 'sec_root', kind: 'motif', parent_id: null, content: 'SECRET_ROOT_TEXT', visibility: 'vault_only', meta_json: '{}', local_meta_json: '{"essay":true}', created_at: 101 },
    { id: 'sec_mid', kind: 'block', parent_id: 'sec_root', content: 'SECRET_MID_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 102 },
    { id: 'sec_leaf', kind: 'block', parent_id: 'sec_mid', content: 'SECRET_LEAF_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 103 },
    { id: 'otr_doc', kind: 'motif', parent_id: null, content: 'SECRET_OTR_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{"essay":true,"off_the_record":true}', created_at: 104 },
    { id: 'shred_doc', kind: 'motif', parent_id: null, content: 'SECRET_SHRED_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{"shredded":true}', created_at: 105 },
    { id: 'pruned_doc', kind: 'motif', parent_id: null, content: 'PRUNED_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{"ui_state":"pruned"}', created_at: 106 },
    { id: 'causal_tainted', kind: 'block', parent_id: null, content: 'SECRET_CAUSAL_TEXT', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 107 },
    { id: 'meme_secret_only', kind: 'meme', parent_id: null, content: 'secret diary topic', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 108 },
    { id: 'meme_vault_only', kind: 'meme', parent_id: null, content: 'vault only meme', visibility: 'vault_only', meta_json: '{}', local_meta_json: '{}', created_at: 109 },
    { id: 'meme_shared', kind: 'meme', parent_id: null, content: 'sovereign tools', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 110 },
    { id: 'turn_pub', kind: 'turn_user', parent_id: null, content: 'Question referencing sovereign tools and essays.', visibility: 'public', meta_json: '{"dsh":{"session_id":"s_pub","turn":1}}', local_meta_json: '{}', created_at: 111 },
  )
  state.arrows.push(
    { id: 'a_causal_1', source_id: 'causal_tainted', target_id: 'sec_root', role: 'causal', type: 'replies_to', status: 'canon', weight: 1.0, valid_until: null },
    { id: 'a_causal_cycle', source_id: 'sec_root', target_id: 'causal_tainted', role: 'causal', type: 'forks_from', status: 'canon', weight: 1.0, valid_until: null },
    { id: 'a_tag_sec_only', source_id: 'sec_root', target_id: 'meme_secret_only', role: 'associative', type: 'tagged_with', status: 'canon', weight: 1.0, valid_until: null },
    { id: 'a_tag_shared_sec', source_id: 'sec_root', target_id: 'meme_shared', role: 'associative', type: 'tagged_with', status: 'canon', weight: 1.0, valid_until: null },
    { id: 'a_tag_shared_pub', source_id: 'pub_doc', target_id: 'meme_shared', role: 'associative', type: 'tagged_with', status: 'canon', weight: 1.0, valid_until: null },
  )
  state.live_projections.push({
    doc_id: 'otr_doc',
    block_id: 'b_0',
    ordinal: 0,
    kind: 'paragraph',
    content: 'Private off-the-record burst content that must never be glossed remotely.',
  })
  state.friction.push({
    doc_id: 'otr_doc',
    burst_id: 99,
    block_id: 'b_0',
    high_friction: true,
    is_revision: true,
  })

  const nodesById = new Map(state.nodes.map((n) => [n.id, n]))
  assert.equal(isNodeVaultOnly(nodesById.get('pub_doc'), nodesById, state.arrows), false)
  assert.equal(isNodeVaultOnly(nodesById.get('sec_leaf'), nodesById, state.arrows), true, 'multi-hop parent_id chain')
  assert.equal(isNodeVaultOnly(nodesById.get('otr_doc'), nodesById, state.arrows), true, 'off_the_record')
  assert.equal(isNodeVaultOnly(nodesById.get('shred_doc'), nodesById, state.arrows), true, 'shredded')
  assert.equal(isNodeVaultOnly(nodesById.get('pruned_doc'), nodesById, state.arrows), true, 'pruned')
  assert.equal(isNodeVaultOnly(nodesById.get('causal_tainted'), nodesById, state.arrows), true, 'cycle-safe causal neighbor')

  // stet_field(action="memes") excludes vault_only meme & secret-only meme, and counts only visible degree on shared meme
  const fieldTool = createStetFieldTool({ getHostCall: () => hostCall, getActiveDocId: () => 'pub_doc' })
  const memesRes = await fieldTool.execute({ action: 'memes' })
  assert.equal(memesRes.ok, true)
  assert.deepEqual(
    memesRes.memes.map((m) => ({ label: m.label, count: m.count })),
    [{ label: 'sovereign tools', count: 1 }],
  )

  // computeFieldCollisions excludes secret nodes and secret-only meme bridges
  const collisions = await computeFieldCollisions(hostCall, {
    queryText: 'sovereign tools',
    extraSeedIds: ['sec_root', 'pub_doc'],
  })
  assert.equal(collisions.some((c) => c.node_id === 'sec_root' || c.node_id === 'causal_tainted'), false)

  // compileTurnNow excludes vault_only & off_the_record engagedDocIds from candidatePrior and never leaks secret memes!
  const promptsSeen = []
  const compiler = createV8OntologyCompiler({
    getHostCall: () => hostCall,
    getLlm: () => ({ prepareCall: () => ({}) }),
    config: { models: { compile: 'deepseek/deepseek-chat', gate: 'deepseek/deepseek-chat' } },
    callModel: async ({ prompt }) => {
      promptsSeen.push(prompt.user)
      return { ok: true, text: '{"action":"NO_OP"}' }
    },
  })
  await compiler.enqueueTurn({
    promptNodeId: 'turn_pub',
    responseNodeId: 'turn_pub',
    sessionId: 's_pub',
    turn: 1,
    promptText: 'Why do sovereign tools require explicit local boundaries? [stet_ref doc_id=sec_root]',
    responseText: 'Because local custody guarantees private drafts stay private.',
    engagedDocIds: ['sec_root', 'otr_doc'],
  })
  assert.equal(promptsSeen.length, 1)
  assert.equal(promptsSeen[0].includes('SECRET_ROOT_TEXT'), false)
  assert.equal(promptsSeen[0].includes('SECRET_OTR_TEXT'), false)
  assert.equal(promptsSeen[0].includes('secret diary topic'), false)
  assert.equal(promptsSeen[0].includes('vault only meme'), false)
  assert.equal(promptsSeen[0].includes('sovereign tools'), true)

  // compileFrictionBurstsNow skips off_the_record doc without calling LLM
  const frictionRes = await compiler.enqueuePulseFriction({ docId: 'otr_doc' })
  assert.equal(frictionRes.skipped, 'vault_only')
  assert.equal(promptsSeen.length, 1)
  await compiler.dispose()
})

test('v8-embedder.js guards remote embedQuery fail-closed unless allowRemoteQueryEmbed is enabled', async () => {
  const { isLoopbackEndpoint, createV8SemanticEmbedder } = await import('../host/v8-embedder.js')

  assert.equal(isLoopbackEndpoint('http://127.0.0.1:11434/api/embed'), true)
  assert.equal(isLoopbackEndpoint('http://localhost:11434/api/embed'), true)
  assert.equal(isLoopbackEndpoint('http://[::1]:11434/api/embed'), true)
  assert.equal(isLoopbackEndpoint('unix:///tmp/stet-embed.sock'), true)
  assert.equal(isLoopbackEndpoint('https://api.openai.com/v1/embeddings'), false)
  assert.equal(isLoopbackEndpoint('https://127.0.0.1:11434/api/embed'), false)
  assert.equal(isLoopbackEndpoint('http://10.0.0.5:11434/api/embed'), false)
  assert.equal(isLoopbackEndpoint('http://localhost.evil.com/v1/embeddings'), false)

  const unit384 = Array.from({ length: 384 }, (_, i) => (i === 0 ? 1 : 0))
  let fetchCalls = 0
  const fakeFetch = async () => {
    fetchCalls += 1
    return {
      ok: true,
      status: 200,
      json: async () => ({ embeddings: [unit384] }),
    }
  }

  // Remote endpoint with default allowRemoteQueryEmbed (false) MUST block embedQuery with 0 fetches.
  const remoteDefault = createV8SemanticEmbedder({
    config: { embedding: { endpoint: 'https://api.openai.com/v1/embeddings', model: 'text-embedding-3-small' } },
    env: {},
    fetchImpl: fakeFetch,
  })
  assert.equal(remoteDefault.isActive(), true)
  assert.equal(await remoteDefault.embedQuery('private user thoughts'), null)
  assert.equal(fetchCalls, 0, 'remote embedQuery must never invoke fetch without explicit opt-in')
  remoteDefault.dispose()

  // Explicit opt-in allows remote embedQuery.
  const remoteOptIn = createV8SemanticEmbedder({
    config: {
      embedding: {
        endpoint: 'https://api.openai.com/v1/embeddings',
        model: 'text-embedding-3-small',
        allowRemoteQueryEmbed: true,
      },
    },
    env: {},
    fetchImpl: fakeFetch,
  })
  const optInVec = await remoteOptIn.embedQuery('allowed remote query')
  assert.ok(Array.isArray(optInVec) && optInVec.length === 384)
  assert.equal(fetchCalls, 1)
  remoteOptIn.dispose()

  // Loopback HTTP endpoint works by default without allowRemoteQueryEmbed.
  const localLoopback = createV8SemanticEmbedder({
    config: { embedding: { endpoint: 'http://127.0.0.1:11434/api/embed', model: 'nomic-embed-text' } },
    env: {},
    fetchImpl: fakeFetch,
  })
  const localVec = await localLoopback.embedQuery('local loopback query')
  assert.ok(Array.isArray(localVec) && localVec.length === 384)
  assert.equal(fetchCalls, 2)
  localLoopback.dispose()
})

test('refreshPreStepCollisions freezes intra-turn context when cacheKey is unchanged (KV prompt-cache stability)', async () => {
  let rpcCount = 0
  const hostCall = async (method) => {
    rpcCount += 1
    if (method === 'search_field') {
      return {
        ok: true,
        value: {
          items: [
            {
              score: 0.9,
              node: {
                id: 'old_turn_1',
                kind: 'turn_user',
                content: 'Earlier thought about cache prefix stability.',
                created_at: 1000,
                meta_json: JSON.stringify({ session_id: 'sess_prev' }),
                local_meta_json: '{}',
              },
            },
          ],
        },
      }
    }
    if (method === 'walk_arrows') {
      return { ok: true, value: { nodes: [], arrows: [], witnesses: [] } }
    }
    return { ok: true, value: {} }
  }

  const compiler = createV8OntologyCompiler({ getHostCall: () => hostCall })
  const key = 'sess_now\u00001\u0000Explain KV prefix stability\u0000doc_1\u00000'

  const first = await compiler.refreshPreStepCollisions({
    promptText: 'Explain KV prefix stability',
    activeDocId: 'doc_1',
    sessionId: 'sess_now',
    cacheKey: key,
  })
  const firstPrompt = compiler.getCollisionsPromptText()
  const callsAfterFirst = rpcCount
  assert.ok(callsAfterFirst >= 1, 'initial turn step must query vault')

  // Follow-up intra-turn tool step with the same cacheKey must NOT re-query or mutate prompt text.
  const second = await compiler.refreshPreStepCollisions({
    promptText: 'Explain KV prefix stability',
    activeDocId: 'doc_1',
    sessionId: 'sess_now',
    cacheKey: key,
  })
  assert.equal(rpcCount, callsAfterFirst, 'intra-turn follow-up step must hit memo without extra RPCs')
  assert.equal(compiler.getCollisionsPromptText(), firstPrompt)
  assert.deepEqual(second, first)

  // A new turn (different cacheKey) or explicit force refreshes cleanly.
  await compiler.refreshPreStepCollisions({
    promptText: 'Explain KV prefix stability',
    activeDocId: 'doc_1',
    sessionId: 'sess_now',
    cacheKey: 'sess_now\u00002\u0000New follow-up prompt\u0000doc_1\u00000',
  })
  assert.ok(rpcCount > callsAfterFirst, 'new user turn must refresh collisions')
})
