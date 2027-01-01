/**
 * Host-only core plugin for Stet (`@stet/dsh-core`).
 *
 * Owns the single `stet-vaultd` daemon + `/api/stet-v8` authenticated HTTP route, passive DSH
 * turn capture (`host/dsh-import.js`), `<stet_collisions>` & `stet_field` agent memory tools
 * (`host/v8-ontology.js`), background semantic embedding (`host/v8-embedder.js`), and Active Mode
 * G1-G4 orchestration (`host/active-orchestrator.js`).
 *
 * Provides Cordis service `stetHost` so sibling plugins (`@stet/dsh-draft`, `@stet/dsh-cjk`,
 * `@stet/dsh-focus-monitor`) compose cleanly without ever opening SQLCipher or duplicating daemons.
 */

import { callActiveModel, resolveRoleRoute } from './host/active-llm.js'
import { STALL_RECHECK_MS, createActiveOrchestrator } from './host/active-orchestrator.js'
import { registerDshImportHook } from './host/dsh-import.js'
import { createV8SemanticEmbedder } from './host/v8-embedder.js'
import {
  createV8OntologyCompiler,
  registerOntologyAgentIntegration,
} from './host/v8-ontology.js'
import { createStetV8Route } from './host/v8-route.js'

export const name = 'stet-core'

export const TASTE_REANALYSIS_INTERVAL_MS = 5 * 60 * 1000
export const TASTE_REANALYSIS_START_DELAY_MS = 1000

/** True when the plugin runs its v8 head (always true unless explicitly disabled). */
export function isV8Mode(config) {
  return config?.v8Field !== false
}

