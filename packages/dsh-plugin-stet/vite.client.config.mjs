// Build config for the installable DSH browser client.
//
// `pnpm --filter @stet/dsh-plugin-stet build:client` (or `node build-client.mjs`) turns src/client.js
// into the committed single-file client.js. The bundle is vendored and offline: CodeMirror,
// Automerge (+ its wasm as inline base64) and the @stet/trace source all live inside it.
// React is not bundled; the generated ModuleLoader factory calls the Host's `require('react')`.
//
// Two things need a build-time shim:
//   * `@stet/trace` is resolved to packages/trace/src directly.
//   * The trace package's browser wasm loader uses a Vite `?url` import and a node:fs fallback. In
//     this single-file bundle we replace only that module: decode the inlined base64 once, on the
//     first composer mount, through the same @automerge/automerge/slim initializeWasm() API.

import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import { defineConfig } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const repo = resolve(here, '../..')
const traceSrc = resolve(repo, 'packages/trace/src')

const TRACE_INIT_ID = '\0stet-trace-browser-init'

function isTraceInit(source, importer) {
  if (!importer) return false
  const from = importer.replace(/\\/g, '/')
  if (!from.endsWith('/packages/trace/src/codemirror.ts')) return false
  return source === './automerge/init' || source === './automerge/init.ts' || source === './automerge/init.js'
}

function traceBrowserInit() {
  return {
    name: 'stet-trace-browser-init',
    enforce: 'pre',
    resolveId(source, importer) {
      if (isTraceInit(source, importer)) return TRACE_INIT_ID
      return null
    },
    load(id) {
      if (id !== TRACE_INIT_ID) return null
      return [
        "import { initializeWasm, isWasmInitialized } from '@automerge/automerge/slim'",
        "import { automergeWasmBase64 } from '@automerge/automerge/automerge.wasm.base64'",
        '',
        'let inflight = null',
        '',
        '/** Idempotent single-flight Automerge WASM boot from the bytes inlined in this bundle. */',
        'export function ensureReady() {',
        '  if (isWasmInitialized()) return Promise.resolve()',
        '  inflight ??= (async () => {',
        '    const binary = atob(automergeWasmBase64)',
        '    const bytes = new Uint8Array(binary.length)',
        '    for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)',
        '    await initializeWasm(bytes)',
        '  })().catch((error) => {',
        '    inflight = null',
        "    throw new Error('Automerge WASM failed to initialise from the inlined client bundle: ' + (error && error.message ? error.message : String(error)), { cause: error })",
        '  })',
        '  return inflight',
        '}',
        '',
      ].join('\n')
    },
  }
}

export default defineConfig({
  root: here,
  logLevel: 'info',
  plugins: [traceBrowserInit()],
  resolve: {
    alias: [
      { find: /^@stet\/trace$/, replacement: resolve(traceSrc, 'index.ts') },
      { find: /^@stet\/trace\/codemirror$/, replacement: resolve(traceSrc, 'codemirror.ts') },
      { find: /^@stet\/trace\/codemirror-trace$/, replacement: resolve(traceSrc, 'codemirror-trace.ts') },
      { find: /^@stet\/trace\/stet-codemirror-trace$/, replacement: resolve(traceSrc, 'stet-codemirror-trace.ts') },
      { find: /^@stet\/trace\/trace$/, replacement: resolve(traceSrc, 'trace.ts') },
      { find: /^@stet\/trace\/types$/, replacement: resolve(traceSrc, 'types.ts') },
    ],
  },
  define: {
    'process.env.NODE_ENV': JSON.stringify('production'),
  },
  build: {
    target: 'es2022',
    outDir: resolve(here, '.client-build'),
    emptyOutDir: true,
    minify: true,
    sourcemap: false,
    lib: {
      entry: resolve(here, 'src/client.js'),
      formats: ['iife'],
      name: 'StetClientBundle',
      fileName: () => 'client.js',
    },
  },
})
