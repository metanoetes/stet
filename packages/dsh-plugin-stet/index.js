// DSH Host half of @stet/dsh-plugin-stet.
//
// No `inject` list: the plugin only needs the optional webServer service, read with ctx.get so a
// profile without the web GUI still loads. The browser half (client.js) talks exclusively to the
// authenticated Host routes and never receives the vault key.
//
// Two modes, chosen by `config.v8Field` (the `cordis.patch.yml` default is `true`):
//
// - **v8 mode** (`v8Field: true`): `/api/stet-v8` fronts the one v8 `stet-vaultd` daemon and is
//   the single live vault. The legacy v7 sidecar is never started: a v8 open migrates the file
//   7 → 8 in place, after which the v7 store refuses it (`SchemaVersion`), so the v7 route,
//   orchestrators, DSH turn import, taste loop and v7 arrow/read tools are simply not created.
// - **v7 mode** (anything else): the legacy `/api/stet` route and its v7 sidecar, unchanged.
//
// The DSH turn import (`host/dsh-import.js`) listens to `session/event` and, on `turn/end`, hands
// the turn's visible text to the Host-only `importDshTurn` / `import_dsh_turn` RPC through
// `route.hostCall` (or `v8Route.hostCall`), when the context has an event bus and
// `config.dshImportEnabled !== false`.

import { createStetRoute } from './host/route.js'
import { callActiveModel, resolveRoleRoute } from './host/active-llm.js'
import { createCjkRoute } from './host/cjk-route.js'
import { createStetArrowTools, createStetReadTools } from './host/arrow-tools.js'
import { STALL_RECHECK_MS, createActiveOrchestrator } from './host/active-orchestrator.js'
import { createLineageOrchestrator } from './host/lineage-orchestrator.js'
import { registerDshImportHook } from './host/dsh-import.js'
import { createEssayFileRoute } from './host/essay-file.js'
import { createStetV8Route } from './host/v8-route.js'
import {
  createCompositionBridge,
  registerCompositionAgentIntegration,
} from './host/composition-tools.js'
import {
  createV8OntologyCompiler,
} from './host/v8-ontology.js'
import { createV8SemanticEmbedder } from './host/v8-embedder.js'

export const TASTE_REANALYSIS_INTERVAL_MS = 5 * 60 * 1000
export const TASTE_REANALYSIS_START_DELAY_MS = 1000

/** True when the plugin must run its v8 head (the v8 daemon as the single live vault). */
export function isV8Mode(config) {
  return config?.v8Field === true
}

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
      .then(async () => {
        await call('reanalyzeTaste', {})
        if (options.enableOntologySleep === true) {
          await call('align_memes', {}).catch(() => {})
        }
      })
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