/**
 * Drive policy-gated `reanalyzeTaste` from the Host event loop with overlap suppression.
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

function mountCoreWebRoutes(
  ctx,
  webServer,
  config = {},
  {
    getCompositionBridge,
    ontologyCompiler,
    onV8Route,
    getModelRouting,
    onModelRoutingChanged,
  },
) {
  const profile = ctx.get?.('profileContext')
  const profileDir = typeof profile?.dir === 'string' && profile.dir.length > 0 ? profile.dir : undefined
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console
  let v8Route = null
  let v8TasteLoop = null

  const orchestrator = createActiveOrchestrator({
    hostCall: (method, params) => (v8Route
      ? v8Route.hostCall(method, params)
      : Promise.resolve({ ok: false, error: { code: 'vault_unavailable', message: 'v8 route not ready' } })),
    llm: ctx.get?.('llm'),
    agentDefaultModel: ctx.get?.('agentDefaultModel'),
    config: config ?? {},
    includeModel: isV8Mode(config),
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
    getCompositionBridge,
    ontologyCompiler,
    activeOrchestrator: orchestrator,
    getLlm: () => ctx.get?.('llm') ?? null,
    getAgentDefaultModel: () => ctx.get?.('agentDefaultModel') ?? null,
    onVaultActivity: ensureV8TasteLoop,
    onModelRoutingChanged,
  })
  if (typeof onV8Route === 'function') onV8Route(v8Route)

  const dshImport = registerDshImportHook(ctx, {
    hostCall: v8Route.hostCall,
    logger,
    config: config ?? {},
    getCompositionBridge,
    onTurnImported: (turnInfo) => {
      ensureV8TasteLoop()
      if (ontologyCompiler) void ontologyCompiler.enqueueTurn(turnInfo)
    },
  })

  const disposeAll = () => {
    if (typeof onV8Route === 'function') onV8Route(null)
    if (v8TasteLoop) {
      v8TasteLoop.stop()
      v8TasteLoop = null
    }
    return Promise.allSettled([
      orchestrator.dispose(),
      ontologyCompiler ? ontologyCompiler.dispose() : Promise.resolve(),
      dshImport ? dshImport.unregister() : Promise.resolve(),
    ]).finally(() => (v8Route ? v8Route.dispose() : Promise.resolve()).then(() => {}))
  }

  if (typeof ctx.effect === 'function') {
    ctx.effect(() => disposeAll, 'stet-core: /api/stet-v8 route')
  }
  return { v8Route, dispose: disposeAll }
}

export function apply(ctx, config = {}) {
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console
  let liveV8Route = null
  let liveModelRouting = null
  let liveCompositionBridge = null

  const updateModelRouting = (next) => {
    if (next && typeof next === 'object') {
      liveModelRouting = next
    }
  }

  const getHostCall = () => liveV8Route?.hostCall ?? null
  const getCompositionBridge = () => liveCompositionBridge

  const semanticEmbedder = createV8SemanticEmbedder({
    getHostCall,
    config,
    logger,
  })

  const ontologyCompiler = config?.ontologyEnabled !== false
    ? createV8OntologyCompiler({
        getHostCall,
        getLlm: () => ctx.get?.('llm') ?? null,
        getAgentDefaultModel: () => ctx.get?.('agentDefaultModel') ?? null,
        getModelRouting: () => liveModelRouting,
        config,
        logger,
        semanticEmbedder,
      })
    : null

  const stetHostService = Object.freeze({
    getHostCall,
    hostCall: (method, params) => {
      const fn = liveV8Route?.hostCall
      if (typeof fn !== 'function') {
        return Promise.resolve({
          ok: false,
          error: { code: 'vault_unavailable', message: 'stet-core daemon route is not ready yet.' },
        })
      }
      return fn(method, params)
    },
    getSocketPath: () => liveV8Route?.settings?.ipcSocket ?? null,
    getVaultSettings: () => liveV8Route?.settings ?? null,
    getModelRouting: () => liveModelRouting,
    resolveCompileRoute: () => resolveRoleRoute({
      llm: ctx.get?.('llm'),
      agentDefaultModel: ctx.get?.('agentDefaultModel'),
      config: config ?? {},
      modelRouting: liveModelRouting,
      role: 'compile',
    }),
    callModel: ({ route: modelRoute, prompt, maxTokens, timeoutMs }) => callActiveModel({
      llm: ctx.get?.('llm'),
      route: modelRoute,
      prompt,
      maxTokens,
      timeoutMs,
    }),
    getOntologyCompiler: () => ontologyCompiler,
    getCompositionBridge,
    setCompositionBridge(bridge) {
      liveCompositionBridge = bridge ?? null
      return () => {
        if (liveCompositionBridge === bridge) liveCompositionBridge = null
      }
    },
  })

  if (typeof ctx.provide === 'function') {
    ctx.provide('stetHost', stetHostService)
  }

  if (ontologyCompiler) {
    registerOntologyAgentIntegration(ctx, {
      ontologyCompiler,
      getHostCall,
      getActiveDocId: () => liveCompositionBridge?.activeDocId ?? null,
    })
  }

  const onV8Route = (nextRoute) => {
    liveV8Route = nextRoute
    if (nextRoute?.hostCall) {
      void nextRoute.hostCall('get_model_routing', {}).then((res) => {
        if (res?.ok && res.value) updateModelRouting(res.value)
      }).catch(() => {})
    }
    semanticEmbedder?.scheduleBackfill?.(500)
  }

  if (typeof ctx.inject === 'function') {
    ctx.inject(['webServer'], (webCtx) => {
      const ws = webCtx.webServer ?? webCtx.get?.('webServer')
      if (ws === undefined || ws === null) return
      mountCoreWebRoutes(webCtx, ws, config, {
        getCompositionBridge,
        ontologyCompiler,
        onV8Route,
        getModelRouting: () => liveModelRouting,
        onModelRoutingChanged: updateModelRouting,
      })
    })
    return
  }

  const webServer = ctx.get?.('webServer')
  if (webServer !== undefined && webServer !== null) {
    mountCoreWebRoutes(ctx, webServer, config, {
      getCompositionBridge,
      ontologyCompiler,
      onV8Route,
      getModelRouting: () => liveModelRouting,
      onModelRoutingChanged: updateModelRouting,
    })
  }
}
