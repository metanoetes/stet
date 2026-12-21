import assert from 'node:assert/strict'
import test from 'node:test'

import {
  buildLineagePrompt,
  createLineageOrchestrator,
} from '../host/lineage-orchestrator.js'

function silentLogger() {
  return { warn: () => {}, error: () => {} }
}

function sampleRequest(overrides = {}) {
  return {
    post_id: 'p_1',
    node_id: 'n_1',
    burst_id: 17,
    tx_id: 4,
    before_text: 'Old phrase about courage.',
    after_text: 'New phrase about restraint.',
    burst_json: '{"schema":"stet.burst.v1"}',
    ...overrides,
  }
}

function route() {
  return { provider: 'deepseek', model: 'deepseek-chat' }
}

test('lineage orchestrator runs prepare -> model -> commit -> abort in order', async () => {
  const events = []
  const hostCall = async (method, params) => {
    events.push({ kind: 'host', method, params: structuredClone(params) })
    if (method === 'lineagePrepare') {
      return { ok: true, value: { eligible: true, token: 'lc_1', request: sampleRequest() } }
    }
    if (method === 'lineageCommit') return { ok: true, value: { stored: true, outcome: 'stored' } }
    if (method === 'lineageAbort') return { ok: true, value: { aborted: false } }
    throw new Error('unexpected host method: ' + method)
  }
  let modelCalls = 0
  const orchestrator = createLineageOrchestrator({
    hostCall,
    llm: {},
    agentDefaultModel: {},
    resolveRoute: route,
    callModel: async (options) => {
      modelCalls += 1
      events.push({ kind: 'model', route: options.route, prompt: options.prompt })
      return { ok: true, text: '{"action":"lineage","kind":"refinement","summary":"Tightened."}' }
    },
    logger: silentLogger(),
  })
  assert.equal(orchestrator.enqueueBursts('p_1', [17]), true)
  await orchestrator.drain()
  assert.deepEqual(events.map((event) => event.kind === 'host' ? event.method : 'model'), [
    'lineagePrepare', 'model', 'lineageCommit', 'lineageAbort',
  ])
  assert.equal(modelCalls, 1)
  assert.deepEqual(events[0].params, { post_id: 'p_1', burst_id: 17 })
  assert.deepEqual(events[2].params, {
    token: 'lc_1',
    raw_reply: '{"action":"lineage","kind":"refinement","summary":"Tightened."}',
  })
  assert.deepEqual(events[3].params, { token: 'lc_1' })
})

test('lineage orchestrator skips ineligible bursts and classifies the next eligible one', async () => {
  const hostCalls = []
  const hostCall = async (method, params) => {
    hostCalls.push([method, params])
    if (method === 'lineagePrepare') {
      if (params.burst_id === 1) {
        return { ok: true, value: { eligible: false, reason: 'not_high_friction' } }
      }
      return { ok: true, value: { eligible: true, token: 'lc_2', request: sampleRequest({ burst_id: 2 }) } }
    }
    if (method === 'lineageCommit') return { ok: true, value: { stored: true } }
    if (method === 'lineageAbort') return { ok: true, value: { aborted: false } }
    throw new Error('unexpected host method: ' + method)
  }
  let modelCalls = 0
  const orchestrator = createLineageOrchestrator({
    hostCall,
    llm: {},
    agentDefaultModel: {},
    resolveRoute: route,
    callModel: async () => {
      modelCalls += 1
      return { ok: true, text: '{"action":"lineage","kind":"refinement","summary":"Tightened."}' }
    },
    logger: silentLogger(),
  })
  orchestrator.enqueueBursts('p_1', [1, 2])
  await orchestrator.drain()
  assert.equal(modelCalls, 1)
  assert.deepEqual(
    hostCalls.map(([method, params]) => [method, params.burst_id ?? params.token]),
    [
      ['lineagePrepare', 1],
      ['lineagePrepare', 2],
      ['lineageCommit', 'lc_2'],
      ['lineageAbort', 'lc_2'],
    ],
  )
})

