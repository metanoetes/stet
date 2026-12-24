// Host-side LLM helper for Stet's active mode.
//
// Wraps DSH's `llm` and `agentDefaultModel` services with zero runtime dependencies and
// fail-closed semantics so background orchestration never receives unhandled exceptions or
// partial/truncated outputs treated as valid model responses.

function nonEmptyString(value) {
  if (typeof value !== 'string') return ''
  return value.trim()
}

function parseRouteCandidate(raw) {
  if (raw === undefined || raw === null) return { present: false, route: null }

  if (typeof raw === 'string') {
    const trimmed = raw.trim()
    if (trimmed.length === 0) return { present: false, route: null }
    const slash = trimmed.indexOf('/')
    if (slash <= 0 || slash >= trimmed.length - 1) {
      return { present: true, route: null }
    }
    const provider = trimmed.slice(0, slash).trim()
    const model = trimmed.slice(slash + 1).trim()
    if (provider.length === 0 || model.length === 0) {
      return { present: true, route: null }
    }
    return { present: true, route: { provider, model } }
  }

  if (typeof raw === 'object') {
    const hasFields =
      raw.provider !== undefined ||
      raw.model !== undefined ||
      raw.reasoningEffort !== undefined
    if (!hasFields) return { present: false, route: null }

    const provider = nonEmptyString(raw.provider)
    const model = nonEmptyString(raw.model)
    if (provider.length === 0 || model.length === 0) {
      return { present: true, route: null }
    }
    const reasoningEffort = nonEmptyString(raw.reasoningEffort)
    return {
      present: true,
      route: reasoningEffort.length > 0
        ? { provider, model, reasoningEffort }
        : { provider, model },
    }
  }

  return { present: true, route: null }
}

function isProviderRegistered(llm, provider) {
  if (typeof llm.listProviders !== 'function') return true
  let providers
  try {
    providers = llm.listProviders()
  } catch {
    return false
  }
  if (!providers || typeof providers[Symbol.iterator] !== 'function') return false
  for (const entry of providers) {
    if (typeof entry === 'string' && entry === provider) return true
    if (entry && typeof entry === 'object' && entry.id === provider) return true
  }
  return false
}

function formatFailure(failure) {
  if (!failure || typeof failure !== 'object') return ''
  const code = nonEmptyString(failure.code)
  const message = nonEmptyString(failure.message)
  if (code.length > 0 && message.length > 0) return `${code}: ${message}`
  return message || code
}

function formatError(error, fallback) {
  if (error instanceof Error) {
    const code = nonEmptyString(error.code)
    const message = nonEmptyString(error.message)
    if (code.length > 0 && message.length > 0) return `${code}: ${message}`
    if (message.length > 0) return message
    return nonEmptyString(error.name) || fallback
  }
  if (typeof error === 'string') {
    const trimmed = error.trim()
    if (trimmed.length > 0) return trimmed
  }
  if (error && typeof error === 'object') {
    const formatted = formatFailure(error)
    if (formatted.length > 0) return formatted
  }
  return fallback
}

function isAbortLikeError(error) {
  if (!error || typeof error !== 'object') return false
  const name = typeof error.name === 'string' ? error.name : ''
  const code = typeof error.code === 'string' ? error.code : ''
  return (
    name === 'AbortError' ||
    name === 'TimeoutError' ||
    code === 'ABORTED' ||
    code === 'ABORT_ERR'
  )
}

function createAbortError(message, name = 'AbortError') {
  const err = new Error(message)
  err.name = name
  return err
}

