// DSH Host half of @stet/dsh-plugin-stet.
//
// No `inject` list: the plugin only needs the optional webServer service, read with ctx.get so a
// profile without the web GUI still loads. The browser half (client.js) talks exclusively to
// POST /api/stet and never receives the vault key.
//
// The DSH turn import (`host/dsh-import.js`) listens to `session/event` and, on `turn/end`, hands the
// turn's visible text to the Host-only `importDshTurn` RPC through `route.hostCall`. It is wired only
// when the context has an event bus and `config.dshImportEnabled !== false`.

import { createStetRoute } from './host/route.js'
import { createStetArrowTools, createStetReadTools } from './host/arrow-tools.js'
import { STALL_RECHECK_MS, createActiveOrchestrator } from './host/active-orchestrator.js'
import { createLineageOrchestrator } from './host/lineage-orchestrator.js'
import { registerDshImportHook } from './host/dsh-import.js'

export const TASTE_REANALYSIS_INTERVAL_MS = 5 * 60 * 1000
export const TASTE_REANALYSIS_START_DELAY_MS = 1000

/** Map a successful browser route call to active-mode orchestration. */
export function createActiveModeAfterCall(getOrchestrator, getLineageOrchestrator) {
  return (method, params, value) => {
    const orchestrator = typeof getOrchestrator === 'function' ? getOrchestrator() : null
    const lineage = typeof getLineageOrchestrator === 'function' ? getLineageOrchestrator() : null
    if (!orchestrator && !lineage) return
    if (method === 'ingestPulse' && Array.isArray(value?.burst_ids) && value.burst_ids.length > 0) {
      if (orchestrator) orchestrator.enqueueBursts(params?.post_id, value.burst_ids)
      if (lineage) lineage.enqueueBursts(params?.post_id, value.burst_ids)
    } else if (method === 'updatePost' && typeof params?.post_id === 'string') {
      if (orchestrator) orchestrator.cancelPost(params.post_id, 'user_edited')
      if (lineage) lineage.cancelPost(params.post_id)
    }
  }
}

/**
 * Drive the sidecar's policy-gated `reanalyzeTaste` method from the Host event loop.
 *
 * The first call is shortly after startup, then every five minutes. `run` suppresses overlap so a
 * slow full-corpus pass is never stacked, and the daemon timers are unref'd so they don't keep a
 * CLI process alive. The returned `stop` clears both timers and is installed as a DSH effect.
 */
export function createTasteReanalysisLoop(call, options = {}) {
  if (typeof call !== 'function') throw new TypeError('createTasteReanalysisLoop requires a call function')
  const intervalMs = Number.isFinite(options.intervalMs) && options.intervalMs > 0
    ? options.intervalMs
    : TASTE_REANALYSIS_INTERVAL_MS
  const startDelayMs = Number.isFinite(options.startDelayMs) && options.startDelayMs >= 0
    ? options.startDelayMs
    : TASTE_REANALYSIS_START_DELAY_MS
  let stopped = false
  let inFlight = false
  const run = () => {
    if (stopped || inFlight) return false
    inFlight = true
    Promise.resolve()
      .then(() => call('reanalyzeTaste', {}))
      .catch(() => {})
      .finally(() => { inFlight = false })
    return true
  }
  const initial = setTimeout(run, startDelayMs)
  const interval = setInterval(run, intervalMs)
  if (typeof initial.unref === 'function') initial.unref()
  if (typeof interval.unref === 'function') interval.unref()
  return {
    run,
    stop() {
      if (stopped) return
      stopped = true
      clearTimeout(initial)
      clearInterval(interval)
    },
  }
}

export function apply(ctx, config = {}) {
  const webServer = ctx.get('webServer')
  if (webServer === undefined || webServer === null) return

  const profile = ctx.get('profileContext')
  const profileDir = typeof profile?.dir === 'string' && profile.dir.length > 0 ? profile.dir : undefined
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console
  let orchestrator = null
  let lineageOrchestrator = null
  const route = createStetRoute({
    webServer,
    config: config ?? {},
    env: process.env,
    profileDir,
    onAfterCall: createActiveModeAfterCall(() => orchestrator, () => lineageOrchestrator),
  })
  orchestrator = createActiveOrchestrator({
    hostCall: route.hostCall,
    llm: ctx.get('llm'),
    agentDefaultModel: ctx.get('agentDefaultModel'),
    config: config ?? {},
    stallRecheckMs: STALL_RECHECK_MS,
  })
  lineageOrchestrator = createLineageOrchestrator({
    hostCall: route.hostCall,
    llm: ctx.get('llm'),
    agentDefaultModel: ctx.get('agentDefaultModel'),
    config: config ?? {},
  })

  // The DSH turn import. Registered before the route effect so that effect can drain its
  // per-session queues before the sidecar is shut down.
  const dshImport = registerDshImportHook(ctx, { hostCall: route.hostCall, logger, config: config ?? {} })

  ctx.effect(() => () => {
    const stopped = Promise.allSettled([
      orchestrator ? orchestrator.dispose() : Promise.resolve(),
      lineageOrchestrator ? lineageOrchestrator.dispose() : Promise.resolve(),
      dshImport ? dshImport.unregister() : Promise.resolve(),
    ])
    return stopped.finally(() => route.dispose())
  }, 'stet: HTTP route')

  const tools = ctx.get('tools')
  if (tools !== undefined && tools !== null && typeof tools.register === 'function') {
    const arrowTools = [
      ...createStetArrowTools(route.call),
      ...createStetReadTools(route.call),
    ]
    for (const tool of arrowTools) {
      ctx.effect(() => tools.register(tool), 'stet: tool ' + tool.name)
    }
  }

  ctx.effect(() => {
    const loop = createTasteReanalysisLoop(route.call)
    return () => loop.stop()
  }, 'stet: routine taste reanalysis')
}
