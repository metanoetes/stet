#!/usr/bin/env node
/**
 * Shared browser bundle builder for Vite-compiled DSH plugins (`dsh-draft`, `dsh-console`, `dsh-cjk`).
 *
 * Usage:
 *   node scripts/build-plugin-client.mjs dsh-draft
 *   node scripts/build-plugin-client.mjs --all
 */
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { build } from 'vite'

const __dirname = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = resolve(__dirname, '..')

const PLUGINS = {
  'dsh-draft': {
    packageName: '@stet/dsh-draft',
    configFile: 'vite.client.config.mjs',
  },
  'dsh-console': {
    packageName: '@stet/dsh-console',
    configFile: 'vite.client.config.mjs',
  },
  'dsh-cjk': {
    packageName: '@stet/dsh-cjk',
    iifeName: 'StetCjkClientBundle',
  },
}

async function buildPlugin(slug) {
  const spec = PLUGINS[slug]
  if (!spec) {
    throw new Error(`Unknown browser client plugin "${slug}". Expected one of: ${Object.keys(PLUGINS).join(', ')}`)
  }
  const pluginDir = resolve(REPO_ROOT, 'plugins', slug)
  const temp = resolve(pluginDir, '.client-build')

  if (spec.configFile) {
    await build({
      configFile: resolve(pluginDir, spec.configFile),
      logLevel: 'warn',
    })
  } else {
    await build({
      configFile: false,
      root: pluginDir,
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
          entry: resolve(pluginDir, 'src/client.js'),
          formats: ['iife'],
          name: spec.iifeName,
          fileName: () => 'client.js',
        },
      },
    })
  }

  const built = resolve(temp, 'client.js')
  if (!existsSync(built)) {
    throw new Error(`vite did not emit plugins/${slug}/.client-build/client.js`)
  }
  const banner = `/*! ${spec.packageName} browser client — generated from src/client.js by scripts/build-plugin-client.mjs; do not edit by hand. */\n`
  writeFileSync(resolve(pluginDir, 'client.js'), banner + readFileSync(built, 'utf8'))
  rmSync(temp, { recursive: true, force: true })
  console.log(`plugins/${slug}/client.js rebuilt from src/client.js`)
}

const args = process.argv.slice(2)
const targets = args.length === 0 || args.includes('--all') ? Object.keys(PLUGINS) : args
for (const slug of targets) {
  await buildPlugin(slug)
}