function composeExecutionSignal(callerSignal, timeoutMs) {
  const hasTimeout = typeof timeoutMs === 'number' && Number.isFinite(timeoutMs) && timeoutMs > 0
  let timeoutSignal
  let timer = null
  let fallbackController = null
  const cleanups = []

  if (hasTimeout) {
    if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function') {
      timeoutSignal = AbortSignal.timeout(timeoutMs)
    } else {
      const timeoutController = new AbortController()
      timeoutSignal = timeoutController.signal
      timer = setTimeout(() => {
        timeoutController.abort(
          createAbortError(`LLM request timed out after ${timeoutMs}ms`, 'TimeoutError'),
        )
      }, timeoutMs)
      if (typeof timer.unref === 'function') timer.unref()
      cleanups.push(() => {
        if (timer !== null) {
          clearTimeout(timer)
          timer = null
        }
      })
    }
  }

  let effectiveSignal
  if (callerSignal && timeoutSignal) {
    if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.any === 'function') {
      effectiveSignal = AbortSignal.any([callerSignal, timeoutSignal])
    } else {
      fallbackController = new AbortController()
      effectiveSignal = fallbackController.signal
      const forward = (source) => {
        if (!fallbackController.signal.aborted) {
          fallbackController.abort(source.reason)
        }
      }
      if (callerSignal.aborted) {
        forward(callerSignal)
      } else if (timeoutSignal.aborted) {
        forward(timeoutSignal)
      } else {
        const onCaller = () => forward(callerSignal)
        const onTimeout = () => forward(timeoutSignal)
        callerSignal.addEventListener('abort', onCaller, { once: true })
        timeoutSignal.addEventListener('abort', onTimeout, { once: true })
        cleanups.push(() => {
          callerSignal.removeEventListener('abort', onCaller)
          timeoutSignal.removeEventListener('abort', onTimeout)
        })
      }
    }
  } else {
    effectiveSignal = callerSignal ?? timeoutSignal
  }

  return {
    signal: effectiveSignal,
    isTimeout: () => Boolean(timeoutSignal?.aborted && !callerSignal?.aborted),
    isCallerAborted: () => Boolean(callerSignal?.aborted),
    cleanup() {
      for (const fn of cleanups) {
        try {
          fn()
        } catch {
          // Best-effort cleanup.
        }
      }
    },
  }
}

function raceWithSignal(promise, signal) {
  if (!signal) return promise
  if (signal.aborted) {
    // Prevent unhandled rejection if the underlying operation settles later.
    Promise.resolve(promise).catch(() => {})
    return Promise.reject(signal.reason ?? createAbortError('LLM request aborted'))
  }

  let onAbort
  const abortPromise = new Promise((_, reject) => {
    onAbort = () => {
      reject(signal.reason ?? createAbortError('LLM request aborted'))
    }
    signal.addEventListener('abort', onAbort, { once: true })
  })

  // Prevent unhandled rejection if abort wins before the underlying promise rejects.
  Promise.resolve(promise).catch(() => {})

  return Promise.race([promise, abortPromise]).finally(() => {
    signal.removeEventListener('abort', onAbort)
  })
}

/**
 * Resolve the LLM route for a specific v8 Stet role (`'gate'`, `'compile'`, `'draft'`, `'embed'`).
 *
 * Cost & safety invariants:
 * - `'compile'` (background ontology + formula extraction) checks vault-persisted `modelRouting.compile`,
 *   then `config.models.compile` / `config.ontology.model` (supporting both `"provider/model"` strings
 *   and `{ provider, model }` objects), and NEVER falls back to `agentDefaultModel`.
 * - `'gate'` (Active Mode G1 `NO_OP` gatekeeper + high-friction burst `trace_gloss`) checks
 *   `modelRouting.gate`, then `config.models.gate` / `config.activeMode.gateModel`, then inherits
 *   the resolved `'compile'` route when unset, and NEVER falls back to `agentDefaultModel`.
 * - `'draft'` (post-gate Active Mode margin card drafting) checks `modelRouting.draft`, then
 *   `config.models.draft` / `config.activeMode.draftModel`, and falls back to `agentDefaultModel`
 *   only when `allow_chat_fallback_for_draft !== false`.
 */
