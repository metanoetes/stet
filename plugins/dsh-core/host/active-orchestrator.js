// Host-side Active Mode orchestrator for Stet.
//
// Coordinates sidecar-owned active phase RPCs (`activePrepare`, `activeAdvanceGate`,
// `activeCommitDraft`, `activeAbort`) with DSH's `llm` service via `./active-llm.js`.
// Zero runtime dependencies; fail-closed and single-flight per post; never retries.

import { callActiveModel, resolveActiveRoute } from './active-llm.js'

export const DEFAULT_GATE_TIMEOUT_MS = 15_000
export const DEFAULT_DRAFT_TIMEOUT_MS = 30_000
export const DEFAULT_GATE_MAX_TOKENS = 800
export const DEFAULT_DRAFT_MAX_TOKENS = 1200
export const STALL_RECHECK_MS = 20_000

const MAX_TARGET_TEXT_CHARS = 8_000
const MAX_FIELD_CHARS = 1_000
const MAX_ID_CHARS = 128
const MAX_EVIDENCE_IDS = 64

export const RECIPE_INSTRUCTIONS = Object.freeze({
  undo_fork:
    'An earlier abandoned phrasing exists for this node alongside later edits. Propose one inline_edit card restoring or merging that abandoned phrasing only if it genuinely improves the current text; return NO_OP if the cut was deliberate or no useful wording remains.',
  cut_check:
    'A large deletion occurred with no replacement text. Propose one comment card noting what the cut removed that a reader may still need; return NO_OP if the cut looks like deliberate tightening or has already been restored.',
  loop_breaker:
    'This node has been repeatedly rewritten without settling. Propose one alternative phrasing or structure (comment or inline_edit) that names the loop and breaks out of it; return NO_OP if the edits are already converging.',
  voice_drift:
    'Recent edits show a possible tone or voice shift away from the author profile. Propose one comment card naming the drift with one brief quoted example; return NO_OP if the shift looks intentional or lacks clear evidence.',
  stall_bridge:
    'The writer paused after closing a burst on this node. Propose one brief bridge sentence or transition into the next thought (comment or inline_edit); return NO_OP if no bridge is warranted.',
})

const FALLBACK_RECIPE_INSTRUCTION =
  'Evaluate whether a narrow, margin-only suggestion clearly helps this node; return NO_OP whenever evidence is weak or uncertain.'

const SECTION_5_SCHEMA_INSTRUCTIONS = [
  'You are Stet Active Mode, a margin-only writing assistant. Never rewrite the post automatically; default to NO_OP when uncertain or when evidence is weak.',
  'Output MUST be a single valid raw JSON object matching the exact Section 5 schema below. Raw JSON only: no prose, no explanations outside JSON, and no markdown code fences.',
  'Allowed shapes (no unknown fields at any level):',
  '1) {"action":"NO_OP","reason":"<one concise sentence>"}',
  '2) {"action":"CARD","card":{"kind":"comment"|"inline_edit","target_node_id":"<exact target node_id>","body":"<at most 2 sentences>","diff":{"from":"<exact current target_text>","to":"<proposed text>"},"rationale":"<one line>","evidence":{"lineage_ids":["<allowed lineage_id>"],"burst_ids":[<allowed burst_id>]}}}',
  'Strict rules:',
  '- card.target_node_id must equal the exact target node_id provided.',
  '- card.body must be non-empty and contain at most 2 sentences.',
  '- card.rationale must be non-empty.',
  '- For kind "comment", omit the "diff" key completely (do not set "diff": null).',
  '- For kind "inline_edit", include "diff" where "diff.from" matches the current target text character-for-character, "diff.to" differs from "diff.from", and "diff.to" contains no blank lines.',
  '- card.evidence.lineage_ids and card.evidence.burst_ids must only contain IDs from the allowed evidence lists (use [] when none apply).',
].join('\n')

function safeLog(logger, level, ...args) {
  try {
    logger?.[level]?.(...args)
  } catch {
    // Ignore logger failures so background orchestration never rejects.
  }
}

function formatError(error, fallback) {
  if (typeof error === 'string') {
    const trimmed = error.trim()
    if (trimmed.length > 0) return trimmed
  }
  if (error instanceof Error) {
    const message = typeof error.message === 'string' ? error.message.trim() : ''
    if (message.length > 0) return message
    if (typeof error.name === 'string' && error.name.trim().length > 0) return error.name.trim()
  }
  if (error && typeof error === 'object') {
    const code = typeof error.code === 'string' ? error.code.trim() : ''
    const message = typeof error.message === 'string' ? error.message.trim() : ''
    if (code.length > 0 && message.length > 0) return `${code}: ${message}`
    if (message.length > 0) return message
    if (code.length > 0) return code
  }
  return fallback
}

