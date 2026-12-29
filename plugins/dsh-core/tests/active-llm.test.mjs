import assert from 'node:assert/strict'
import test from 'node:test'

import { callActiveModel, resolveActiveRoute } from '../host/active-llm.js'

function createFakeLlm({
  providers = [{ id: 'deepseek', name: 'DeepSeek' }],
  includeListProviders = true,
  defaultMaxTokens,
  defaultReasoningEffort,
  onPrepareCall,
  onStream,
  chunks = [],
} = {}) {
  const prepareCalls = []
  const streamCalls = []

  const llm = {
    prepareCalls,
    streamCalls,
    async prepareCall(config, signal) {
      prepareCalls.push({ config: structuredClone(config), signal })
      if (onPrepareCall) {
        return await onPrepareCall(config, signal)
      }
      const resolvedConfig = Object.freeze({
        ...config,
        ...(config.maxTokens === undefined && defaultMaxTokens !== undefined
          ? { maxTokens: defaultMaxTokens }
          : {}),
        ...(config.reasoningEffort === undefined && defaultReasoningEffort !== undefined
          ? { reasoningEffort: defaultReasoningEffort }
          : {}),
      })
      let dispatched = false
      return Object.freeze({
        config: resolvedConfig,
        stream(options) {
          streamCalls.push({ options })
          if (dispatched) {
            const err = new Error('a prepared LLM call can only be dispatched once')
            err.code = 'INVALID_PREPARED_CALL'
            throw err
          }
          dispatched = true
          if (onStream) return onStream(options, resolvedConfig)
          return (async function* () {
            for (const chunk of chunks) {
              yield chunk
            }
          })()
        },
      })
    },
  }

  if (includeListProviders) {
    llm.listProviders = () => providers.map((entry) => (typeof entry === 'string' ? entry : { ...entry }))
  }

  return llm
}

test('resolveActiveRoute uses agentDefaultModel.currentSelection() when no stage override is set', () => {
  const llm = createFakeLlm({
    providers: [{ id: 'deepseek', name: 'DeepSeek' }],
  })
  const agentDefaultModel = {
    currentSelection() {
      return { provider: 'deepseek', model: 'deepseek-chat', reasoningEffort: 'medium' }
    },
  }

  const route = resolveActiveRoute({ llm, agentDefaultModel, config: {}, stage: 'gate' })
  assert.deepEqual(route, {
    provider: 'deepseek',
    model: 'deepseek-chat',
    reasoningEffort: 'medium',
  })
})

test('resolveActiveRoute prefers explicit per-stage config override over default selection', () => {
  const llm = createFakeLlm({
    providers: [
      { id: 'deepseek', name: 'DeepSeek' },
      { id: 'anthropic', name: 'Anthropic' },
      { id: 'openai', name: 'OpenAI' },
    ],
  })
  const agentDefaultModel = {
    currentSelection() {
      return { provider: 'deepseek', model: 'deepseek-chat' }
    },
  }
  const config = {
    activeMode: {
      gateModel: { provider: 'anthropic', model: 'claude-haiku', reasoningEffort: 'low' },
      draftModel: 'openai/gpt-5',
    },
  }

  assert.deepEqual(
    resolveActiveRoute({ llm, agentDefaultModel, config, stage: 'gate' }),
    { provider: 'anthropic', model: 'claude-haiku', reasoningEffort: 'low' },
  )
  assert.deepEqual(
    resolveActiveRoute({ llm, agentDefaultModel, config, stage: 'draft' }),
    { provider: 'openai', model: 'gpt-5' },
  )
  assert.deepEqual(
    resolveActiveRoute({ llm, agentDefaultModel, config, stage: 'other' }),
    { provider: 'deepseek', model: 'deepseek-chat' },
  )
})

