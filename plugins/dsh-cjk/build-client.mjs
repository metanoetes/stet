// Build `@stet/dsh-cjk`'s standalone browser bundle (`src/client.js` -> `client.js`, zero React/CM6/WASM).
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { build } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const temp = resolve(here, '.client-build')

await build({
  configFile: false,
  root: here,
  logLevel: 'warn',
  define: {
    'process.env.NODE_ENV': JSON.stringify('production'),
  },
  build: {
    target: 'es2022',
    outDir: temp,
    emptyOutDir: true,
    minify: true,
    sourcemap: false,
    lib: {
      entry: resolve(here, 'src/client.js'),
      formats: ['iife'],
      name: 'StetCjkClientBundle',
      fileName: () => 'client.js',
    },
  },
})

const built = resolve(temp, 'client.js')
if (!existsSync(built)) throw new Error('vite did not emit .client-build/client.js')
const banner = '/*! @stet/dsh-cjk browser client — generated from src/client.js by build-client.mjs; do not edit by hand. */\n'
writeFileSync(resolve(here, 'client.js'), banner + readFileSync(built, 'utf8'))
rmSync(temp, { recursive: true, force: true })
console.log('plugins/dsh-cjk/client.js rebuilt from src/client.js')