function boundString(value, maxChars) {
  if (typeof value !== 'string') return ''
  if (value.length <= maxChars) return value
  return value.slice(0, maxChars)
}

function boundIdString(value) {
  if (typeof value !== 'string') return ''
  const trimmed = value.trim()
  if (trimmed.length === 0) return ''
  return trimmed.slice(0, MAX_ID_CHARS)
}

function sanitizeLineageIds(ids) {
  if (!Array.isArray(ids)) return []
  const out = []
  const seen = new Set()
  for (const item of ids) {
    const id = boundIdString(item)
    if (id.length === 0 || seen.has(id)) continue
    seen.add(id)
    out.push(id)
    if (out.length >= MAX_EVIDENCE_IDS) break
  }
  return out
}

function sanitizeBurstIds(ids) {
  if (!Array.isArray(ids)) return []
  const out = []
  const seen = new Set()
  for (const item of ids) {
    if (typeof item !== 'number' || !Number.isSafeInteger(item) || seen.has(item)) continue
    seen.add(item)
    out.push(item)
    if (out.length >= MAX_EVIDENCE_IDS) break
  }
  return out
}

function sanitizeDpoHints(hints) {
  if (!Array.isArray(hints)) return []
  const out = []
  for (const item of hints) {
    if (!item || typeof item !== 'object') continue
    const rejected = boundString(item.rejected_text, 400).trim()
    const preferred = boundString(item.preferred_text, 400).trim()
    if (!rejected || !preferred) continue
    out.push({
      signal_source: boundIdString(item.signal_source) || 'ai_rejection',
      prompt_context: boundString(item.prompt_context, 400).trim(),
      rejected_text: rejected,
      preferred_text: preferred,
    })
    if (out.length >= 4) break
  }
  return out
}

// Explicit allowlist of ActiveClaim fields so no extra/vault_only data can ever enter a prompt.
function sanitizeClaim(claim) {
  const src = claim && typeof claim === 'object' ? claim : {}
  const commentOnly = src.comment_only === true || (
    Array.isArray(src.allowed_card_kinds) &&
    src.allowed_card_kinds.length === 1 &&
    src.allowed_card_kinds[0] === 'comment'
  )
  return {
    node_id: boundIdString(src.node_id),
    burst_id: typeof src.burst_id === 'number' && Number.isSafeInteger(src.burst_id) ? src.burst_id : null,
    tx_id: typeof src.tx_id === 'number' && Number.isSafeInteger(src.tx_id) ? src.tx_id : null,
    recipe: boundIdString(src.recipe),
    profile: boundIdString(src.profile),
    target_text: boundString(src.target_text, MAX_TARGET_TEXT_CHARS),
    allowed_lineage_ids: sanitizeLineageIds(src.allowed_lineage_ids),
    allowed_burst_ids: sanitizeBurstIds(src.allowed_burst_ids),
    comment_only: commentOnly,
    dpo_hints: sanitizeDpoHints(src.dpo_hints),
  }
}

// Explicit allowlist of validated Section 5 CardDraft fields for the draft prompt.
function sanitizeGateCard(gateCard) {
  const src = gateCard && typeof gateCard === 'object' ? gateCard : {}
  const kind = src.kind === 'inline_edit' ? 'inline_edit' : 'comment'
  const evidence = src.evidence && typeof src.evidence === 'object' ? src.evidence : {}
  const sanitized = {
    kind,
    target_node_id: boundIdString(src.target_node_id),
    body: boundString(src.body, MAX_FIELD_CHARS),
    rationale: boundString(src.rationale, MAX_FIELD_CHARS),
    evidence: {
      lineage_ids: sanitizeLineageIds(evidence.lineage_ids),
      burst_ids: sanitizeBurstIds(evidence.burst_ids),
    },
  }
  if (kind === 'inline_edit' && src.diff && typeof src.diff === 'object') {
    sanitized.diff = {
      from: boundString(src.diff.from, MAX_TARGET_TEXT_CHARS),
      to: boundString(src.diff.to, MAX_TARGET_TEXT_CHARS),
    }
  }
  return sanitized
}

function recipeInstructionFor(recipe) {
  return Object.prototype.hasOwnProperty.call(RECIPE_INSTRUCTIONS, recipe)
    ? RECIPE_INSTRUCTIONS[recipe]
    : FALLBACK_RECIPE_INSTRUCTION
}