test('resolveActiveRoute returns null safely for missing llm, missing default selection, empty fields, or unregistered provider', () => {
  const validDefault = {
    currentSelection: () => ({ provider: 'deepseek', model: 'deepseek-chat' }),
  }

  // Missing llm or missing prepareCall
  assert.equal(resolveActiveRoute(), null)
  assert.equal(resolveActiveRoute({ llm: null, agentDefaultModel: validDefault, stage: 'gate' }), null)
  assert.equal(resolveActiveRoute({ llm: {}, agentDefaultModel: validDefault, stage: 'gate' }), null)

  const llm = createFakeLlm({
    providers: [{ id: 'deepseek', name: 'DeepSeek' }],
  })

  // Missing default selection service or throwing currentSelection
  assert.equal(resolveActiveRoute({ llm, agentDefaultModel: null, stage: 'gate' }), null)
  assert.equal(
    resolveActiveRoute({
      llm,
      agentDefaultModel: {
        currentSelection() {
          throw new Error('service unavailable')
        },
      },
      stage: 'gate',
    }),
    null,
  )

  // Empty provider or model
  assert.equal(
    resolveActiveRoute({
      llm,
      agentDefaultModel: { currentSelection: () => ({ provider: '', model: 'deepseek-chat' }) },
      stage: 'gate',
    }),
    null,
  )
  assert.equal(
    resolveActiveRoute({
      llm,
      agentDefaultModel: { currentSelection: () => ({ provider: 'deepseek', model: '   ' }) },
      stage: 'gate',
    }),
    null,
  )

  // Provider not registered according to listProviders
  assert.equal(
    resolveActiveRoute({
      llm,
      agentDefaultModel: { currentSelection: () => ({ provider: 'unregistered', model: 'm1' }) },
      stage: 'gate',
    }),
    null,
  )
  assert.equal(
    resolveActiveRoute({
      llm,
      agentDefaultModel: validDefault,
      config: { activeMode: { gateModel: { provider: 'unregistered', model: 'm1' } } },
      stage: 'gate',
    }),
    null,
  )

  // Throwing listProviders fails closed
  const throwingListLlm = createFakeLlm()
  throwingListLlm.listProviders = () => {
    throw new Error('registry error')
  }
  assert.equal(resolveActiveRoute({ llm: throwingListLlm, agentDefaultModel: validDefault, stage: 'gate' }), null)

  // When listProviders is absent, route still resolves
  const noListLlm = createFakeLlm({ includeListProviders: false })
  assert.deepEqual(
    resolveActiveRoute({ llm: noListLlm, agentDefaultModel: validDefault, stage: 'gate' }),
    { provider: 'deepseek', model: 'deepseek-chat' },
  )
})

test('callActiveModel accumulates only text-delta, ignores reasoning-delta, preserves frozen prepared.config, and calls prepareCall/stream once', async () => {
  const llm = createFakeLlm({
    defaultMaxTokens: 2048,
    chunks: [
      { type: 'block-start', index: 0, blockType: 'reasoning' },
      { type: 'reasoning-delta', index: 0, text: 'secret chain of thought' },
      { type: 'block-end', index: 0, block: { type: 'reasoning', text: 'secret chain of thought' } },
      { type: 'block-start', index: 1, blockType: 'text' },
      { type: 'text-delta', index: 1, text: 'Hello, ' },
      { type: 'reasoning-delta', index: 2, text: 'more internal thinking' },
      { type: 'text-delta', index: 1, text: 'world!' },
      { type: 'block-end', index: 1, block: { type: 'text', text: 'Hello, world!' } },
      { type: 'usage', usage: { inputTokens: 10, outputTokens: 5 } },
      { type: 'finish', reason: { kind: 'stop' } },
    ],
  })

  const result = await callActiveModel({
    llm,
    route: { provider: 'deepseek', model: 'deepseek-reasoner', reasoningEffort: 'high' },
    prompt: { system: 'You are concise.', user: 'Say hi.' },
  })

  assert.deepEqual(result, { ok: true, text: 'Hello, world!' })
  assert.equal(llm.prepareCalls.length, 1)
  assert.equal(llm.streamCalls.length, 1)

  assert.deepEqual(llm.prepareCalls[0].config, {
    provider: 'deepseek',
    model: 'deepseek-reasoner',
    reasoningEffort: 'high',
  })

  const streamOptions = llm.streamCalls[0].options
  assert.equal(streamOptions.provider, 'deepseek')
  assert.equal(streamOptions.model, 'deepseek-reasoner')
  assert.equal(streamOptions.reasoningEffort, 'high')
  assert.equal(streamOptions.maxTokens, 2048)
  assert.equal(streamOptions.system, 'You are concise.')
  assert.deepEqual(streamOptions.messages, [
    { role: 'user', content: [{ type: 'text', text: 'Say hi.' }] },
  ])
})

