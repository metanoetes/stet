// Vite build config for `@stet/dsh-console/client.js` (pure React + SVG; zero CM6/Automerge).
import { fileURLToPath } from 'node:url'
import { dirname, resolve } from 'node:path'
import { defineConfig } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const repo = resolve(here, '../..')
const uiSharedSrc = resolve(repo, 'packages/ui-shared/src')

export default defineConfig({
  root: here,
  logLevel: 'info',
  resolve: {
    alias: [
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
      name: 'StetConsoleClientBundle',
      fileName: () => 'client.js',
    },
  },
})
