// DSH Host half of @stet/dsh-plugin-stet.
//
// No `inject` list: the plugin only needs the optional webServer service, read with ctx.get so a
// profile without the web GUI still loads. The browser half (client.js) talks exclusively to
// POST /api/stet and never receives the vault key.

import { createStetRoute } from './host/route.js'
import { createStetArrowTools } from './host/arrow-tools.js'

export const TASTE_REANALYSIS_INTERVAL_MS = 5 * 60 * 1000
export const TASTE_REANALYSIS_START_DELAY_MS = 1000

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
  const route = createStetRoute({
    webServer,
    config: config ?? {},
    env: process.env,
    profileDir,
  })

  ctx.effect(() => () => route.dispose(), 'stet: HTTP route')

  const tools = ctx.get('tools')
  if (tools !== undefined && tools !== null && typeof tools.register === 'function') {
    for (const tool of createStetArrowTools(route.call)) {
      ctx.effect(() => tools.register(tool), 'stet: tool ' + tool.name)
    }
  }

  ctx.effect(() => {
    const loop = createTasteReanalysisLoop(route.call)
    return () => loop.stop()
  }, 'stet: routine taste reanalysis')
}