test('callActiveModel fails closed when only reasoning-delta or whitespace text is emitted before stop', async () => {
  const reasoningOnlyLlm = createFakeLlm({
    chunks: [
      { type: 'reasoning-delta', index: 0, text: 'only thinking, no visible text' },
      { type: 'finish', reason: { kind: 'stop' } },
    ],
  })

  const result = await callActiveModel({
    llm: reasoningOnlyLlm,
    route: { provider: 'deepseek', model: 'deepseek-reasoner' },
    prompt: { user: 'Answer me.' },
    maxTokens: 128,
  })

  assert.equal(result.ok, false)
  assert.equal(result.aborted, false)
  assert.match(result.error, /empty/i)
  assert.equal(reasoningOnlyLlm.prepareCalls.length, 1)
  assert.equal(reasoningOnlyLlm.prepareCalls[0].config.maxTokens, 128)
  assert.equal(reasoningOnlyLlm.streamCalls.length, 1)
})

test('callActiveModel maps error, aborted, max-tokens, and missing finish reasons to fail-closed results', async () => {
  // finish: error
  {
    const llm = createFakeLlm({
      chunks: [
        { type: 'text-delta', index: 0, text: 'partial' },
        { type: 'finish', reason: { kind: 'error', failure: { code: 'SERVER', message: 'upstream 502' } } },
      ],
    })
    const res = await callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
    })
    assert.equal(res.ok, false)
    assert.equal(res.aborted, false)
    assert.match(res.error, /SERVER/)
    assert.match(res.error, /upstream 502/)
    assert.equal(llm.prepareCalls.length, 1)
    assert.equal(llm.streamCalls.length, 1)
  }

  // finish: aborted
  {
    const llm = createFakeLlm({
      chunks: [
        { type: 'text-delta', index: 0, text: 'partial' },
        { type: 'finish', reason: { kind: 'aborted', failure: { code: 'ABORTED', message: 'cancelled' } } },
      ],
    })
    const res = await callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
    })
    assert.equal(res.ok, false)
    assert.equal(res.aborted, true)
    assert.match(res.error, /aborted/i)
    assert.equal(llm.prepareCalls.length, 1)
    assert.equal(llm.streamCalls.length, 1)
  }

  // finish: max-tokens
  {
    const llm = createFakeLlm({
      chunks: [
        { type: 'text-delta', index: 0, text: 'truncated output' },
        { type: 'finish', reason: { kind: 'max-tokens' } },
      ],
    })
    const res = await callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
    })
    assert.equal(res.ok, false)
    assert.equal(res.aborted, false)
    assert.match(res.error, /max-tokens/i)
    assert.equal(llm.prepareCalls.length, 1)
    assert.equal(llm.streamCalls.length, 1)
  }

  // missing finish chunk
  {
    const llm = createFakeLlm({
      chunks: [{ type: 'text-delta', index: 0, text: 'no terminal chunk' }],
    })
    const res = await callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
    })
    assert.equal(res.ok, false)
    assert.equal(res.aborted, false)
    assert.match(res.error, /finish/i)
    assert.equal(llm.prepareCalls.length, 1)
    assert.equal(llm.streamCalls.length, 1)
  }
})

test('callActiveModel catches thrown stream errors without throwing into caller', async () => {
  const llm = createFakeLlm({
    onStream() {
      return (async function* () {
        yield { type: 'text-delta', index: 0, text: 'before boom' }
        throw new Error('socket reset')
      })()
    },
  })

  const res = await callActiveModel({
    llm,
    route: { provider: 'deepseek', model: 'deepseek-chat' },
    prompt: { user: 'test' },
  })

  assert.equal(res.ok, false)
  assert.equal(res.aborted, false)
  assert.match(res.error, /socket reset/)
  assert.equal(llm.prepareCalls.length, 1)
  assert.equal(llm.streamCalls.length, 1)
})

