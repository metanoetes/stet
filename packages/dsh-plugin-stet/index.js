// DSH Host half of @stet/dsh-plugin-stet.
//
// No `inject` list: the plugin only needs the optional webServer service, read with ctx.get so a
// profile without the web GUI still loads. The browser half (client.js) talks exclusively to
// POST /api/stet and never receives the vault key.

import { createStetRoute } from './host/route.js'
import { createStetArrowTools } from './host/arrow-tools.js'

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
}
