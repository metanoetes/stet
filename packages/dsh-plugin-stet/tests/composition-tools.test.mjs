// Tests for live Composition prompt injection (`<stet_composition>`) and the native DSH
// `stet_composition` tool (`host/composition-tools.js` + `host/v8-route.js`).

import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import test from 'node:test'
import { pathToFileURL } from 'node:url'

import {
  STET_COMPOSITION_PROMPT_NAME,
  STET_COMPOSITION_SECTION_TEXT,
  STET_COMPOSITION_TOOL_NAME,
  buildVaultOnlyIdSet,
  createCompositionBridge,
  createStetCompositionTool,
  registerCompositionAgentIntegration,
  splitMarkdownIntoBlocks,
} from '../host/composition-tools.js'

function createInMemoryHostVault() {
  let seq = 0
  const pulseBatches = []
  const draftSaves = []
  const state = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [],
    arrows: [],
    live_projections: [],
    margin_cards: [],
    delegations: [],
    attestations: [],
  }

  const hostCall = async (method, params = {}) => {
    if (method === 'field_state') {
      return { ok: true, value: JSON.parse(JSON.stringify(state)) }
    }
    if (method === 'create_document') {
      seq += 1
      const node = {
        id: `doc_${seq}`,
        kind: params.kind || 'motif',
        author_pubkey: state.author_pubkey,
        author_role: 'human',
        parent_id: null,
        content: params.text || '',
        visibility: params.visibility || 'public',
        meta_json: '{}',
        local_meta_json: JSON.stringify(params.local_meta || {}),
        created_at: 1700000000000 + seq,
        author_sig: 'bb'.repeat(64),
      }
      state.nodes.push(node)
      return { ok: true, value: JSON.parse(JSON.stringify(node)) }
    }
    if (method === 'save_essay_draft') {
      draftSaves.push(JSON.parse(JSON.stringify(params)))
      const doc = state.nodes.find((n) => n.id === params.doc_id)
      if (!doc) return { ok: false, error: { code: 'not_found', message: 'doc not found' } }
      seq += 1
      const updatedAt = 1700000000000 + seq
      state.live_projections = state.live_projections.filter((p) => p.doc_id !== params.doc_id)
      const saved = (params.blocks || []).map((b, idx) => ({
        doc_id: params.doc_id,
        block_id: b.block_id || `b_${idx}`,
        ordinal: b.ordinal ?? idx,
        kind: b.kind || 'paragraph',
        content: b.content ?? '',
        head_hash: `head_${seq}`,
        updated_at: updatedAt,
      }))
      state.live_projections.push(...saved)
      doc.content = saved.map((b) => b.content).join('\n\n')
      if (params.local_meta) {
        const prev = JSON.parse(doc.local_meta_json || '{}')
        doc.local_meta_json = JSON.stringify({ ...prev, ...params.local_meta })
      }
      return {
        ok: true,
        value: {
          doc_id: params.doc_id,
          updated_at: updatedAt,
          blocks: JSON.parse(JSON.stringify(saved)),
        },
      }
    }
    if (method === 'update_local_meta') {
      const doc = state.nodes.find((n) => n.id === params.node_id)
      if (!doc) return { ok: false, error: { code: 'not_found', message: 'doc not found' } }
      const prev = JSON.parse(doc.local_meta_json || '{}')
      doc.local_meta_json = JSON.stringify({ ...prev, ...(params.patch || {}) })
      return { ok: true, value: JSON.parse(JSON.stringify(doc)) }
    }
    if (method === 'ingest_trace' || method === 'ingest_v8_pulse') {
      pulseBatches.push(JSON.parse(JSON.stringify(params.batch)))
      return {
        ok: true,
        value: {
          doc_id: params.batch.doc_id,
          accepted_events: (params.batch.events || []).length,
          burst_count: pulseBatches.length,
          trace_summary: { schema: 'stet.trace.v1', burst_count: pulseBatches.length },
        },
      }
    }
    return { ok: false, error: { code: 'unknown_method', message: `unknown ${method}` } }
  }

  return { state, hostCall, pulseBatches, draftSaves }
}

