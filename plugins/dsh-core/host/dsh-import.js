// DSH turn import: `session/event` → one finished turn's visible text → `hostCall('importDshTurn', …)`.
//
// Two halves. The extractors are pure functions over plain Session-shaped objects and event
// envelopes, so tests use fakes. `createDshImportHook` wraps them in the listener DSH calls: the
// `session/event` emitter is fire-and-forget and cannot await us, so the listener only queues work,
// every failure is caught and logged with the store's error code, and imports are serialized per
// session so the store's `next` chain sees a session's turns in order.
//
// This module never imports the DSH runtime. It reads the documented Session surface only (`id`,
// `header`, `inheritedEventCount`, the async `readEvents`) and the event envelope (`type`, `seq`,
// `time`, `data`). The deprecated synchronous `ownEvents` / `snapshotEvents` are not used.
//
// What is imported (v1 decisions):
// - Trigger: `turn/end`, whatever its reason. An aborted or interrupted turn still carries the
//   visible text the user wrote and the model produced; the `turn/end` reason kind is stored as
//   `outcome`. A turn with no human prompt text or no visible assistant text is skipped.
// - Prompt: `user/message` events whose `data.source.kind === 'user'` — the human only. (The
//   event's `data` is the `UserMessage` itself: `{ role, id, content, source }`; unlike
//   `assistant/message`, there is no `message` wrapper.)
//   Injected runtime context, skill content, file notices and other producers carry their own
//   `source.kind` and are excluded. Several human messages in one turn (mid-turn steering) are
//   joined in order with blank lines into the one prompt post.
// - Response: the text blocks of every non-empty `assistant/message` in the turn, across tool-loop
//   steps, in order, joined with blank lines. Reasoning, tool calls, system and developer content
//   stay in DSH. The last message's provider/model is recorded.
// - Sessions: ordinary top-level sessions, `side` conversations and `rewind` children (a human
//   typed their prompts). `subagent` children and any `delegationDepth > 0` are skipped. Forked or
//   resumed sessions read only their own events (from `inheritedEventCount`), so an inherited turn
//   is never re-imported under a child's id.

/** Recorded in `source_meta_json` by the store; bump when extracted text could differ. */
export const DSH_EXTRACTOR_VERSION = 'dsh-turn-v1'

/** Session header origins that are never imported. */
export const SKIPPED_SESSION_ORIGINS = Object.freeze(['subagent'])

/** Backward read window (events) used to locate a turn's `turn/start`; doubles until found. */
export const TURN_SEARCH_WINDOW = 512

/** Config flag on the plugin `config` object that switches the hook off entirely. */
export const DSH_IMPORT_ENABLED_CONFIG_KEY = 'dshImportEnabled'

function safeLog(logger, level, ...args) {
  try {
    logger?.[level]?.(...args)
  } catch {
    // A logger failure must never reject an import chain.
  }
}

function formatError(error, fallback) {
  if (typeof error === 'string' && error.trim()) return error.trim()
  if (error instanceof Error) {
    if (typeof error.message === 'string' && error.message.trim()) return error.message.trim()
    if (typeof error.name === 'string' && error.name.trim()) return error.name.trim()
  }
  if (error && typeof error === 'object') {
    const code = typeof error.code === 'string' ? error.code.trim() : ''
    const message = typeof error.message === 'string' ? error.message.trim() : ''
    if (code && message) return `${code}: ${message}`
    if (message) return message
    if (code) return code
  }
  return fallback
}

