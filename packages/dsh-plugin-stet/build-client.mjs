// Rebuild the installable DSH client bundle: src/client.js (+ the WP1 pulse/CM6/Automerge stack and
// the inlined Automerge wasm) -> the single committed file client.js beside package.json.
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import { build } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const temp = resolve(here, '.client-build')

const result = await build({
  configFile: resolve(here, 'vite.client.config.mjs'),
  logLevel: 'warn',
})
void result

const built = resolve(temp, 'client.js')
if (!existsSync(built)) throw new Error('vite did not emit .client-build/client.js')
const banner = '/*! @stet/dsh-plugin-stet browser client — generated from src/client.js by build-client.mjs; do not edit by hand. */\n'
writeFileSync(resolve(here, 'client.js'), banner + readFileSync(built, 'utf8'))
rmSync(temp, { recursive: true, force: true })
console.log('client.js rebuilt from src/client.js')