export function resolveRoleRoute({
  llm,
  agentDefaultModel,
  config,
  modelRouting = null,
  role,
} = {}) {
  if (!llm || typeof llm.prepareCall !== 'function') return null

  const routingCfg = modelRouting && typeof modelRouting === 'object'
    ? (modelRouting.config && typeof modelRouting.config === 'object' ? modelRouting.config : modelRouting)
    : null
  const modelsCfg = config && typeof config === 'object' && config.models && typeof config.models === 'object'
    ? config.models
    : null
  const activeMode = config && typeof config === 'object' && config.activeMode && typeof config.activeMode === 'object'
    ? config.activeMode
    : null
  const ontologyCfg = config && typeof config === 'object' && config.ontology && typeof config.ontology === 'object'
    ? config.ontology
    : null

  const tryCandidate = (raw) => {
    const parsed = parseRouteCandidate(raw)
    if (!parsed.present) return { present: false, route: null }
    if (!parsed.route || !isProviderRegistered(llm, parsed.route.provider)) {
      return { present: true, route: null }
    }
    return { present: true, route: parsed.route }
  }

  const resolveCompile = () => {
    const slot = routingCfg?.compile
    if (slot && typeof slot === 'object') {
      if (slot.enabled === false) return null
      if (slot.route !== undefined && slot.route !== null && String(slot.route).trim() !== '') {
        return tryCandidate(slot.route).route
      }
    }
    if (modelsCfg && modelsCfg.compile !== undefined) {
      const c = tryCandidate(modelsCfg.compile)
      if (c.present) return c.route
    }
    if (ontologyCfg && ontologyCfg.model !== undefined) {
      const c = tryCandidate(ontologyCfg.model)
      if (c.present) return c.route
    }
    return null
  }

  if (role === 'compile') {
    return resolveCompile()
  }

  if (role === 'gate') {
    const slot = routingCfg?.gate
    if (slot && typeof slot === 'object') {
      if (slot.enabled === false) return null
      if (slot.route !== undefined && slot.route !== null && String(slot.route).trim() !== '') {
        return tryCandidate(slot.route).route
      }
    }
    if (modelsCfg && modelsCfg.gate !== undefined) {
      const c = tryCandidate(modelsCfg.gate)
      if (c.present) return c.route
    }
    if (activeMode && activeMode.gateModel !== undefined) {
      const c = tryCandidate(activeMode.gateModel)
      if (c.present) return c.route
    }
    return resolveCompile()
  }

  if (role === 'draft') {
    const slot = routingCfg?.draft
    if (slot && typeof slot === 'object') {
      if (slot.enabled === false) return null
      if (slot.route !== undefined && slot.route !== null && String(slot.route).trim() !== '') {
        return tryCandidate(slot.route).route
      }
    }
    if (modelsCfg && modelsCfg.draft !== undefined) {
      const c = tryCandidate(modelsCfg.draft)
      if (c.present) return c.route
    }
    if (activeMode && activeMode.draftModel !== undefined) {
      const c = tryCandidate(activeMode.draftModel)
      if (c.present) return c.route
    }
    const allowChatFallback = routingCfg?.allow_chat_fallback_for_draft !== false
      && config?.allowChatFallbackForDraft !== false
    if (!allowChatFallback) return null
    if (!agentDefaultModel || typeof agentDefaultModel.currentSelection !== 'function') {
      return null
    }
    let selection
    try {
      selection = agentDefaultModel.currentSelection()
    } catch {
      return null
    }
    return tryCandidate(selection).route
  }

  if (role === 'embed') {
    const slot = routingCfg?.embed
    if (slot && typeof slot === 'object') {
      if (slot.enabled === false) return null
      if (slot.route !== undefined && slot.route !== null && String(slot.route).trim() !== '') {
        return tryCandidate(slot.route).route
      }
    }
    if (modelsCfg && modelsCfg.embed !== undefined) {
      const c = tryCandidate(modelsCfg.embed)
      if (c.present) return c.route
    }
    return null
  }

  return null
}

/**
 * Resolve the active LLM route for a given Stet active-mode stage (`'gate'` or `'draft'`).
 *
 * Precedence:
 * 1. Explicit per-stage override (`config.activeMode.gateModel` or `config.activeMode.draftModel`)
 * 2. Host default selection (`agentDefaultModel.currentSelection()`)
 *
 * Returns `null` (never throws) when the `llm` service lacks `prepareCall`, when no valid
 * non-empty `provider`/`model` pair can be resolved, or when `llm.listProviders()` is available
 * and does not include the resolved provider.
 */
