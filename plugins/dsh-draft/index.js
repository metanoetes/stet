/**
 * Host half of `@stet/dsh-draft`.
 *
 * 1. Mounts the vault-independent authenticated Markdown file bridge (`POST /api/stet-essay`)
 *    whenever `webServer` is available.
 * 2. When `@stet/dsh-core` provides Cordis `stetHost`, wires `compositionBridge` into `stetHost`
 *    and registers the foreground `stet_composition` tool + `<stet_composition>` prompt context.
 */

import {
  createCompositionBridge,
  registerCompositionAgentIntegration,
} from './host/composition-tools.js'
import { createEssayFileRoute } from './host/essay-file.js'

export const name = 'stet-draft'

export function apply(ctx, _config = {}) {
  const logger = ctx.logger && typeof ctx.logger.warn === 'function' ? ctx.logger : console

  const mountEssayRoute = (targetCtx, webServer) => {
    const essayRoute = createEssayFileRoute({ webServer, logger })
    const registerEffect = typeof targetCtx?.effect === 'function'
      ? targetCtx.effect.bind(targetCtx)
      : (typeof ctx?.effect === 'function' ? ctx.effect.bind(ctx) : null)
    if (registerEffect) {
      registerEffect(() => () => essayRoute.dispose(), 'stet-draft: /api/stet-essay route')
    }
    return essayRoute
  }

  const mountCompositionIntegration = (targetCtx, stetHost) => {
    if (!stetHost || typeof stetHost.getHostCall !== 'function') return null
    const bridge = createCompositionBridge({
      getHostCall: () => stetHost.getHostCall(),
      logger,
    })
    let detach = null
    if (typeof stetHost.setCompositionBridge === 'function') {
      detach = stetHost.setCompositionBridge(bridge)
    }
    registerCompositionAgentIntegration(targetCtx, bridge)
    const registerEffect = typeof targetCtx?.effect === 'function'
      ? targetCtx.effect.bind(targetCtx)
      : (typeof ctx?.effect === 'function' ? ctx.effect.bind(ctx) : null)
    if (registerEffect && typeof detach === 'function') {
      registerEffect(() => detach, 'stet-draft: attach compositionBridge to stetHost')
    }
    return bridge
  }

  if (typeof ctx.inject === 'function') {
    ctx.inject(['webServer'], (webCtx) => {
      const ws = webCtx.webServer ?? webCtx.get?.('webServer')
      if (!ws) return
      mountEssayRoute(webCtx, ws)
    })
    ctx.inject(['stetHost'], (stetCtx) => {
      const host = stetCtx.stetHost ?? stetCtx.get?.('stetHost')
      if (!host) return
      mountCompositionIntegration(stetCtx, host)
    })
    return
  }

  const ws = ctx.get?.('webServer')
  if (ws) mountEssayRoute(ctx, ws)
  const host = ctx.get?.('stetHost')
  if (host) mountCompositionIntegration(ctx, host)
}
