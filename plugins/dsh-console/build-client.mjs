// Rebuild `@stet/dsh-console/client.js` from `src/client.js`.
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { build } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const temp = resolve(here, '.client-build')

await build({
  configFile: resolve(here, 'vite.client.config.mjs'),
  logLevel: 'warn',
})

const built = resolve(temp, 'client.js')
if (!existsSync(built)) throw new Error('vite did not emit .client-build/client.js')
const banner = '/*! @stet/dsh-console browser client — generated from src/client.js by build-client.mjs; do not edit by hand. */\n'
writeFileSync(resolve(here, 'client.js'), banner + readFileSync(built, 'utf8'))
rmSync(temp, { recursive: true, force: true })
console.log('plugins/dsh-console/client.js rebuilt from src/client.js')