function nonNegativeInteger(value) {
  const number = Number(value)
  return Number.isSafeInteger(number) && number >= 0 ? number : null
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

/** The `text` of every `text` block, dropping blocks that carry no visible characters. */
export function textBlocks(content) {
  const blocks = Array.isArray(content) ? content : []
  const out = []
  for (const block of blocks) {
    if (!isPlainObject(block) || block.type !== 'text' || typeof block.text !== 'string') continue
    if (block.text.trim() === '') continue
    out.push(block.text.trim())
  }
  return out
}

/** Join parts with a blank line (paragraph separation); empty parts are dropped. */
export function joinParagraphs(parts) {
  return parts.map((part) => (typeof part === 'string' ? part.trim() : '')).filter((part) => part !== '').join('\n\n')
}

/**
 * Why this session is never imported, or null when it is eligible.
 *
 * `subagent` children (by `header.origin` or any `delegationDepth`) are the model working for the
 * model. Everything else — ordinary sessions, `side` conversations, `rewind` children — has a human
 * author behind its prompts and is imported from its own events only.
 */
export function sessionSkipReason(session) {
  const header = isPlainObject(session) ? session.header : null
  if (!isPlainObject(header)) return null
  if (SKIPPED_SESSION_ORIGINS.includes(header.origin)) return `session origin is '${header.origin}'`
  const depth = Number(header.delegationDepth)
  if (Number.isFinite(depth) && depth > 0) return `delegation depth is ${depth}`
  return null
}

/**
 * Locate the bracket that one `turn/end` event closes inside a log slice.
 *
 * The bracket starts at the last `turn/start` before the end event with the same `data.turn`.
 * Returns `{ start, end, events }` where `events` runs from the start event through the end event
 * inclusive, or null when the slice holds the end event but no matching start (for example when
 * the start lies outside a fork's own range).
 */
export function findTurnBracket(events, turnEnd) {
  if (!isPlainObject(turnEnd) || turnEnd.type !== 'turn/end') return null
  const list = Array.isArray(events) ? events : []
  let end = -1
  for (let index = list.length - 1; index >= 0; index -= 1) {
    const candidate = list[index]
    if (isPlainObject(candidate) && candidate.type === 'turn/end' && candidate.seq === turnEnd.seq) {
      end = index
      break
    }
  }
  if (end < 0) return null
  const turn = turnEnd.data ? turnEnd.data.turn : undefined
  for (let index = end - 1; index >= 0; index -= 1) {
    const event = list[index]
    if (!isPlainObject(event) || event.type !== 'turn/start') continue
    if (!isPlainObject(event.data) || event.data.turn !== turn) continue
    return { start: event, end: list[end], events: list.slice(index, end + 1) }
  }
  return null
}

/**
 * The human prompt of a turn: text from `user/message` events whose source is `kind: 'user'`.
 *
 * A `user/message` event's `data` IS the `UserMessage` (`{ role, id, content, source }`), unlike
 * `assistant/message` whose `data.message` wraps the message.
 *
 * Other producers of user-role messages (injected context, skills, notices) carry their own
 * `source.kind` and are excluded. Every human message's event seq and message id is recorded, in
 * order, even when a message contributes no text (an image-only message is still part of the
 * prompt); only the text is concatenated.
 */
export function extractPrompt(events) {
  const parts = []
  const eventSeqs = []
  const messageIds = []
  for (const event of Array.isArray(events) ? events : []) {
    if (!isPlainObject(event) || event.type !== 'user/message') continue
    const message = isPlainObject(event.data) ? event.data : null
    if (!message) continue
    if (!isPlainObject(message.source) || message.source.kind !== 'user') continue
    eventSeqs.push(event.seq)
    if (typeof message.id === 'string' && message.id !== '') messageIds.push(message.id)
    parts.push(joinParagraphs(textBlocks(message.content)))
  }
  return { text: joinParagraphs(parts), eventSeqs, messageIds }
}

/**
 * The visible response of a turn: text from every non-empty `assistant/message`, across steps, in
 * order. `assistant/attempt`, reasoning, tool calls and system/developer content never contribute.
 * `provider`/`model` come from the last contributing message's source.
 */
export function extractResponse(events) {
  const parts = []
  const eventSeqs = []
  const messageIds = []
  let provider = null
  let model = null
  for (const event of Array.isArray(events) ? events : []) {
    if (!isPlainObject(event) || event.type !== 'assistant/message') continue
    const data = isPlainObject(event.data) ? event.data : null
    const message = data && isPlainObject(data.message) ? data.message : null
    if (!message) continue
    const text = joinParagraphs(textBlocks(message.content))
    if (text === '') continue
    eventSeqs.push(event.seq)
    if (typeof message.id === 'string' && message.id !== '') messageIds.push(message.id)
    const source = isPlainObject(message.source) ? message.source : null
    if (source && typeof source.provider === 'string' && source.provider.trim() !== '') provider = source.provider
    if (source && typeof source.model === 'string' && source.model.trim() !== '') model = source.model
    parts.push(text)
  }
  return { text: joinParagraphs(parts), eventSeqs, messageIds, provider, model }
}

/**
 * Build the `importDshTurn` params for one turn bracket, or `{ skip }` when nothing should be
 * written. `session` supplies `id` and `header`; `parent_session_id` is the header's
 * `parentSession` when present (forks and rewind children; v1 stores it as metadata only).
 */
export function extractTurnImport(session, bracket) {
  if (!isPlainObject(bracket) || !isPlainObject(bracket.start) || !isPlainObject(bracket.end)) {
    return { skip: 'no turn bracket' }
  }
  const sessionId = isPlainObject(session) && typeof session.id === 'string' ? session.id.trim() : ''
  if (sessionId === '') return { skip: 'session has no id' }
  const header = isPlainObject(session) && isPlainObject(session.header) ? session.header : {}
  const prompt = extractPrompt(bracket.events)
  if (prompt.text === '') return { skip: 'the turn has no human prompt text' }
  const response = extractResponse(bracket.events)
  if (response.text === '') return { skip: 'the turn has no visible assistant text' }
  const reason = isPlainObject(bracket.end.data) && isPlainObject(bracket.end.data.reason) ? bracket.end.data.reason : null
  const outcome = reason && typeof reason.kind === 'string' && reason.kind.trim() !== '' ? reason.kind.trim() : null
  if (outcome === null) return { skip: 'turn/end carries no reason kind' }
  const turn = nonNegativeInteger(bracket.end.data.turn)
  if (turn === null) return { skip: 'turn/end carries no non-negative turn number' }
  const startedAt = nonNegativeInteger(bracket.start.time)
  const endedAt = nonNegativeInteger(bracket.end.time)
  if (startedAt === null || endedAt === null) return { skip: 'turn bracket carries no valid timestamps' }
  return {
    params: {
      session_id: sessionId,
      turn,
      prompt_text: prompt.text,
      response_text: response.text,
      started_at_ms: startedAt,
      // The store refuses an end before the start; a clock adjustment between the two appends
      // must not cost the turn.
      ended_at_ms: Math.max(startedAt, endedAt),
      outcome,
      prompt_event_seqs: prompt.eventSeqs,
      response_event_seqs: response.eventSeqs,
      prompt_message_ids: prompt.messageIds,
      response_message_ids: response.messageIds,
      provider: response.provider,
      model: response.model,
      parent_session_id: typeof header.parentSession === 'string' && header.parentSession.trim() !== ''
        ? header.parentSession
        : null,
      extractor_version: DSH_EXTRACTOR_VERSION,
    },
  }
}

/**
 * Read the events of the turn that `turnEnd` closes from `session`, own events only.
 *
 * Resolves to `{ start, end, events }` (see `findTurnBracket`) or `{ skip }`. The read starts at
 * `session.inheritedEventCount`, so a forked or resumed session never re-imports its inherited
 * prefix, and a `turn/start` that only exists in that prefix counts as missing. Reads go backwards
 * in a doubling window (from `TURN_SEARCH_WINDOW`) so a long session is not copied whole for
 * every turn; each window is one `readEvents(from, turnEnd.seq + 1)` call.
 */
export async function readTurnEvents(session, turnEnd, options = {}) {
  if (!isPlainObject(session) || typeof session.readEvents !== 'function') {
    return { skip: 'the session cannot read events' }
  }
  const endSeq = isPlainObject(turnEnd) ? nonNegativeInteger(turnEnd.seq) : null
  if (endSeq === null) return { skip: 'turn/end carries no seq' }
  const inherited = nonNegativeInteger(session.inheritedEventCount) ?? 0
  if (endSeq < inherited) return { skip: `turn/end seq ${endSeq} lies in the inherited prefix` }
  const firstWindow = nonNegativeInteger(options.window) ?? TURN_SEARCH_WINDOW
  let window = Math.max(1, firstWindow)
  for (;;) {
    const from = Math.max(inherited, endSeq + 1 - window)
    let events
    try {
      events = await session.readEvents(from, endSeq + 1)
    } catch (error) {
      return { skip: `readEvents(${from}, ${endSeq + 1}) failed: ${formatError(error, 'unknown error')}` }
    }
    const bracket = findTurnBracket(events, turnEnd)
    if (bracket) return bracket
    if (from <= inherited) {
      return { skip: `no turn/start for turn ${turnEnd.data ? turnEnd.data.turn : '?'} in the session's own events` }
    }
    window *= 2
  }
}

/**
 * The Host-side listener. `hostCall` is the route's Host-only call (`(method, params) => envelope`).
 *
 * `listener(session, event)` is synchronous: on `turn/end` it chains one import onto the
 * session's queue and returns. Imports for one session run strictly one after another (the
 * store links `previous --next--> prompt`, so order matters); different sessions interleave
 * freely. Every outcome is logged, never thrown. `dispose()` stops admissions and waits for the
 * queues to drain, so the sidecar can be shut down afterwards without dropping an import.
 */
export function createDshImportHook({
  hostCall,
  logger = console,
  window,
  onTurnImported,
  compositionBridge = null,
  getCompositionBridge = null,
} = {}) {
  if (typeof hostCall !== 'function') throw new TypeError('createDshImportHook requires a hostCall function')
  const queues = new Map()
  let disposed = false
  const readOptions = window === undefined ? {} : { window }

  async function importTurn(session, event) {
    const sessionId = isPlainObject(session) && typeof session.id === 'string' ? session.id : String(session?.id ?? '')
    const label = `${sessionId || '<no id>'} turn ${event.data ? event.data.turn : '?'}`
    try {
      const skip = sessionSkipReason(session)
      if (skip) {
        safeLog(logger, 'info', `[stet] dsh import: skipping ${label}: ${skip}`)
        return { skipped: skip }
      }
      const read = await readTurnEvents(session, event, readOptions)
      if (read.skip) {
        safeLog(logger, 'info', `[stet] dsh import: skipping ${label}: ${read.skip}`)
        return { skipped: read.skip }
      }
      const extracted = extractTurnImport(session, read)
      if (extracted.skip) {
        safeLog(logger, 'info', `[stet] dsh import: skipping ${label}: ${extracted.skip}`)
        return { skipped: extracted.skip }
      }
      const importParams = { ...extracted.params }
      let drainedEngagedDocIds = []
      const activeCompBridge = typeof getCompositionBridge === 'function' ? getCompositionBridge() : compositionBridge
      if (activeCompBridge && typeof activeCompBridge.drainTurnTouches === 'function') {
        const drained = activeCompBridge.drainTurnTouches({
          sessionId,
          startedAtMs: extracted.params.started_at_ms,
          endedAtMs: extracted.params.ended_at_ms,
        })
        if (Array.isArray(drained?.engaged_refs) && drained.engaged_refs.length > 0) {
          importParams.engaged_refs = drained.engaged_refs
          drainedEngagedDocIds = [...new Set(drained.engaged_refs.map((r) => r.doc_id).filter(Boolean))]
        }
        if (Array.isArray(drained?.tool_events) && drained.tool_events.length > 0) {
          importParams.tool_events = drained.tool_events
        }
      }
      const response = await hostCall('importDshTurn', importParams)
      if (!isPlainObject(response) || response.ok !== true) {
        const error = isPlainObject(response) && isPlainObject(response.error) ? response.error : {}
        const code = typeof error.code === 'string' && error.code !== '' ? error.code : 'invalid_response'
        const message = typeof error.message === 'string' ? error.message : 'the host returned an invalid envelope'
        safeLog(logger, 'warn', `[stet] dsh import of ${label} failed: ${code}: ${message}`)
        return { error: code }
      }
      const value = isPlainObject(response.value) ? response.value : {}
      safeLog(logger, value.already_imported === true ? 'info' : 'debug',
        `[stet] dsh import of ${label}: ${value.already_imported === true ? 'already imported' : 'imported'}`)
      if (
        value.already_imported !== true
        && typeof value.prompt_node_id === 'string'
        && typeof onTurnImported === 'function'
      ) {
        try {
          onTurnImported({
            sessionId,
            turn: extracted.params.turn,
            promptNodeId: value.prompt_node_id,
            responseNodeId: value.response_node_id || null,
            promptText: extracted.params.prompt_text,
            responseText: extracted.params.response_text,
            provider: extracted.params.provider || null,
            model: extracted.params.model || null,
            engagedDocIds: drainedEngagedDocIds,
          })
        } catch (hookErr) {
          safeLog(logger, 'warn', `[stet] onTurnImported hook threw for ${label}:`, hookErr)
        }
      }
      return { value }
    } catch (error) {
      safeLog(logger, 'warn', `[stet] dsh import of ${label} threw:`, error)
      return { error: formatError(error, 'host_error') }
    }
  }

  function listener(session, event) {
    if (disposed || !isPlainObject(event) || event.type !== 'turn/end') return
    const sessionId = String(session?.id ?? '')
    const previous = queues.get(sessionId) ?? Promise.resolve()
    const run = previous.then(() => importTurn(session, event))
    const tail = run.catch(() => {})
    queues.set(sessionId, tail)
    tail.then(() => {
      if (queues.get(sessionId) === tail) queues.delete(sessionId)
    })
  }

  async function dispose() {
    disposed = true
    const pending = Array.from(queues.values())
    queues.clear()
    await Promise.allSettled(pending)
  }

  return {
    listener,
    dispose,
    get pending() {
      return queues.size
    },
  }
}

/**
 * Register the hook on a DSH `ctx`: `ctx.on('session/event', …)` with `{ global: true }` so every
 * session in the process reaches us regardless of context isolation (the plugin is installed at
 * the profile root, so agent-scoped dispatch would otherwise be moot anyway). Returns
 * `{ hook, unregister }`, or null when the context has no `on` (a profile without the session
 * bus) or when `config.dshImportEnabled === false`.
 */
export function registerDshImportHook(ctx, {
  hostCall,
  logger,
  window,
  config,
  onTurnImported,
  compositionBridge = null,
  getCompositionBridge = null,
} = {}) {
  if (!ctx || typeof ctx.on !== 'function') return null
  const settings = isPlainObject(config) ? config : {}
  if (settings[DSH_IMPORT_ENABLED_CONFIG_KEY] === false) return null
  const hook = createDshImportHook({ hostCall, logger, window, onTurnImported, compositionBridge, getCompositionBridge })
  const unregister = ctx.on('session/event', hook.listener, { global: true })
  return {
    hook,
    unregister() {
      const result = typeof unregister === 'function' ? unregister() : undefined
      return hook.dispose().then(() => result)
    },
  }
}
