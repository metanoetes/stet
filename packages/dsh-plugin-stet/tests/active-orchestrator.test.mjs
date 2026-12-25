import assert from 'node:assert/strict'
import test from 'node:test'

import {
  buildDraftPrompt,
  buildGatePrompt,
  createActiveOrchestrator,
  DEFAULT_DRAFT_TIMEOUT_MS,
  DEFAULT_GATE_TIMEOUT_MS,
  RECIPE_INSTRUCTIONS,
} from '../host/active-orchestrator.js'

function silentLogger() {
  const warnings = []
  const errors = []
  return {
    warnings,
    errors,
    warn: (...args) => warnings.push(args),
    error: (...args) => errors.push(args),
  }
}

function sampleClaim(overrides = {}) {
  return {
    post_id: 'p_1',
    node_id: 'n_1',
    burst_id: 17,
    tx_id: 4,
    recipe: 'cut_check',
    profile: 'revising',
    target_text: 'Initial line with a useful contrast.',
    allowed_lineage_ids: ['l_1'],
    allowed_burst_ids: [17],
    ...overrides,
  }
}

function sampleGateCard(overrides = {}) {
  return {
    kind: 'comment',
    target_node_id: 'n_1',
    body: 'This cut removed a useful contrast.',
    diff: null,
    rationale: 'The removed contrast may carry into the next paragraph.',
    evidence: { lineage_ids: ['l_1'], burst_ids: [17] },
    ...overrides,
  }
}

function createFakeLlm(providers = [{ id: 'deepseek', name: 'DeepSeek' }]) {
  return {
    listProviders: () => providers,
    async prepareCall() {
      throw new Error('prepareCall should not be invoked when callModel is injected')
    },
  }
}

function createDefaultModel(selection = { provider: 'deepseek', model: 'deepseek-chat' }) {
  return {
    currentSelection: () => selection,
  }
}