function mountWebServerRoutes(
  ctx,
  webServer,
  config = {},
  compositionBridge = null,
  ontologyCompiler = null,
  onV8Route = null,
  getModelRouting = null,
  onModelRoutingChanged = null,
) {
  const profile = ctx.get?.('profileContext')
  const profileDir = typeof profile?.dir === 'string' && profile.dir.length > 0 ? profile.dir : undefined
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console
  const v8Mode = isV8Mode(config)
  let route = null
  let v8Route = null
  let orchestrator = null
  let lineageOrchestrator = null
  let dshImport = null
  let v8TasteLoop = null

  if (v8Mode) {
    // The v8 daemon is the single live vault on `settings.vaultPath`. Nothing below may open the
    // same file with the v7 store, so the v7 route (and everything that calls it) is not created.
    orchestrator = createActiveOrchestrator({
      hostCall: (method, params) => (v8Route
        ? v8Route.hostCall(method, params)
        : Promise.resolve({ ok: false, error: { code: 'vault_unavailable', message: 'v8 route not ready' } })),
      llm: ctx.get?.('llm'),
      agentDefaultModel: ctx.get?.('agentDefaultModel'),
      config: config ?? {},
      resolveRoute: ({ llm, agentDefaultModel, config: activeCfg, stage }) => resolveRoleRoute({
        llm,
        agentDefaultModel,
        config: activeCfg,
        modelRouting: typeof getModelRouting === 'function' ? getModelRouting() : null,
        role: stage === 'gate' ? 'gate' : 'draft',
      }),
      logger,
      stallRecheckMs: STALL_RECHECK_MS,
    })
    const ensureV8TasteLoop = () => {
      if (v8TasteLoop || !v8Route) return
      v8TasteLoop = createTasteReanalysisLoop((method, params) => v8Route.hostCall(method, params))
    }
    v8Route = createStetV8Route({
      webServer,
      config: config ?? {},
      env: process.env,
      profileDir,
      logger,
      compositionBridge,
      ontologyCompiler,
      activeOrchestrator: orchestrator,
      onVaultActivity: ensureV8TasteLoop,
      onModelRoutingChanged,
    })
    if (typeof onV8Route === 'function') onV8Route(v8Route)
    dshImport = registerDshImportHook(ctx, {
      hostCall: v8Route.hostCall,
      logger,
      config: config ?? {},
      compositionBridge,
      onTurnImported: (turnInfo) => {
        ensureV8TasteLoop()
        if (ontologyCompiler) void ontologyCompiler.enqueueTurn(turnInfo)
      },
    })
  } else {
    route = createStetRoute({
      webServer,
      config: config ?? {},
      env: process.env,
      profileDir,
      onAfterCall: createActiveModeAfterCall(() => orchestrator, () => lineageOrchestrator),
    })
    orchestrator = createActiveOrchestrator({
      hostCall: route.hostCall,
      llm: ctx.get?.('llm'),
      agentDefaultModel: ctx.get?.('agentDefaultModel'),
      config: config ?? {},
      stallRecheckMs: STALL_RECHECK_MS,
    })
    lineageOrchestrator = createLineageOrchestrator({
      hostCall: route.hostCall,
      llm: ctx.get?.('llm'),
      agentDefaultModel: ctx.get?.('agentDefaultModel'),
      config: config ?? {},
    })

    // The DSH turn import. Registered before the route effect so that effect can drain its
    // per-session queues before the sidecar is shut down.
    dshImport = registerDshImportHook(ctx, { hostCall: route.hostCall, logger, config: config ?? {} })
  }

  // Essay mode's authenticated Markdown file bridge (`/api/stet-essay`), disposed with the plugin.
  // It is vault-independent, so it rides along in both modes.
  const essayRoute = createEssayFileRoute({ webServer, logger })

  // Local offline CJK lexicon & optional Tier 3 compile-slot fallback (`/api/stet-cjk`).
  const cjkRoute = createCjkRoute({
    webServer,
    logger,
    resolveCompileRoute: () => resolveRoleRoute({
      llm: ctx.get?.('llm'),
      agentDefaultModel: ctx.get?.('agentDefaultModel'),
      config: config ?? {},
      modelRouting: typeof getModelRouting === 'function' ? getModelRouting() : null,
      role: 'compile',
    }),
    callModel: ({ route: modelRoute, prompt, maxTokens, timeoutMs }) => callActiveModel({
      llm: ctx.get?.('llm'),
      route: modelRoute,
      prompt,
      maxTokens,
      timeoutMs,
    }),
  })

  ctx.effect(() => () => {
    if (typeof onV8Route === 'function') onV8Route(null)
    if (v8TasteLoop) {
      v8TasteLoop.stop()
      v8TasteLoop = null
    }
    const stopped = Promise.allSettled([
      orchestrator ? orchestrator.dispose() : Promise.resolve(),
      lineageOrchestrator ? lineageOrchestrator.dispose() : Promise.resolve(),
      ontologyCompiler ? ontologyCompiler.dispose() : Promise.resolve(),
      dshImport ? dshImport.unregister() : Promise.resolve(),
    ])
    return stopped
      .finally(() => Promise.allSettled(
        [route ? route.dispose() : null, essayRoute.dispose(), cjkRoute.dispose(), v8Route ? v8Route.dispose() : null]
          .filter((disposal) => typeof disposal?.then === 'function'),
      ).then(() => {}))
  }, 'stet: HTTP route')

  const tools = ctx.get?.('tools')
  if (route && tools !== undefined && tools !== null && typeof tools.register === 'function') {
    const arrowTools = [
      ...createStetArrowTools(route.call),
      ...createStetReadTools(route.call),
    ]
    for (const tool of arrowTools) {
      ctx.effect(() => tools.register(tool), 'stet: tool ' + tool.name)
    }
  }

  if (route) {
    ctx.effect(() => {
      const loop = createTasteReanalysisLoop(route.call)
      return () => loop.stop()
    }, 'stet: routine taste reanalysis')
  }
}

export function apply(ctx, config = {}) {
  // In real Cordis (`dsh --profile web`), `@deepseek-ai/dsh-host-webserver` provides `webServer`
  // asynchronously once the HTTP listener binds. Using `ctx.inject(['webServer'], ...)` ensures
  // `/api/stet-v8` and `/api/stet-essay` mount whenever `webServer` becomes ready (while remaining
  // a harmless no-op in headless/TUI profiles that never provide `webServer`).
  if (typeof ctx.inject === 'function') {
    const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console
    let liveV8Route = null
    let liveModelRouting = null
    const updateModelRouting = (next) => {
      if (next && typeof next === 'object') {
        liveModelRouting = next
      }
    }
    const v8 = isV8Mode(config)
    const compositionBridge = v8
      ? createCompositionBridge({
          getHostCall: () => liveV8Route?.hostCall ?? null,
          logger,
        })
      : null
    const semanticEmbedder = v8
      ? createV8SemanticEmbedder({
          getHostCall: () => liveV8Route?.hostCall ?? null,
          config,
          logger,
        })
      : null
    const ontologyCompiler = v8 && config?.ontologyEnabled !== false
      ? createV8OntologyCompiler({
          getHostCall: () => liveV8Route?.hostCall ?? null,
          getLlm: () => ctx.get?.('llm') ?? null,
          getAgentDefaultModel: () => ctx.get?.('agentDefaultModel') ?? null,
          getModelRouting: () => liveModelRouting,
          config,
          logger,
          semanticEmbedder,
        })
      : null
    if (compositionBridge) {
      registerCompositionAgentIntegration(ctx, compositionBridge, ontologyCompiler)
    }

    ctx.inject(['webServer'], (webCtx) => {
      const ws = webCtx.webServer ?? webCtx.get?.('webServer')
      if (ws === undefined || ws === null) return
      mountWebServerRoutes(
        webCtx,
        ws,
        config,
        compositionBridge,
        ontologyCompiler,
        (nextRoute) => {
          liveV8Route = nextRoute
          if (nextRoute?.hostCall) {
            void nextRoute.hostCall('get_model_routing', {}).then((res) => {
              if (res?.ok && res.value) updateModelRouting(res.value)
            }).catch(() => {})
          }
          semanticEmbedder?.scheduleBackfill?.(500)
        },
        () => liveModelRouting,
        updateModelRouting,
      )
    })
    return
  }

  const webServer = ctx.get('webServer')
  if (webServer === undefined || webServer === null) return
  mountWebServerRoutes(ctx, webServer, config)
}
