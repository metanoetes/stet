/**
 * Host half of `@stet/dsh-brand`.
 * 1. Rewrites served `index.html` via `webServer.tapIndex()` before first paint.
 * 2. Serves anonymous SVG, PNG, and ICO Cool S favicons across both cache-busted paths and
 *    DSH's default `/favicon.ico`, `/favicon.svg`, `/favicon-dark.svg`, and `/apple-touch-icon.png`.
 */

import {
  BRAND_NAME,
  STET_FAVICON_DARK_SVG,
  STET_FAVICON_LIGHT_SVG,
  renderCoolSIco,
  renderCoolSPng,
  transformBrandHtml,
} from './brand-core.js'

export const name = 'stet-brand'

function sendStaticAsset(res, contentType, body) {
  const buf = Buffer.isBuffer(body) ? body : Buffer.from(body, 'utf8')
  res.writeHead(200, {
    'Content-Type': contentType,
    'Content-Length': String(buf.length),
    'Cache-Control': 'no-cache, max-age=0',
  })
  res.end(buf)
}

export function apply(ctx, config = {}) {
  const brandName = typeof config?.brandName === 'string' && config.brandName.trim()
    ? config.brandName.trim()
    : BRAND_NAME

  if (typeof ctx.inject !== 'function') return
  ctx.inject(['webServer'], (webCtx) => {
    const ws = webCtx.webServer ?? webCtx.get?.('webServer')
    if (!ws) return

    const registerEffect = typeof webCtx.effect === 'function'
      ? webCtx.effect.bind(webCtx)
      : (fn) => fn()

    if (typeof ws.tapIndex === 'function') {
      registerEffect(() => ws.tapIndex((html) => transformBrandHtml(html, brandName)), 'stet-brand: tapIndex')
    }

    if (typeof ws.register === 'function') {
      const png64 = renderCoolSPng(64)
      const ico32 = renderCoolSIco()
      const routes = [
        ['/stet-favicon-dark.svg', 'image/svg+xml; charset=utf-8', STET_FAVICON_DARK_SVG],
        ['/stet-favicon-light.svg', 'image/svg+xml; charset=utf-8', STET_FAVICON_LIGHT_SVG],
        ['/stet-favicon.png', 'image/png', png64],
        ['/favicon.ico', 'image/x-icon', ico32],
        ['/favicon.svg', 'image/svg+xml; charset=utf-8', STET_FAVICON_DARK_SVG],
        ['/favicon-dark.svg', 'image/svg+xml; charset=utf-8', STET_FAVICON_DARK_SVG],
        ['/apple-touch-icon.png', 'image/png', png64],
      ]
      for (const [path, contentType, payload] of routes) {
        registerEffect(() => {
          try {
            return ws.register({
              kind: 'exact',
              path,
              auth: 'anonymous',
              handler: (_req, res) => {
                sendStaticAsset(res, contentType, payload)
              },
            })
          } catch {
            return () => {}
          }
        }, `stet-brand: favicon ${path}`)
      }
    }
  })
}