test('callActiveModel maps no-adapter error from prepareCall to fail-closed result without calling stream', async () => {
  const llm = createFakeLlm({
    async onPrepareCall(config) {
      const err = new Error(`no adapter registered for provider "${config.provider}"`)
      err.code = 'NO_ADAPTER'
      throw err
    },
  })

  const res = await callActiveModel({
    llm,
    route: { provider: 'missing-provider', model: 'any-model' },
    prompt: { user: 'test' },
  })

  assert.equal(res.ok, false)
  assert.equal(res.aborted, false)
  assert.match(res.error, /NO_ADAPTER/)
  assert.equal(llm.prepareCalls.length, 1)
  assert.equal(llm.streamCalls.length, 0)
})

test('callActiveModel enforces timeoutMs via AbortSignal composition and fails closed', async () => {
  let observedSignal
  const llm = createFakeLlm({
    onStream(options) {
      observedSignal = options.signal
      return (async function* () {
        yield { type: 'text-delta', index: 0, text: 'slow start' }
        await new Promise(() => {})
      })()
    },
  })

  const res = await callActiveModel({
    llm,
    route: { provider: 'deepseek', model: 'deepseek-chat' },
    prompt: { user: 'test' },
    timeoutMs: 30,
  })

  assert.equal(res.ok, false)
  assert.equal(res.aborted, true)
  assert.match(res.error, /timed out/i)
  assert.equal(observedSignal?.aborted, true)
  assert.equal(llm.prepareCalls.length, 1)
  assert.equal(llm.streamCalls.length, 1)
})

test('callActiveModel respects pre-aborted and in-flight caller AbortSignal', async () => {
  // Pre-aborted caller signal short-circuits before prepareCall
  {
    const controller = new AbortController()
    controller.abort(new Error('user cancelled early'))
    const llm = createFakeLlm({
      chunks: [
        { type: 'text-delta', index: 0, text: 'should not run' },
        { type: 'finish', reason: { kind: 'stop' } },
      ],
    })

    const res = await callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
      signal: controller.signal,
    })

    assert.equal(res.ok, false)
    assert.equal(res.aborted, true)
    assert.match(res.error, /user cancelled early/)
    assert.equal(llm.prepareCalls.length, 0)
    assert.equal(llm.streamCalls.length, 0)
  }

  // In-flight caller abort composed with timeoutMs
  {
    const controller = new AbortController()
    let observedSignal
    const llm = createFakeLlm({
      onStream(options) {
        observedSignal = options.signal
        return (async function* () {
          yield { type: 'text-delta', index: 0, text: 'partial' }
          await new Promise((_, reject) => {
            options.signal.addEventListener('abort', () => reject(options.signal.reason), { once: true })
          })
        })()
      },
    })

    const pending = callActiveModel({
      llm,
      route: { provider: 'deepseek', model: 'deepseek-chat' },
      prompt: { user: 'test' },
      timeoutMs: 5000,
      signal: controller.signal,
    })

    setTimeout(() => controller.abort(new Error('caller stopped')), 15)
    const res = await pending

    assert.equal(res.ok, false)
    assert.equal(res.aborted, true)
    assert.match(res.error, /caller stopped/)
    assert.equal(observedSignal?.aborted, true)
    assert.equal(llm.prepareCalls.length, 1)
    assert.equal(llm.streamCalls.length, 1)
  }
})

test('callActiveModel fails closed for missing llm service or invalid arguments without throwing', async () => {
  const noLlm = await callActiveModel({
    llm: null,
    route: { provider: 'deepseek', model: 'deepseek-chat' },
    prompt: { user: 'hi' },
  })
  assert.equal(noLlm.ok, false)
  assert.equal(noLlm.aborted, false)

  const llm = createFakeLlm()
  const badRoute = await callActiveModel({
    llm,
    route: { provider: '', model: 'deepseek-chat' },
    prompt: { user: 'hi' },
  })
  assert.equal(badRoute.ok, false)
  assert.equal(badRoute.aborted, false)

  const badPrompt = await callActiveModel({
    llm,
    route: { provider: 'deepseek', model: 'deepseek-chat' },
    prompt: { user: '' },
  })
  assert.equal(badPrompt.ok, false)
  assert.equal(badPrompt.aborted, false)
  assert.equal(llm.prepareCalls.length, 0)
})