export function resolveActiveRoute({ llm, agentDefaultModel, config, stage } = {}) {
  if (!llm || typeof llm.prepareCall !== 'function') return null

  const activeMode = config && typeof config === 'object' ? config.activeMode : undefined
  let stageOverride
  if (activeMode && typeof activeMode === 'object') {
    if (stage === 'gate') stageOverride = activeMode.gateModel
    else if (stage === 'draft') stageOverride = activeMode.draftModel
  }

  let route = null
  const parsedOverride = parseRouteCandidate(stageOverride)
  if (parsedOverride.present) {
    route = parsedOverride.route
  } else {
    if (!agentDefaultModel || typeof agentDefaultModel.currentSelection !== 'function') {
      return null
    }
    let selection
    try {
      selection = agentDefaultModel.currentSelection()
    } catch {
      return null
    }
    route = parseRouteCandidate(selection).route
  }

  if (!route) return null
  if (!isProviderRegistered(llm, route.provider)) return null
  return route
}

/**
 * Execute a single non-tool text completion through DSH's `llm.prepareCall` + `prepared.stream`.
 *
 * Fail-closed contract:
 * - Never throws; always resolves to `{ ok: true, text }` or `{ ok: false, error, aborted }`.
 * - Accumulates only `text-delta` chunks; ignores `reasoning-delta` and all other chunk types.
 * - Succeeds only when the stream terminates with `{ type: 'finish', reason: { kind: 'stop' } }`
 *   and produces non-empty text.
 * - Never mutates `prepared.config`.
 */