test('splitMarkdownIntoBlocks classifies headings, paragraphs, and fenced code blocks with blank lines while preserving existing block_ids', () => {
  const md = [
    '# Sally in Paris',
    '',
    'Sally arrived on Tuesday.',
    '',
    '```js',
    'const guest = "Sally"',
    '',
    'console.log(guest)',
    '```',
    '',
    'Sally waved goodbye.',
  ].join('\n')

  const blocks = splitMarkdownIntoBlocks(md, [
    { block_id: 'b_0' },
    { block_id: 'b_anchor_intro' },
    { block_id: 'b_code_1' },
  ])

  assert.equal(blocks.length, 4)
  assert.deepEqual(
    blocks.map((b) => ({ block_id: b.block_id, ordinal: b.ordinal, kind: b.kind })),
    [
      { block_id: 'b_0', ordinal: 0, kind: 'heading' },
      { block_id: 'b_anchor_intro', ordinal: 1, kind: 'paragraph' },
      { block_id: 'b_code_1', ordinal: 2, kind: 'code' },
      { block_id: 'b_3', ordinal: 3, kind: 'paragraph' },
    ],
  )
  assert.match(blocks[2].content, /const guest = "Sally"\n\nconsole\.log\(guest\)/)
})

test('stet_composition reads, replaces ("Sally" -> "Susan"), rewrites, replaces single blocks, creates public essays, and refreshes <stet_composition> prompt context', async () => {
  const { state, hostCall, pulseBatches, draftSaves } = createInMemoryHostVault()
  const bridge = createCompositionBridge({ getHostCall: () => hostCall })
  const tool = createStetCompositionTool(bridge)

  assert.equal(tool.name, STET_COMPOSITION_TOOL_NAME)
  assert.equal(tool.host, 'independent')

  // Empty vault initially renders active_doc_id="none"
  await bridge.refreshFromVault()
  assert.match(bridge.getPromptContextText(), /active_doc_id="none"/)

  // Browser creates an active essay with "Sally"
  const created = (await hostCall('create_document', {
    text: '# Morning Notes with Sally',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Morning Notes with Sally' },
  })).value
  await hostCall('save_essay_draft', {
    doc_id: created.id,
    blocks: [
      { block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Morning Notes with Sally' },
      { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: 'Sally met her friend at noon. Everyone greeted Sally warmly.' },
    ],
    local_meta: { essay: true, pinned: true, title: 'Morning Notes with Sally' },
  })
  bridge.setActiveFromBrowser(created.id)
  await bridge.refreshFromVault()

  // Prompt context now automatically includes the live active composition!
  const injectedBefore = bridge.getPromptContextText()
  assert.match(injectedBefore, new RegExp(`active_doc_id="${created.id}"`))
  assert.match(injectedBefore, /# Morning Notes with Sally/)
  assert.match(injectedBefore, /Sally met her friend at noon\./)
  assert.equal(bridge.agentRevision, 0)

  // 1. Read active composition without passing doc_id
  const readRes = await tool.execute({ action: 'read' })
  assert.equal(readRes.ok, true)
  assert.equal(readRes.doc_id, created.id)
  assert.equal(readRes.block_count, 2)
  assert.match(readRes.markdown, /Sally warmly/)

  // 2. Replace all occurrences of "Sally" -> "Susan" across heading and body blocks!
  const replaceRes = await tool.execute({
    action: 'replace',
    find: 'Sally',
    replace: 'Susan',
  })
  assert.equal(replaceRes.ok, true)
  assert.equal(replaceRes.replacements, 3)
  assert.equal(replaceRes.title, 'Morning Notes with Susan')
  assert.equal(
    replaceRes.markdown,
    '# Morning Notes with Susan\n\nSusan met her friend at noon. Everyone greeted Susan warmly.',
  )
  assert.equal(bridge.agentRevision, 1)
  assert.deepEqual(bridge.syncSnapshot(), { active_doc_id: created.id, agent_revision: 1 })
  // Existing block_id anchors b_0, b_1 are preserved in vault projections
  const projsAfterReplace = state.live_projections.filter((p) => p.doc_id === created.id)
  assert.deepEqual(projsAfterReplace.map((p) => p.block_id), ['b_0', 'b_1'])
  // Runtime prompt context immediately reflects Susan
  assert.match(bridge.getPromptContextText(), /# Morning Notes with Susan/)
  assert.doesNotMatch(bridge.getPromptContextText(), /Sally/)

  // 3. replace_block updates a single anchored block
  const blockRes = await tool.execute({
    action: 'replace_block',
    block_id: 'b_1',
    markdown: 'Susan stayed for coffee until dusk.',
  })
  assert.equal(blockRes.ok, true)
  assert.equal(bridge.agentRevision, 2)
  assert.match(blockRes.markdown, /Susan stayed for coffee until dusk\./)

  // 4. write updates full markdown
  const writeRes = await tool.execute({
    action: 'write',
    markdown: '# Evening Reflections\n\nSusan wrote her final chapter.\n\nThe end.',
  })
  assert.equal(writeRes.ok, true)
  assert.equal(writeRes.block_count, 3)
  assert.equal(writeRes.title, 'Evening Reflections')
  assert.equal(bridge.agentRevision, 3)

  // 5. create creates a second public composition and switches active_doc_id to it
  const createRes = await tool.execute({
    action: 'create',
    markdown: '# Second Essay\n\nFresh public draft.',
  })
  assert.equal(createRes.ok, true)
  assert.notEqual(createRes.doc_id, created.id)
  assert.equal(bridge.activeDocId, createRes.doc_id)
  assert.equal(bridge.agentRevision, 4)
  const secondNode = state.nodes.find((n) => n.id === createRes.doc_id)
  assert.equal(secondNode.visibility, 'public')

  // 6. list returns both compositions with active flag
  const listRes = await tool.execute({ action: 'list' })
  assert.equal(listRes.ok, true)
  assert.equal(listRes.compositions.length, 2)
  assert.equal(listRes.compositions.find((c) => c.doc_id === createRes.doc_id)?.active, true)

  // 7. Trace accounting:
  //    - Small inline name swap ("Sally" -> "Susan", 1 match on b_0 + 2 matches on b_1) emitted
  //      exact 5-byte + 10-byte paste events under `stet_agent:*` while keeping b_0/b_1 human-traced (`false`).
  //    - Wholesale block rewrite (`replace_block` on b_1) and `create` flagged blocks `true` in `agent_blocks_patch`!
  const replaceDraftSave = draftSaves.find((s) => s.local_meta?.title === 'Morning Notes with Susan' && s.blocks.length === 2)
  assert.deepEqual(replaceDraftSave.local_meta.agent_blocks_patch, { b_0: false, b_1: false })
  const firstAgentBatch = pulseBatches[0]
  assert.match(firstAgentBatch.session_id, /^stet_agent:/)
  assert.deepEqual(
    firstAgentBatch.events.map((e) => ({ node_id: e.node_id, kind: e.kind, bytes: e.payload.byte_length })),
    [
      { node_id: 'b_0', kind: 'paste', bytes: 5 },
      { node_id: 'b_1', kind: 'paste', bytes: 10 },
    ],
  )

  const blockRewriteSave = draftSaves.find((s) => s.blocks.some((b) => b.content === 'Susan stayed for coffee until dusk.'))
  assert.equal(blockRewriteSave.local_meta.agent_blocks_patch.b_1, true)

  const createdSave = draftSaves.find((s) => s.doc_id === createRes.doc_id)
  assert.deepEqual(createdSave.local_meta.agent_blocks_patch, { b_0: true, b_1: true })
})

test('registerCompositionAgentIntegration wires tools.register, systemPrompt section + context, and pre-step refresh waterfall', async () => {
  const { hostCall } = createInMemoryHostVault()
  const bridge = createCompositionBridge({ getHostCall: () => hostCall })

  const registeredTools = []
  const registeredSections = []
  const registeredContexts = []
  const eventHandlers = []

  const mockTools = {
    register(tool) {
      registeredTools.push(tool)
      return () => {}
    },
  }
  const mockSystemPrompt = {
    section(def) {
      registeredSections.push(def)
      return () => {}
    },
    context(def) {
      registeredContexts.push(def)
      return () => {}
    },
  }

  const mockCtx = {
    inject(deps, cb) {
      if (deps[0] === 'tools') {
        cb({
          tools: mockTools,
          effect(fn) { return fn() },
        })
      } else if (deps[0] === 'systemPrompt') {
        cb({ systemPrompt: mockSystemPrompt })
      }
    },
    on(event, handler, options) {
      eventHandlers.push({ event, handler, options })
      return () => {}
    },
  }

  registerCompositionAgentIntegration(mockCtx, bridge)

  assert.deepEqual(
    registeredTools.map((t) => t.name),
    [STET_COMPOSITION_TOOL_NAME, 'stet_field'],
  )
  assert.equal(registeredSections.length, 1)
  assert.equal(registeredSections[0].name, STET_COMPOSITION_PROMPT_NAME)
  assert.equal(registeredSections[0].text(), STET_COMPOSITION_SECTION_TEXT)
  assert.equal(registeredContexts.length, 1)
  assert.equal(registeredContexts[0].name, STET_COMPOSITION_PROMPT_NAME)

  // Create a doc in the vault directly, then invoke the `agent/pre-step` waterfall and verify
  // that `registeredContexts[0].text()` reflects the latest vault composition before `next()` runs!
  const doc = (await hostCall('create_document', {
    text: '# Live Pre-Step Essay',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Live Pre-Step Essay' },
  })).value
  await hostCall('save_essay_draft', {
    doc_id: doc.id,
    blocks: [{ block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Live Pre-Step Essay' }],
    local_meta: { essay: true, pinned: true, title: 'Live Pre-Step Essay' },
  })

  assert.equal(eventHandlers.length, 1)
  assert.equal(eventHandlers[0].event, 'agent/pre-step')
  assert.deepEqual(eventHandlers[0].options, { prepend: true })

  let contextDuringNext = ''
  const result = await eventHandlers[0].handler({}, async () => {
    contextDuringNext = registeredContexts[0].text()
    return { kind: 'admit', messages: [] }
  })
  assert.equal(result.kind, 'admit')
  assert.match(contextDuringNext, /# Live Pre-Step Essay/)
})

test('stet_composition tool schema passes real @deepseek-ai/dsh-tools registration validation when DSH is installed', async (t) => {
  const dshToolsPath = '/Users/peterwei/.nvm/versions/node/v24.24.0/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/dsh-tools/lib/index.js'
  if (!existsSync(dshToolsPath)) {
    t.skip('@deepseek-ai/dsh-tools not installed at expected nvm path')
    return
  }

  const { hostCall } = createInMemoryHostVault()
  const bridge = createCompositionBridge({ getHostCall: () => hostCall })
  const tool = createStetCompositionTool(bridge)

  const cordisPath = '/Users/peterwei/.nvm/versions/node/v24.24.0/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/cordis/lib/index.js'
  if (!existsSync(cordisPath)) {
    t.skip('@deepseek-ai/cordis not found')
    return
  }

  const { Context } = await import(pathToFileURL(cordisPath).href)
  const SystemPromptMod = await import(
    pathToFileURL('/Users/peterwei/.nvm/versions/node/v24.24.0/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai/dsh-system-prompt/lib/index.js').href
  )
  const ToolsMod = await import(pathToFileURL(dshToolsPath).href)

  const root = new Context()
  root.provide('sessionProjections', {
    register: async () => ({ stateOf: () => undefined }),
  })
  root.plugin(SystemPromptMod.default)
  root.plugin(ToolsMod.default)
  t.after(async () => { await root.fiber.dispose() })

  // Register through the real Cordis integration and wait for Cordis fiber activation.
  root.plugin({
    name: 'stet-composition-test',
    apply(ctx) {
      registerCompositionAgentIntegration(ctx, bridge)
    },
  })
  await new Promise((resolve) => setTimeout(resolve, 30))

  // Validate tool parameter & output schemas directly with @deepseek-ai/dsh-tools validators!
  ToolsMod.assertObjectJsonSchema(tool.parameters)
  ToolsMod.assertSupportedJsonSchema(tool.output.schema)
  const projected = ToolsMod.projectToolSchema(tool, false)
  assert.equal(projected.name, STET_COMPOSITION_TOOL_NAME)

  const doc = (await hostCall('create_document', {
    text: '# Sally at the Harbor',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Sally at the Harbor' },
  })).value
  await hostCall('save_essay_draft', {
    doc_id: doc.id,
    blocks: [
      { block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Sally at the Harbor' },
      { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: 'Sally watched the boats.' },
    ],
    local_meta: { essay: true, pinned: true, title: 'Sally at the Harbor' },
  })
  await bridge.refreshFromVault()

  // Verify every execute() output conforms strictly to tool.output.schema in DSH!
  const outRead = await tool.execute({ action: 'read' })
  assert.deepEqual(ToolsMod.validateJsonSchemaValue(tool.output.schema, outRead, ''), [])
  const outReplace = await tool.execute({ action: 'replace', find: 'Sally', replace: 'Susan' })
  assert.deepEqual(ToolsMod.validateJsonSchemaValue(tool.output.schema, outReplace, ''), [])
  const outList = await tool.execute({ action: 'list' })
  assert.deepEqual(ToolsMod.validateJsonSchemaValue(tool.output.schema, outList, ''), [])

  const toolsSvc = root.get('tools')
  const promptSvc = root.get('systemPrompt')
  assert.ok(toolsSvc, 'real DSH ToolsService started in Cordis')
  const registered = toolsSvc.registrations.get(STET_COMPOSITION_TOOL_NAME)
  assert.ok(registered, 'stet_composition is accepted and registered by real DSH ToolsService')

  // Select a minimal native root registry so `systemPrompt.assemble()` also projects tool schemas!
  const sources = []
  toolsSvc.setRoot({
    include(src) {
      sources.push(src)
      return () => {}
    },
    getAll(scope) {
      return sources.flatMap((src) => src.getAll(scope))
    },
  })

  const assembled = await promptSvc.assemble({})
  const sectionNames = assembled.sections.map((s) => s.name)
  const contextNames = assembled.contexts.map((c) => c.name)
  const toolNames = assembled.tools.map((td) => td.name)
  assert.ok(toolNames.includes(STET_COMPOSITION_TOOL_NAME), 'stet_composition tool schema assembled in real DSH SystemPrompt')
  assert.ok(sectionNames.includes(STET_COMPOSITION_PROMPT_NAME), 'stet:composition section assembled in real DSH SystemPrompt')
  assert.ok(contextNames.includes(STET_COMPOSITION_PROMPT_NAME), 'stet:composition runtime context assembled in real DSH SystemPrompt')

  const compCtx = assembled.contexts.find((c) => c.name === STET_COMPOSITION_PROMPT_NAME)
  assert.match(compCtx.text, /# Susan at the Harbor/)
  assert.match(compCtx.text, /Susan watched the boats\./)
})

test('buildVaultOnlyIdSet and stet_composition strictly exclude vault_only, off_the_record, shredded, and causally/structurally linked essays', async () => {
  const { state, hostCall, draftSaves } = createInMemoryHostVault()
  const bridge = createCompositionBridge({ getHostCall: () => hostCall })
  const tool = createStetCompositionTool(bridge)

  // Public essay
  const pub = (await hostCall('create_document', {
    text: '# Public Essay\n\nSafe to discuss.',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Public Essay' },
  })).value

  // Directly vault_only essay
  const secretVis = (await hostCall('create_document', {
    text: '# Secret Vault Only\n\nTOP_SECRET_VISIBILITY_TOKEN',
    kind: 'motif',
    visibility: 'vault_only',
    local_meta: { essay: true, pinned: true, title: 'Secret Vault Only' },
  })).value

  // Off-the-record essay (even if visibility field were stale/public)
  const otr = (await hostCall('create_document', {
    text: '# Off The Record\n\nTOP_SECRET_OTR_TOKEN',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Off The Record', off_the_record: true },
  })).value

  // Shredded essay
  const shredded = (await hostCall('create_document', {
    text: '# Shredded Scratch\n\nTOP_SECRET_SHREDDED_TOKEN',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Shredded Scratch', shredded: true },
  })).value

  // Public essay causally linked (in a cycle!) to a vault_only node
  const linked = (await hostCall('create_document', {
    text: '# Linked Essay\n\nTOP_SECRET_LINKED_TOKEN',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Linked Essay' },
  })).value
  state.arrows.push(
    { id: 'a1', source_id: linked.id, target_id: secretVis.id, role: 'causal', type: 'forks_from', status: 'canon' },
    { id: 'a2', source_id: secretVis.id, target_id: linked.id, role: 'causal', type: 'replies_to', status: 'canon' },
  )

  const vaultOnlyIds = buildVaultOnlyIdSet(state)
  assert.equal(vaultOnlyIds.has(pub.id), false)
  assert.equal(vaultOnlyIds.has(secretVis.id), true)
  assert.equal(vaultOnlyIds.has(otr.id), true)
  assert.equal(vaultOnlyIds.has(shredded.id), true)
  assert.equal(vaultOnlyIds.has(linked.id), true)

  // Even if browser marks a vault_only essay active, refreshFromVault never leaks it into <stet_composition>
  bridge.setActiveFromBrowser(secretVis.id)
  await bridge.refreshFromVault()
  const ctxText = bridge.getPromptContextText()
  assert.match(ctxText, /Public Essay/)
  assert.equal(ctxText.includes('TOP_SECRET_'), false)

  // list shows ONLY the public essay
  const listed = await tool.execute({ action: 'list' })
  assert.equal(listed.ok, true)
  assert.deepEqual(listed.compositions.map((c) => c.doc_id), [pub.id])

  // read / replace / write / replace_block cannot access or mutate any hidden essay by id or title
  const savesBefore = draftSaves.length
  for (const hidden of [secretVis, otr, shredded, linked]) {
    const title = JSON.parse(hidden.local_meta_json).title
    assert.equal((await tool.execute({ action: 'read', doc_id: hidden.id })).ok, false)
    assert.equal((await tool.execute({ action: 'read', doc_id: title })).ok, false)
    assert.equal((await tool.execute({ action: 'write', doc_id: hidden.id, markdown: 'pwned' })).ok, false)
    assert.equal((await tool.execute({ action: 'replace', doc_id: hidden.id, find: 'TOP', replace: 'BOT' })).ok, false)
    assert.equal((await tool.execute({ action: 'replace_block', doc_id: hidden.id, block_id: 'b_0', markdown: 'pwned' })).ok, false)
  }
  assert.equal(draftSaves.length, savesBefore, 'no vault_only essay was mutated')
})