test('lineage orchestrator makes zero host calls without a usable route', async () => {
  const hostCalls = []
  const orchestrator = createLineageOrchestrator({
    hostCall: async (...args) => { hostCalls.push(args); return { ok: true, value: {} } },
    llm: null,
    agentDefaultModel: null,
    logger: silentLogger(),
  })
  assert.equal(orchestrator.enqueueBursts('p_1', [17]), false)
  await orchestrator.drain()
  assert.deepEqual(hostCalls, [])
})

test('lineage orchestrator sends transport_error to commit after model failure', async () => {
  const commits = []
  const hostCall = async (method, params) => {
    if (method === 'lineagePrepare') {
      return { ok: true, value: { eligible: true, token: 'lc_3', request: sampleRequest() } }
    }
    if (method === 'lineageCommit') { commits.push(params); return { ok: true, value: { stored: false } } }
    if (method === 'lineageAbort') return { ok: true, value: { aborted: false } }
    throw new Error('unexpected host method: ' + method)
  }
  const orchestrator = createLineageOrchestrator({
    hostCall,
    llm: {},
    agentDefaultModel: {},
    resolveRoute: route,
    callModel: async () => ({ ok: false, error: 'adapter timeout', aborted: true }),
    logger: silentLogger(),
  })
  orchestrator.enqueueBursts('p_1', [17])
  await orchestrator.drain()
  assert.deepEqual(commits, [{ token: 'lc_3', transport_error: 'adapter timeout' }])
})

test('lineage cancelPost aborts an in-flight model call and runs lineageAbort cleanup', async () => {
  let started
  const startedPromise = new Promise((resolve) => { started = resolve })
  const seen = []
  const hostCall = async (method, params) => {
    seen.push([method, params])
    if (method === 'lineagePrepare') {
      return { ok: true, value: { eligible: true, token: 'lc_4', request: sampleRequest() } }
    }
    if (method === 'lineageCommit') return { ok: true, value: { stored: false } }
    if (method === 'lineageAbort') return { ok: true, value: { aborted: true } }
    throw new Error('unexpected host method: ' + method)
  }
  const orchestrator = createLineageOrchestrator({
    hostCall,
    llm: {},
    agentDefaultModel: {},
    resolveRoute: route,
    callModel: async ({ signal }) => {
      started()
      return await new Promise((resolve) => {
        const abort = () => resolve({ ok: false, error: 'aborted', aborted: true })
        if (signal.aborted) abort()
        else signal.addEventListener('abort', abort, { once: true })
      })
    },
    logger: silentLogger(),
  })
  orchestrator.enqueueBursts('p_1', [17])
  await startedPromise
  assert.equal(orchestrator.cancelPost('p_1'), true)
  await orchestrator.drain()
  assert.equal(seen.some(([method]) => method === 'lineageCommit'), false)
  assert.deepEqual(seen.at(-1), ['lineageAbort', { token: 'lc_4' }])
})

test('lineage prompt is bounded, contains the contract, and drops unlisted fields', () => {
  const prompt = buildLineagePrompt(sampleRequest({
    before_text: 'SECRET_BEFORE',
    after_text: 'SECRET_AFTER',
    extra_secret: 'DO_NOT_LEAK',
  }))
  assert.ok(prompt.system.includes('"action":"lineage"'))
  assert.ok(prompt.system.includes('"action":"NO_OP"'))
  assert.ok(prompt.system.includes('tone_shift'))
  assert.ok(prompt.system.includes('abandoned_branch'))
  assert.match(prompt.system, /raw JSON/i)
  assert.match(prompt.user, /SECRET_BEFORE/)
  assert.match(prompt.user, /SECRET_AFTER/)
  assert.equal(prompt.user.includes('DO_NOT_LEAK'), false)
  assert.equal(prompt.system.includes('DO_NOT_LEAK'), false)
  const huge = buildLineagePrompt(sampleRequest({ before_text: 'x'.repeat(50_000) }))
  assert.ok(huge.user.length < 30_000)
})