export async function callActiveModel({ llm, route, prompt, maxTokens, timeoutMs, signal } = {}) {
  if (!llm || typeof llm.prepareCall !== 'function') {
    return { ok: false, error: 'LLM service unavailable (missing prepareCall)', aborted: false }
  }

  const normalizedRoute = parseRouteCandidate(route).route
  if (!normalizedRoute) {
    return { ok: false, error: 'Invalid LLM route: non-empty provider and model are required', aborted: false }
  }

  if (!prompt || typeof prompt !== 'object' || typeof prompt.user !== 'string' || prompt.user.length === 0) {
    return { ok: false, error: 'Invalid prompt: non-empty prompt.user string is required', aborted: false }
  }

  if (timeoutMs !== undefined && (typeof timeoutMs !== 'number' || !Number.isFinite(timeoutMs) || timeoutMs <= 0)) {
    return { ok: false, error: 'Invalid timeoutMs: must be a positive finite number', aborted: false }
  }

  if (signal?.aborted) {
    return {
      ok: false,
      error: formatError(signal.reason, 'LLM request aborted'),
      aborted: true,
    }
  }

  const composed = composeExecutionSignal(signal, timeoutMs)
  const effectiveSignal = composed.signal

  const abortedFailure = (err) => {
    if (composed.isTimeout()) {
      return {
        ok: false,
        error: `LLM request timed out after ${timeoutMs}ms`,
        aborted: true,
      }
    }
    return {
      ok: false,
      error: formatError(err ?? effectiveSignal?.reason, 'LLM request aborted'),
      aborted: true,
    }
  }

  try {
    const callConfig = {
      provider: normalizedRoute.provider,
      model: normalizedRoute.model,
    }
    if (normalizedRoute.reasoningEffort !== undefined) {
      callConfig.reasoningEffort = normalizedRoute.reasoningEffort
    }
    if (typeof maxTokens === 'number' && Number.isSafeInteger(maxTokens) && maxTokens > 0) {
      callConfig.maxTokens = maxTokens
    }

    const prepared = await raceWithSignal(
      Promise.resolve().then(() => llm.prepareCall(callConfig, effectiveSignal)),
      effectiveSignal,
    )

    if (effectiveSignal?.aborted) {
      return abortedFailure()
    }

    if (
      !prepared ||
      typeof prepared !== 'object' ||
      !prepared.config ||
      typeof prepared.config !== 'object' ||
      typeof prepared.stream !== 'function'
    ) {
      return {
        ok: false,
        error: 'LLM prepareCall returned an invalid prepared call handle',
        aborted: false,
      }
    }

    const system = typeof prompt.system === 'string' && prompt.system.length > 0
      ? prompt.system
      : undefined

    const streamOptions = {
      ...prepared.config,
      ...(system !== undefined ? { system } : {}),
      messages: [
        {
          role: 'user',
          content: [{ type: 'text', text: prompt.user }],
        },
      ],
      ...(effectiveSignal !== undefined ? { signal: effectiveSignal } : {}),
    }

    const iterable = prepared.stream(streamOptions)
    if (!iterable || typeof iterable[Symbol.asyncIterator] !== 'function') {
      return {
        ok: false,
        error: 'LLM prepared stream is not async iterable',
        aborted: false,
      }
    }

    const iterator = iterable[Symbol.asyncIterator]()
    let text = ''
    let finishReason = null

    try {
      while (true) {
        if (effectiveSignal?.aborted) {
          return abortedFailure()
        }
        const step = await raceWithSignal(iterator.next(), effectiveSignal)
        if (step.done) break
        const chunk = step.value
        if (!chunk || typeof chunk !== 'object') continue
        if (chunk.type === 'text-delta' && typeof chunk.text === 'string') {
          text += chunk.text
        } else if (chunk.type === 'finish') {
          finishReason = chunk.reason ?? null
        }
      }
    } finally {
      if (effectiveSignal?.aborted && typeof iterator.return === 'function') {
        try {
          Promise.resolve(iterator.return()).catch(() => {})
        } catch {
          // Best-effort iterator cleanup after abort/timeout.
        }
      }
    }

    if (effectiveSignal?.aborted) {
      return abortedFailure()
    }

    if (!finishReason || typeof finishReason !== 'object' || typeof finishReason.kind !== 'string') {
      return {
        ok: false,
        error: 'LLM stream ended without a finish chunk',
        aborted: false,
      }
    }

    if (finishReason.kind === 'aborted') {
      if (composed.isTimeout()) {
        return {
          ok: false,
          error: `LLM request timed out after ${timeoutMs}ms`,
          aborted: true,
        }
      }
      const detail = formatFailure(finishReason.failure)
      return {
        ok: false,
        error: detail.length > 0 ? `LLM request aborted: ${detail}` : 'LLM request aborted',
        aborted: true,
      }
    }

    if (finishReason.kind === 'error') {
      const detail = formatFailure(finishReason.failure)
      return {
        ok: false,
        error: detail.length > 0 ? `LLM request failed: ${detail}` : 'LLM request failed',
        aborted: false,
      }
    }

    if (finishReason.kind === 'max-tokens') {
      return {
        ok: false,
        error: 'LLM response truncated (max-tokens)',
        aborted: false,
      }
    }

    if (finishReason.kind !== 'stop') {
      return {
        ok: false,
        error: `LLM stream finished with unexpected reason: ${finishReason.kind}`,
        aborted: false,
      }
    }

    if (text.trim().length === 0) {
      return {
        ok: false,
        error: 'LLM returned empty text',
        aborted: false,
      }
    }

    return { ok: true, text }
  } catch (error) {
    if (composed.isTimeout()) {
      return {
        ok: false,
        error: `LLM request timed out after ${timeoutMs}ms`,
        aborted: true,
      }
    }
    if (composed.isCallerAborted() || effectiveSignal?.aborted || isAbortLikeError(error)) {
      const isTimeoutErr = error && typeof error === 'object' && error.name === 'TimeoutError'
      return {
        ok: false,
        error: formatError(error, isTimeoutErr ? 'LLM request timed out' : 'LLM request aborted'),
        aborted: true,
      }
    }
    return {
      ok: false,
      error: formatError(error, 'LLM request failed'),
      aborted: false,
    }
  } finally {
    composed.cleanup()
  }
}