function buildClaimContextLines(safeClaim) {
  const lines = [
    `Recipe: ${safeClaim.recipe || 'unknown'}`,
    `Recipe instruction: ${recipeInstructionFor(safeClaim.recipe)}`,
    `Profile: ${safeClaim.profile || 'unknown'}`,
    `Target node_id: ${safeClaim.node_id}`,
  ]
  if (safeClaim.burst_id !== null) {
    lines.push(`Burst id: ${safeClaim.burst_id}`)
  }
  if (safeClaim.tx_id !== null) {
    lines.push(`Transaction id: ${safeClaim.tx_id}`)
  }
  if (safeClaim.comment_only) {
    lines.push(
      'Model policy restriction: ONLY card.kind "comment" is permitted for this model (omit "diff"; never return "inline_edit").',
    )
  }
  if (safeClaim.dpo_hints.length > 0) {
    lines.push(
      'Prior human rejections/rewrites of this model (do not repeat rejected patterns):',
      ...safeClaim.dpo_hints.map((hint, index) => `DPO_${index + 1}: ${JSON.stringify(hint)}`),
    )
  }
  lines.push(
    `Allowed evidence.lineage_ids: ${JSON.stringify(safeClaim.allowed_lineage_ids)}`,
    `Allowed evidence.burst_ids: ${JSON.stringify(safeClaim.allowed_burst_ids)}`,
    'Exact current target text (must be diff.from verbatim for inline_edit):',
    '<<<TARGET_TEXT',
    safeClaim.target_text,
    'TARGET_TEXT>>>',
  )
  return lines
}

/**
 * Build the deterministic, bounded prompt for the cheap Active Mode gate stage.
 * Only reads allowlisted claim fields so private/vault_only data cannot leak.
 */
export function buildGatePrompt(claim) {
  const safeClaim = sanitizeClaim(claim)
  const user = [
    'Stage: gate (decide whether this trigger clearly warrants a margin card; return NO_OP if uncertain).',
    ...buildClaimContextLines(safeClaim),
    'Return raw JSON only, with no prose and no markdown code fence.',
  ].join('\n')

  return {
    system: SECTION_5_SCHEMA_INSTRUCTIONS,
    user,
  }
}

/**
 * Build the deterministic, bounded prompt for the Active Mode draft stage.
 * Includes the sanitized validated gate card JSON and only allowlisted claim fields.
 */
export function buildDraftPrompt(claim, gateCard) {
  const safeClaim = sanitizeClaim(claim)
  const safeGateCard = sanitizeGateCard(gateCard)
  const user = [
    'Stage: draft (refine the validated gate card into a concise, accurate final margin card, or return NO_OP if it does not clearly help).',
    ...buildClaimContextLines(safeClaim),
    'Validated gate card JSON:',
    '<<<GATE_CARD_JSON',
    JSON.stringify(safeGateCard),
    'GATE_CARD_JSON>>>',
    'Return raw JSON only, with no prose and no markdown code fence.',
  ].join('\n')

  return {
    system: SECTION_5_SCHEMA_INSTRUCTIONS,
    user,
  }
}

function isUsableRoute(route) {
  if (!route || typeof route !== 'object') return false
  return (
    typeof route.provider === 'string' &&
    route.provider.trim().length > 0 &&
    typeof route.model === 'string' &&
    route.model.trim().length > 0
  )
}

function positiveFinite(value, fallback) {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : fallback
}

function positiveSafeInt(value, fallback) {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : fallback
}

/**
 * Create a single-flight-per-post Active Mode orchestrator.
 *
 * Drives `activePrepare -> gate model -> activeAdvanceGate -> draft model -> activeCommitDraft`
 * with unconditional idempotent `activeAbort` cleanup, zero retries, and no unhandled rejections.
 */
