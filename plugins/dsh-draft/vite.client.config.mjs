// Vite build config for `@stet/dsh-draft/client.js` (CM6 + Automerge 3.5.0 WASM + @stet/trace).
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import { defineConfig } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const repo = resolve(here, '../..')
const traceSrc = resolve(repo, 'packages/trace/src')
const uiSharedSrc = resolve(repo, 'packages/ui-shared/src')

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
      { find: /^@stet\/ui-shared\/(.+)$/, replacement: resolve(uiSharedSrc, '$1.js') },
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
      name: 'StetDraftClientBundle',
      fileName: () => 'client.js',
    },
  },
})