function deferred() {
  let resolve
  let reject
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

test('happy full sequence runs prepare -> gate -> advance -> draft -> commit -> abort with exact params and order', async () => {
  const events = []
  const claim = sampleClaim({ recipe: 'undo_fork', burst_id: 22, allowed_burst_ids: [22] })
  const gateCard = sampleGateCard({
    kind: 'inline_edit',
    diff: {
      from: claim.target_text,
      to: 'Initial line with a restored contrast.',
    },
    evidence: { lineage_ids: ['l_1'], burst_ids: [22] },
  })
  const gateReply = JSON.stringify({ action: 'CARD', card: gateCard })
  const draftReply = JSON.stringify({
    action: 'CARD',
    card: {
      ...gateCard,
      body: 'Restoring the earlier contrast sharpens this sentence.',
    },
  })

  const hostCall = async (method, params) => {
    events.push({ kind: 'host', method, params: structuredClone(params) })
    if (method === 'activePrepare') {
      if (params.burst_id === 21) {
        return { ok: true, value: { claimed: false, outcome: { outcome: 'no_candidate' } } }
      }
      return {
        ok: true,
        value: {
          claimed: true,
          claim_token: 'ac_happy',
          claim,
        },
      }
    }
    if (method === 'activeAdvanceGate') {
      return { ok: true, value: { proceed: true, gate_card: gateCard } }
    }
    if (method === 'activeCommitDraft') {
      return { ok: true, value: { committed: true, card: { card_id: 'mc_1', status: 'proposed' } } }
    }
    if (method === 'activeAbort') {
      return { ok: true, value: { aborted: false } }
    }
    throw new Error(`unexpected host method: ${method}`)
  }

  const modelCalls = []
  const callModel = async (opts) => {
    modelCalls.push(opts)
    events.push({ kind: 'model', route: opts.route, timeoutMs: opts.timeoutMs })
    if (modelCalls.length === 1) {
      return { ok: true, text: gateReply }
    }
    return { ok: true, text: draftReply }
  }

  const orchestrator = createActiveOrchestrator({
    hostCall,
    llm: createFakeLlm([{ id: 'anthropic' }, { id: 'openai' }]),
    agentDefaultModel: createDefaultModel(),
    config: {
      activeMode: {
        gateModel: 'anthropic/claude-haiku',
        draftModel: 'openai/gpt-5',
      },
    },
    logger: silentLogger(),
    callModel,
  })

  // Burst 21 declines, burst 22 claims, burst 23 must NOT be attempted after claim completes.
  const enqueued = orchestrator.enqueueBursts('p_1', [21, 22, 23])
  assert.equal(enqueued, true)
  assert.equal(orchestrator.activeCount, 1)

  await orchestrator.drain()
  assert.equal(orchestrator.activeCount, 0)

  assert.deepEqual(
    events.map((e) => (e.kind === 'host' ? `host:${e.method}` : `model:${e.route.model}`)),
    [
      'host:activePrepare',
      'host:activePrepare',
      'model:claude-haiku',
      'host:activeAdvanceGate',
      'model:gpt-5',
      'host:activeCommitDraft',
      'host:activeAbort',
    ],
  )

  assert.deepEqual(events[0].params, { post_id: 'p_1', burst_id: 21 })
  assert.deepEqual(events[1].params, { post_id: 'p_1', burst_id: 22 })
  assert.equal(modelCalls[0].timeoutMs, DEFAULT_GATE_TIMEOUT_MS)
  assert.deepEqual(modelCalls[0].prompt, buildGatePrompt(claim))
  assert.deepEqual(events[3].params, {
    claim_token: 'ac_happy',
    post_id: 'p_1',
    raw_reply: gateReply,
  })
  assert.equal(modelCalls[1].timeoutMs, DEFAULT_DRAFT_TIMEOUT_MS)
  assert.deepEqual(modelCalls[1].prompt, buildDraftPrompt(claim, gateCard))
  assert.deepEqual(events[5].params, {
    claim_token: 'ac_happy',
    post_id: 'p_1',
    raw_reply: draftReply,
  })
  assert.deepEqual(events[6].params, {
    claim_token: 'ac_happy',
    post_id: 'p_1',
  })
})

test('gate NO_OP / proceed:false stops before draft and runs activeAbort cleanup', async () => {
  const hostCalls = []
  const modelCalls = []
  const noOpReply = JSON.stringify({ action: 'NO_OP', reason: 'The edit is clear as written.' })

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      hostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_noop', claim: sampleClaim() } }
      }
      if (method === 'activeAdvanceGate') {
        return {
          ok: true,
          value: {
            proceed: false,
            outcome: { outcome: 'gate_no_op', recipe: 'cut_check', reason: 'clear' },
          },
        }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: false } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async (opts) => {
      modelCalls.push(opts)
      return { ok: true, text: noOpReply }
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await orchestrator.drain()

  assert.equal(modelCalls.length, 1)
  assert.deepEqual(
    hostCalls.map((c) => c.method),
    ['activePrepare', 'activeAdvanceGate', 'activeAbort'],
  )
  assert.deepEqual(hostCalls[1].params, {
    claim_token: 'ac_noop',
    post_id: 'p_1',
    raw_reply: noOpReply,
  })
  assert.deepEqual(hostCalls[2].params, {
    claim_token: 'ac_noop',
    post_id: 'p_1',
  })
})

test('gate transport error and draft transport error send transport_error instead of raw_reply', async () => {
  // Case A: gate model fails with transport error (including model-side timeout without caller cancel)
  const gateHostCalls = []
  const gateOrch = createActiveOrchestrator({
    hostCall: async (method, params) => {
      gateHostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_err_gate', claim: sampleClaim() } }
      }
      if (method === 'activeAdvanceGate') {
        return { ok: true, value: { proceed: false, outcome: { outcome: 'gate_failed', reason: 'timeout' } } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: false } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async () => ({ ok: false, error: 'LLM request timed out after 15000ms', aborted: true }),
  })

  assert.equal(gateOrch.enqueueBursts('p_1', [17]), true)
  await gateOrch.drain()

  assert.deepEqual(
    gateHostCalls.map((c) => c.method),
    ['activePrepare', 'activeAdvanceGate', 'activeAbort'],
  )
  assert.deepEqual(gateHostCalls[1].params, {
    claim_token: 'ac_err_gate',
    post_id: 'p_1',
    transport_error: 'LLM request timed out after 15000ms',
  })
  assert.equal('raw_reply' in gateHostCalls[1].params, false)

  // Case B: draft model fails with transport error
  const draftHostCalls = []
  let draftCallIndex = 0
  const draftOrch = createActiveOrchestrator({
    hostCall: async (method, params) => {
      draftHostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_err_draft', claim: sampleClaim() } }
      }
      if (method === 'activeAdvanceGate') {
        return { ok: true, value: { proceed: true, gate_card: sampleGateCard() } }
      }
      if (method === 'activeCommitDraft') {
        return { ok: true, value: { committed: false, outcome: { outcome: 'draft_failed', reason: '503' } } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: false } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async () => {
      draftCallIndex += 1
      if (draftCallIndex === 1) {
        return { ok: true, text: JSON.stringify({ action: 'CARD', card: sampleGateCard({ diff: undefined }) }) }
      }
      return { ok: false, error: 'upstream 503 unavailable', aborted: false }
    },
  })

  assert.equal(draftOrch.enqueueBursts('p_1', [17]), true)
  await draftOrch.drain()

  assert.deepEqual(
    draftHostCalls.map((c) => c.method),
    ['activePrepare', 'activeAdvanceGate', 'activeCommitDraft', 'activeAbort'],
  )
  assert.deepEqual(draftHostCalls[2].params, {
    claim_token: 'ac_err_draft',
    post_id: 'p_1',
    transport_error: 'upstream 503 unavailable',
  })
  assert.equal('raw_reply' in draftHostCalls[2].params, false)
})

test('claimed:false across all bursts makes zero model calls and zero advance/commit/abort calls', async () => {
  const hostCalls = []
  let modelCalled = 0

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      hostCalls.push({ method, params })
      return { ok: true, value: { claimed: false, outcome: { outcome: 'no_candidate' } } }
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async () => {
      modelCalled += 1
      return { ok: true, text: '{}' }
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [10, 11]), true)
  await orchestrator.drain()

  assert.equal(modelCalled, 0)
  assert.deepEqual(hostCalls, [
    { method: 'activePrepare', params: { post_id: 'p_1', burst_id: 10 } },
    { method: 'activePrepare', params: { post_id: 'p_1', burst_id: 11 } },
  ])
})

test('missing llm or missing gate/draft route or invalid inputs make zero host calls', async () => {
  let hostCount = 0
  let modelCount = 0
  const hostCall = async () => {
    hostCount += 1
    return { ok: true, value: {} }
  }
  const callModel = async () => {
    modelCount += 1
    return { ok: true, text: '{}' }
  }

  // Missing llm service
  const noLlm = createActiveOrchestrator({
    hostCall,
    llm: null,
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel,
  })
  assert.equal(noLlm.enqueueBursts('p_1', [1]), false)

  // Missing draft route (gate resolves, draft returns null)
  const partialRoute = createActiveOrchestrator({
    hostCall,
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel,
    resolveRoute: ({ stage }) => (stage === 'gate' ? { provider: 'deepseek', model: 'deepseek-chat' } : null),
  })
  assert.equal(partialRoute.enqueueBursts('p_1', [1]), false)

  // Missing gate route (draft resolves, gate returns null)
  const missingGate = createActiveOrchestrator({
    hostCall,
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel,
    resolveRoute: ({ stage }) => (stage === 'draft' ? { provider: 'deepseek', model: 'deepseek-chat' } : null),
  })
  assert.equal(missingGate.enqueueBursts('p_1', [1]), false)

  // Invalid inputs
  const validOrch = createActiveOrchestrator({
    hostCall,
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel,
  })
  assert.equal(validOrch.enqueueBursts('', [1]), false)
  assert.equal(validOrch.enqueueBursts('p_1', []), false)
  assert.equal(validOrch.enqueueBursts('p_1', null), false)
  assert.equal(validOrch.enqueueBursts('p_1', ['not-an-int', 1.5]), false)

  await Promise.all([noLlm.drain(), partialRoute.drain(), missingGate.drain(), validOrch.drain()])
  assert.equal(hostCount, 0)
  assert.equal(modelCount, 0)
})

test('cancelPost aborts an in-flight gate model call and runs activeAbort cleanup without advancing', async () => {
  const hostCalls = []
  const gateStarted = deferred()
  let observedSignal = null

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      hostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_cancel', claim: sampleClaim() } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: true } }
      }
      throw new Error(`unexpected host method after cancel: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async ({ signal }) => {
      observedSignal = signal
      gateStarted.resolve()
      return await new Promise((resolve) => {
        signal.addEventListener(
          'abort',
          () => resolve({ ok: false, error: String(signal.reason), aborted: true }),
          { once: true },
        )
      })
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await gateStarted.promise

  assert.equal(orchestrator.cancelPost('p_missing'), false)
  assert.equal(orchestrator.cancelPost('p_1', 'user_edited'), true)
  assert.equal(orchestrator.cancelPost('p_1', 'user_edited'), false)
  assert.equal(observedSignal.aborted, true)
  assert.equal(observedSignal.reason, 'user_edited')

  await orchestrator.drain()
  assert.equal(orchestrator.activeCount, 0)
  assert.deepEqual(hostCalls, [
    { method: 'activePrepare', params: { post_id: 'p_1', burst_id: 17 } },
    { method: 'activeAbort', params: { claim_token: 'ac_cancel', post_id: 'p_1' } },
  ])
})

test('single-flight blocks second enqueue for the same post and drain releases it', async () => {
  const gateHold = deferred()
  const gateEntered = deferred()
  let prepareCalls = 0

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      if (method === 'activePrepare') {
        prepareCalls += 1
        return {
          ok: true,
          value: {
            claimed: true,
            claim_token: `ac_${prepareCalls}`,
            claim: sampleClaim({ post_id: params.post_id, burst_id: params.burst_id }),
          },
        }
      }
      if (method === 'activeAdvanceGate') {
        return { ok: true, value: { proceed: false, outcome: { outcome: 'gate_no_op', reason: 'ok' } } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: false } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async () => {
      gateEntered.resolve()
      await gateHold.promise
      return { ok: true, text: JSON.stringify({ action: 'NO_OP', reason: 'fine' }) }
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [1]), true)
  assert.equal(orchestrator.activeCount, 1)
  // Same post blocked while in flight
  assert.equal(orchestrator.enqueueBursts('p_1', [2]), false)
  // Different post is allowed concurrently
  assert.equal(orchestrator.enqueueBursts('p_2', [3]), true)
  assert.equal(orchestrator.activeCount, 2)

  await gateEntered.promise
  gateHold.resolve()
  await orchestrator.drain()

  assert.equal(orchestrator.activeCount, 0)
  assert.equal(prepareCalls, 2)

  // Released after drain: same post can be enqueued again
  assert.equal(orchestrator.enqueueBursts('p_1', [4]), true)
  await orchestrator.drain()
  assert.equal(orchestrator.activeCount, 0)
  assert.equal(prepareCalls, 3)
})

test('dispose aborts active runs, runs activeAbort cleanup, and rejects future enqueues', async () => {
  const hostCalls = []
  const gateEntered = deferred()

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      hostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_disp', claim: sampleClaim() } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: true } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger: silentLogger(),
    callModel: async ({ signal }) => {
      gateEntered.resolve()
      return await new Promise((resolve) => {
        signal.addEventListener(
          'abort',
          () => resolve({ ok: false, error: 'disposed', aborted: true }),
          { once: true },
        )
      })
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await gateEntered.promise

  await orchestrator.dispose()
  assert.equal(orchestrator.disposed, true)
  assert.equal(orchestrator.activeCount, 0)
  assert.equal(orchestrator.enqueueBursts('p_1', [18]), false)
  assert.deepEqual(hostCalls, [
    { method: 'activePrepare', params: { post_id: 'p_1', burst_id: 17 } },
    { method: 'activeAbort', params: { claim_token: 'ac_disp', post_id: 'p_1' } },
  ])
})

test('rejected activeAdvanceGate envelope cleans up via activeAbort without calling draft or throwing', async () => {
  const hostCalls = []
  const logger = silentLogger()
  let modelCalls = 0

  const orchestrator = createActiveOrchestrator({
    hostCall: async (method, params) => {
      hostCalls.push({ method, params })
      if (method === 'activePrepare') {
        return { ok: true, value: { claimed: true, claim_token: 'ac_reject', claim: sampleClaim() } }
      }
      if (method === 'activeAdvanceGate') {
        return { ok: false, error: { code: 'invalid_params', message: 'claim mismatch' } }
      }
      if (method === 'activeAbort') {
        return { ok: true, value: { aborted: true } }
      }
      throw new Error(`unexpected method: ${method}`)
    },
    llm: createFakeLlm(),
    agentDefaultModel: createDefaultModel(),
    logger,
    callModel: async () => {
      modelCalls += 1
      return { ok: true, text: JSON.stringify({ action: 'CARD', card: sampleGateCard({ diff: undefined }) }) }
    },
  })

  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await orchestrator.drain()

  assert.equal(orchestrator.activeCount, 0)
  assert.equal(modelCalls, 1)
  assert.deepEqual(
    hostCalls.map((c) => c.method),
    ['activePrepare', 'activeAdvanceGate', 'activeAbort'],
  )
  assert.deepEqual(hostCalls[2].params, { claim_token: 'ac_reject', post_id: 'p_1' })
  assert.ok(logger.warnings.length >= 1)
})

test('prompt builders are deterministic, bounded, include exact target text, schema, raw-JSON rule, recipes, and leak no vault_only fields', () => {
  const recipes = ['undo_fork', 'cut_check', 'loop_breaker', 'voice_drift', 'stall_bridge']

  for (const recipe of recipes) {
    const claim = sampleClaim({
      recipe,
      target_text: `Exact paragraph for ${recipe} with "quotes" & punctuation.`,
      allowed_lineage_ids: ['l_a', 'l_b'],
      allowed_burst_ids: [17, 18],
      vault_only: true,
      vault_only_secret: 'DO_NOT_LEAK_VAULT_SECRET',
      other_post_body: 'DO_NOT_LEAK_OTHER_POST',
    })
    const gateCard = {
      ...sampleGateCard({
        kind: 'comment',
        diff: null,
        body: 'One concise observation.',
      }),
      vault_only_note: 'DO_NOT_LEAK_CARD_SECRET',
    }

    const gateA = buildGatePrompt(claim)
    const gateB = buildGatePrompt(claim)
    assert.deepEqual(gateA, gateB, `gate prompt must be deterministic for ${recipe}`)

    const draftA = buildDraftPrompt(claim, gateCard)
    const draftB = buildDraftPrompt(claim, gateCard)
    assert.deepEqual(draftA, draftB, `draft prompt must be deterministic for ${recipe}`)

    for (const prompt of [gateA, draftA]) {
      assert.equal(typeof prompt.system, 'string')
      assert.equal(typeof prompt.user, 'string')
      assert.ok(prompt.user.includes(claim.target_text), 'must include exact target text')
      assert.ok(prompt.user.includes(claim.node_id), 'must include target node id')
      assert.ok(prompt.user.includes(recipe), 'must include recipe name')
      assert.ok(prompt.user.includes(RECIPE_INSTRUCTIONS[recipe]), 'must include recipe instruction')
      assert.ok(prompt.user.includes('l_a') && prompt.user.includes('17'), 'must include allowed evidence ids')
      assert.ok(prompt.system.includes('"NO_OP"') && prompt.system.includes('"CARD"'), 'must include §5 JSON schema')
      assert.ok(prompt.system.includes('at most 2 sentences'), 'must include 2-sentence rule')
      assert.ok(prompt.system.includes('diff.from'), 'must include diff.from rule')
      assert.match(prompt.system, /raw JSON only/i)
      assert.match(prompt.system, /no .*code fence/i)
      assert.match(prompt.user, /raw JSON only/i)
      assert.equal(prompt.user.includes('DO_NOT_LEAK_VAULT_SECRET'), false)
      assert.equal(prompt.user.includes('DO_NOT_LEAK_OTHER_POST'), false)
      assert.equal(prompt.user.includes('DO_NOT_LEAK_CARD_SECRET'), false)
      assert.equal(prompt.system.includes('DO_NOT_LEAK'), false)
    }

    // Draft prompt must include validated gate card JSON and omit null diff for comment cards.
    assert.ok(draftA.user.includes('"One concise observation."'))
    assert.equal(draftA.user.includes('"diff":null'), false)
  }

  // Bounded check on oversized inputs
  const hugeClaim = sampleClaim({
    target_text: 'x'.repeat(50_000),
    allowed_lineage_ids: Array.from({ length: 500 }, (_, i) => `l_${i}`),
    allowed_burst_ids: Array.from({ length: 500 }, (_, i) => i + 1),
  })
  const boundedGate = buildGatePrompt(hugeClaim)
  assert.ok(boundedGate.user.length < 15_000, `expected bounded prompt, got ${boundedGate.user.length} chars`)
  assert.equal(boundedGate.user.includes('l_499'), false)
})

test('a post-ingest pause gets one delayed stall recheck and never a polling loop', async () => {
  let prepares = 0
  let modelCalls = 0
  const route = { provider: 'test', model: 'test-model' }
  const orchestrator = createActiveOrchestrator({
    hostCall: async (method) => {
      if (method === 'activePrepare') {
        prepares += 1
        return { ok: true, value: { claimed: false, outcome: { outcome: 'no_candidate' } } }
      }
      throw new Error('unexpected host method: ' + method)
    },
    llm: {},
    agentDefaultModel: {},
    resolveRoute: () => route,
    callModel: async () => { modelCalls += 1; return { ok: true, text: '{}' } },
    stallRecheckMs: 15,
  })
  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await orchestrator.drain()
  assert.equal(prepares, 1, 'the first prepare ran immediately')
  assert.equal(modelCalls, 0)
  await new Promise((resolve) => setTimeout(resolve, 40))
  assert.equal(prepares, 2, 'one delayed stall recheck ran after the interval')
  await new Promise((resolve) => setTimeout(resolve, 40))
  assert.equal(prepares, 2, 'the timer-triggered recheck does not schedule another timer')
  assert.equal(modelCalls, 0)
  await orchestrator.dispose()
})

test('cancelPost aborts an in-flight run without arming a stall recheck timer', async () => {
  let prepares = 0
  const gateEntered = deferred()
  const route = { provider: 'test', model: 'test-model' }
  const orchestrator = createActiveOrchestrator({
    hostCall: async (method) => {
      if (method === 'activePrepare') {
        prepares += 1
        return { ok: true, value: { claimed: true, claim_token: 'ac_cancel_stall', claim: sampleClaim() } }
      }
      if (method === 'activeAbort') return { ok: true, value: { aborted: true } }
      throw new Error('unexpected host method: ' + method)
    },
    llm: {},
    agentDefaultModel: {},
    resolveRoute: () => route,
    callModel: async ({ signal }) => {
      gateEntered.resolve()
      return await new Promise((resolve) => {
        signal.addEventListener('abort', () => resolve({ ok: false, error: 'user_edited', aborted: true }), { once: true })
      })
    },
    stallRecheckMs: 15,
  })
  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await gateEntered.promise
  assert.equal(orchestrator.cancelPost('p_1', 'user_edited'), true)
  await orchestrator.drain()
  await new Promise((resolve) => setTimeout(resolve, 45))
  assert.equal(prepares, 1, 'aborted run must not schedule a delayed stall recheck')
  await orchestrator.dispose()
})