export function createActiveOrchestrator({
  hostCall,
  llm,
  agentDefaultModel,
  config = {},
  includeModel,
  logger = console,
  callModel = callActiveModel,
  resolveRoute = resolveActiveRoute,
  gateTimeoutMs = DEFAULT_GATE_TIMEOUT_MS,
  draftTimeoutMs = DEFAULT_DRAFT_TIMEOUT_MS,
  gateMaxTokens = DEFAULT_GATE_MAX_TOKENS,
  draftMaxTokens = DEFAULT_DRAFT_MAX_TOKENS,
  stallRecheckMs = 0,
} = {}) {
  if (typeof hostCall !== 'function') {
    throw new TypeError('createActiveOrchestrator requires a hostCall function')
  }

  const effectiveIncludeModel = includeModel === undefined
    ? config?.v8Field === true
    : Boolean(includeModel)
  const effectiveGateTimeoutMs = positiveFinite(gateTimeoutMs, DEFAULT_GATE_TIMEOUT_MS)
  const effectiveDraftTimeoutMs = positiveFinite(draftTimeoutMs, DEFAULT_DRAFT_TIMEOUT_MS)
  const effectiveGateMaxTokens = positiveSafeInt(gateMaxTokens, DEFAULT_GATE_MAX_TOKENS)
  const effectiveDraftMaxTokens = positiveSafeInt(draftMaxTokens, DEFAULT_DRAFT_MAX_TOKENS)
  const effectiveStallRecheckMs = positiveFinite(stallRecheckMs, 0)

  /** @type {Map<string, { controller: AbortController, promise: Promise<void> }>} */
  const inFlight = new Map()
  /** @type {Set<{ controller: AbortController, promise: Promise<void> }>} */
  const pendingEntries = new Set()
  /** @type {Map<string, ReturnType<typeof setTimeout>>} */
  const stallTimers = new Map()
  let disposed = false

  async function safeHostCall(method, params) {
    try {
      const response = await hostCall(method, params)
      if (response && typeof response === 'object' && response.ok === true) {
        return { ok: true, value: response.value }
      }
      const error = response && typeof response === 'object' ? response.error : undefined
      safeLog(logger, 'warn', `[stet] active ${method} failed:`, error ?? response)
      return {
        ok: false,
        error: error ?? { code: 'invalid_response', message: `${method} returned an invalid envelope` },
      }
    } catch (error) {
      safeLog(logger, 'warn', `[stet] active ${method} threw:`, error)
      return {
        ok: false,
        error: { code: 'host_error', message: formatError(error, `${method} threw`) },
      }
    }
  }

  async function safeInvokeModel(options) {
    try {
      const result = await callModel(options)
      if (result && typeof result === 'object' && result.ok === true && typeof result.text === 'string') {
        return { ok: true, text: result.text }
      }
      const error = result && typeof result === 'object' ? result.error : undefined
      const aborted = Boolean(result && typeof result === 'object' && result.aborted)
      return {
        ok: false,
        error: formatError(error, 'model call failed'),
        aborted,
      }
    } catch (error) {
      safeLog(logger, 'warn', '[stet] active model call threw:', error)
      return {
        ok: false,
        error: formatError(error, 'model call threw'),
        aborted: Boolean(options?.signal?.aborted),
      }
    }
  }

  async function runClaim(postId, claimToken, claim, gateRoute, draftRoute, signal) {
    try {
      if (disposed || signal.aborted) return

      const gatePrompt = buildGatePrompt(claim)
      const gateResult = await safeInvokeModel({
        llm,
        route: gateRoute,
        prompt: gatePrompt,
        maxTokens: effectiveGateMaxTokens,
        timeoutMs: effectiveGateTimeoutMs,
        signal,
      })
      if (disposed || signal.aborted) return

      const gateParams = gateResult.ok
        ? { claim_token: claimToken, post_id: postId, raw_reply: gateResult.text }
        : { claim_token: claimToken, post_id: postId, transport_error: gateResult.error }

      const advance = await safeHostCall('activeAdvanceGate', gateParams)
      if (disposed || signal.aborted) return
      if (!advance.ok || !advance.value || advance.value.proceed !== true) return

      const draftPrompt = buildDraftPrompt(claim, advance.value.gate_card)
      const draftResult = await safeInvokeModel({
        llm,
        route: draftRoute,
        prompt: draftPrompt,
        maxTokens: effectiveDraftMaxTokens,
        timeoutMs: effectiveDraftTimeoutMs,
        signal,
      })
      if (disposed || signal.aborted) return

      const draftModel = effectiveIncludeModel &&
        typeof draftRoute?.model === 'string' &&
        draftRoute.model.trim().length > 0
        ? draftRoute.model.trim()
        : undefined
      const draftParams = draftResult.ok
        ? { claim_token: claimToken, post_id: postId, raw_reply: draftResult.text }
        : { claim_token: claimToken, post_id: postId, transport_error: draftResult.error }
      if (draftModel) {
        draftParams.model = draftModel
      }

      await safeHostCall('activeCommitDraft', draftParams)
    } finally {
      await safeHostCall('activeAbort', { claim_token: claimToken, post_id: postId })
    }
  }

  async function runBursts(postId, burstIds, gateRoute, draftRoute, signal) {
    const draftModel = effectiveIncludeModel &&
      typeof draftRoute?.model === 'string' &&
      draftRoute.model.trim().length > 0
      ? draftRoute.model.trim()
      : undefined
    for (const burstId of burstIds) {
      if (disposed || signal.aborted) return

      const prepareParams = {
        post_id: postId,
        burst_id: burstId,
      }
      if (draftModel) {
        prepareParams.model = draftModel
      }
      const prepared = await safeHostCall('activePrepare', prepareParams)
      if (disposed || signal.aborted) {
        if (
          prepared.ok &&
          prepared.value &&
          prepared.value.claimed === true &&
          typeof prepared.value.claim_token === 'string' &&
          prepared.value.claim_token.length > 0
        ) {
          await safeHostCall('activeAbort', {
            claim_token: prepared.value.claim_token,
            post_id: postId,
          })
        }
        return
      }
      if (!prepared.ok) return

      const value = prepared.value
      if (!value || value.claimed !== true) continue

      const claimToken = value.claim_token
      const claim = value.claim
      if (typeof claimToken !== 'string' || claimToken.length === 0) {
        safeLog(logger, 'warn', '[stet] activePrepare claimed without a valid claim_token')
        return
      }
      if (!claim || typeof claim !== 'object') {
        safeLog(logger, 'warn', '[stet] activePrepare claimed without a valid claim object')
        await safeHostCall('activeAbort', { claim_token: claimToken, post_id: postId })
        return
      }

      await runClaim(postId, claimToken, claim, gateRoute, draftRoute, signal)
      // Run at most one claim per enqueue; never continue to further bursts.
      return
    }
  }

  function clearStallTimer(postId) {
    const timer = stallTimers.get(postId)
    if (timer === undefined) return
    clearTimeout(timer)
    stallTimers.delete(postId)
  }

  function scheduleStallRecheck(postId, burstIds) {
    clearStallTimer(postId)
    if (disposed || effectiveStallRecheckMs <= 0) return
    const timer = setTimeout(() => {
      if (stallTimers.get(postId) === timer) stallTimers.delete(postId)
      if (!disposed) startBursts(postId, burstIds, false)
    }, effectiveStallRecheckMs)
    if (typeof timer.unref === 'function') timer.unref()
    stallTimers.set(postId, timer)
  }

  function startBursts(postId, burstIds, armStallRecheck) {
    if (disposed) return false
    if (typeof postId !== 'string' || postId.trim().length === 0) return false
    if (!Array.isArray(burstIds) || burstIds.length === 0) return false
    if (inFlight.has(postId)) return false

    const validBursts = sanitizeBurstIds(burstIds)
    if (validBursts.length === 0) return false

    let gateRoute = null
    let draftRoute = null
    try {
      gateRoute = resolveRoute({ llm, agentDefaultModel, config, stage: 'gate' })
      draftRoute = resolveRoute({ llm, agentDefaultModel, config, stage: 'draft' })
    } catch (error) {
      safeLog(logger, 'warn', '[stet] failed to resolve active routes:', error)
      return false
    }
    if (!isUsableRoute(gateRoute) || !isUsableRoute(draftRoute)) {
      return false
    }

    clearStallTimer(postId)
    const controller = new AbortController()
    const entry = { controller, promise: null }
    inFlight.set(postId, entry)
    pendingEntries.add(entry)

    entry.promise = (async () => {
      try {
        await runBursts(postId, validBursts, gateRoute, draftRoute, controller.signal)
      } catch (error) {
        safeLog(logger, 'warn', '[stet] active orchestrator run failed:', error)
      } finally {
        if (inFlight.get(postId) === entry) {
          inFlight.delete(postId)
        }
        pendingEntries.delete(entry)
        if (armStallRecheck && !controller.signal.aborted) scheduleStallRecheck(postId, validBursts)
      }
    })()

    return true
  }

  function enqueueBursts(postId, burstIds) {
    return startBursts(postId, burstIds, true)
  }

  function cancelPost(postId, reason = 'user_edited') {
    if (typeof postId !== 'string' || postId.length === 0) return false
    clearStallTimer(postId)
    const entry = inFlight.get(postId)
    if (!entry || entry.controller.signal.aborted) return false
    entry.controller.abort(reason)
    return true
  }

  function drain() {
    if (pendingEntries.size === 0) return Promise.resolve()
    const promises = Array.from(pendingEntries, (entry) => entry.promise)
    return Promise.allSettled(promises).then(() => undefined)
  }

  function dispose() {
    disposed = true
    for (const timer of stallTimers.values()) clearTimeout(timer)
    stallTimers.clear()
    for (const entry of inFlight.values()) {
      if (!entry.controller.signal.aborted) {
        entry.controller.abort('disposed')
      }
    }
    return drain()
  }

  return {
    enqueueBursts,
    cancelPost,
    dispose,
    drain,
    get activeCount() {
      return inFlight.size
    },
    get disposed() {
      return disposed
    },
  }
}
