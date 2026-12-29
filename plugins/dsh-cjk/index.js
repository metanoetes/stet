/**
 * Host half of `@stet/dsh-cjk`.
 *
 * Mounts authenticated `POST /api/stet-cjk` for offline CJK phrase segmentation, tone-marked
 * pinyin, classical overrides, personal overrides, and optional Tier 3 LLM gloss fallback.
 *
 * 100% standalone: works in any DSH profile without Stet installed. When `@stet/dsh-core` is
 * installed and provides Cordis `stetHost`, Tier 3 LLM gloss fallback automatically routes
 * through Stet's dedicated `compile` model slot (never hijacking foreground chat).
 */

import { createCjkRoute } from './host/cjk-route.js'

export const name = 'stet-cjk'

export function apply(ctx, config = {}) {
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console

  const mountRoute = (targetCtx, webServer) => {
    const getStetHost = () => targetCtx?.get?.('stetHost') ?? ctx?.get?.('stetHost') ?? null

    const cjkRoute = createCjkRoute({
      webServer,
      logger,
      lexiconPath: typeof config?.lexiconPath === 'string' ? config.lexiconPath : null,
      userDataDir: typeof config?.userDataDir === 'string' ? config.userDataDir : null,
      resolveCompileRoute: () => {
        const stetHost = getStetHost()
        if (stetHost && typeof stetHost.resolveCompileRoute === 'function') {
          return stetHost.resolveCompileRoute()
        }
        return null
      },
      callModel: async (req) => {
        const stetHost = getStetHost()
        if (stetHost && typeof stetHost.callModel === 'function') {
          return stetHost.callModel(req)
        }
        return null
      },
    })

    if (typeof targetCtx?.effect === 'function') {
      targetCtx.effect(() => () => cjkRoute.dispose(), 'stet-cjk: /api/stet-cjk route')
    } else if (typeof ctx?.effect === 'function') {
      ctx.effect(() => () => cjkRoute.dispose(), 'stet-cjk: /api/stet-cjk route')
    }
    return cjkRoute
  }

  if (typeof ctx.inject === 'function') {
    ctx.inject(['webServer'], (webCtx) => {
      const ws = webCtx.webServer ?? webCtx.get?.('webServer')
      if (!ws) return
      mountRoute(webCtx, ws)
    })
    return
  }

  const ws = ctx.get?.('webServer')
  if (!ws) return
  mountRoute(ctx, ws)
}
