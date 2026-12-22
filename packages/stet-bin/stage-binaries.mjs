#!/usr/bin/env node
// Stage compiled Stet binaries (`stet`, `stet-vaultd`, `stet-mcp`) from a Cargo build output
// directory into the matching `@stet/bin-<platform>-<arch>/bin/` package with 0o755 permissions,
// and verify package metadata + binary integrity.

import { createHash } from 'node:crypto'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  realpathSync,
  statSync,
} from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const HERE = dirname(fileURLToPath(import.meta.url))

export const PLATFORM_PACKAGES = Object.freeze({
  'darwin-arm64': Object.freeze({ os: 'darwin', cpu: 'arm64', exe: '' }),
  'darwin-x64': Object.freeze({ os: 'darwin', cpu: 'x64', exe: '' }),
  'linux-x64': Object.freeze({ os: 'linux', cpu: 'x64', exe: '' }),
  'linux-arm64': Object.freeze({ os: 'linux', cpu: 'arm64', exe: '' }),
  'win32-x64': Object.freeze({ os: 'win32', cpu: 'x64', exe: '.exe' }),
})

const RUST_TRIPLE_MAP = Object.freeze({
  'aarch64-apple-darwin': 'darwin-arm64',
  'x86_64-apple-darwin': 'darwin-x64',
  'x86_64-unknown-linux-gnu': 'linux-x64',
  'x86_64-unknown-linux-musl': 'linux-x64',
  'aarch64-unknown-linux-gnu': 'linux-arm64',
  'aarch64-unknown-linux-musl': 'linux-arm64',
  'x86_64-pc-windows-msvc': 'win32-x64',
  'x86_64-pc-windows-gnu': 'win32-x64',
})

export const DEFAULT_BINARY_STEMS = Object.freeze(['stet', 'stet-vaultd', 'stet-mcp'])

export function resolveTargetKey({ target, platform = process.platform, arch = process.arch } = {}) {
  if (typeof target === 'string' && target.trim().length > 0) {
    const key = target.trim()
    if (Object.hasOwn(PLATFORM_PACKAGES, key)) return key
    if (Object.hasOwn(RUST_TRIPLE_MAP, key)) return RUST_TRIPLE_MAP[key]
    throw new Error(`Unsupported platform target: ${key}`)
  }
  const derived = `${platform}-${arch}`
  if (Object.hasOwn(PLATFORM_PACKAGES, derived)) return derived
  throw new Error(`Unsupported host platform/arch: ${derived}`)
}

function sha256File(filePath) {
  return createHash('sha256').update(readFileSync(filePath)).digest('hex')
}

/**
 * Verify a `@stet/bin-<platform>-<arch>` package directory's `package.json`, `index.js`, and
 * staged binaries (when `requireBinaries: true`).
 */
export async function verifyPlatformPackage(pkgDir, { expectedTarget, requireBinaries = true } = {}) {
  const resolvedPkgDir = existsSync(pkgDir) ? realpathSync(resolve(pkgDir)) : resolve(pkgDir)
  const pkgJsonPath = join(resolvedPkgDir, 'package.json')
  if (!existsSync(pkgJsonPath)) {
    throw new Error(`Missing package.json in ${resolvedPkgDir}`)
  }
  const manifest = JSON.parse(readFileSync(pkgJsonPath, 'utf8'))
  const targetKey = expectedTarget ?? String(manifest.name || '').replace(/^@stet\/bin-/, '')
  const spec = PLATFORM_PACKAGES[targetKey]
  if (!spec) {
    throw new Error(`Invalid or unsupported package target "${targetKey}" in ${pkgJsonPath}`)
  }

  const expectedName = `@stet/bin-${targetKey}`
  if (manifest.name !== expectedName) {
    throw new Error(`Expected package name "${expectedName}", got "${manifest.name}"`)
  }
  if (!Array.isArray(manifest.os) || !manifest.os.includes(spec.os)) {
    throw new Error(`${expectedName} must declare os: ["${spec.os}"]`)
  }
  if (!Array.isArray(manifest.cpu) || !manifest.cpu.includes(spec.cpu)) {
    throw new Error(`${expectedName} must declare cpu: ["${spec.cpu}"]`)
  }
  if (!Array.isArray(manifest.files) || !manifest.files.includes('bin') || !manifest.files.includes('index.js')) {
    throw new Error(`${expectedName} must include "bin" and "index.js" in "files"`)
  }

  const indexPath = join(resolvedPkgDir, 'index.js')
  if (!existsSync(indexPath)) {
    throw new Error(`Missing index.js in ${resolvedPkgDir}`)
  }
  const mod = await import(pathToFileURL(indexPath).href)
  if (typeof mod.binaryPath !== 'function') {
    throw new Error(`${indexPath} must export binaryPath()`)
  }
  const binDir = join(resolvedPkgDir, 'bin')
  const defaultResolved = resolve(mod.binaryPath())
  if (!defaultResolved.startsWith(binDir)) {
    throw new Error(`binaryPath() resolved outside ${binDir}: ${defaultResolved}`)
  }
  if (spec.exe && !defaultResolved.endsWith(spec.exe)) {
    throw new Error(`binaryPath() for ${targetKey} must end with "${spec.exe}", got ${defaultResolved}`)
  }

  const binaries = []
  if (existsSync(binDir)) {
    for (const entry of readdirSync(binDir)) {
      if (entry.startsWith('.')) continue
      const fullPath = join(binDir, entry)
      const stat = statSync(fullPath)
      if (!stat.isFile()) continue
      if (stat.size <= 0) {
        throw new Error(`Staged binary is empty: ${fullPath}`)
      }
      if (process.platform !== 'win32' && (stat.mode & 0o111) === 0) {
        throw new Error(`Staged binary is not executable: ${fullPath}`)
      }
      binaries.push({
        name: entry,
        path: fullPath,
        size: stat.size,
        mode: stat.mode & 0o777,
        sha256: sha256File(fullPath),
      })
    }
  }

  if (requireBinaries && binaries.length === 0) {
    throw new Error(`No staged binaries found in ${binDir}`)
  }

  return {
    target: targetKey,
    packageName: expectedName,
    packageDir: resolvedPkgDir,
    binDir,
    binaries,
  }
}

/**
 * Copy compiled Stet binaries from `sourceDir` into `<packagesRoot>/<target>/bin/` with mode 0o755
 * and run `verifyPlatformPackage`.
 */
export async function stagePlatformBinaries({
  sourceDir,
  target,
  platform = process.platform,
  arch = process.arch,
  packagesRoot = HERE,
  binaries = DEFAULT_BINARY_STEMS,
  requireUnified = false,
} = {}) {
  if (typeof sourceDir !== 'string' || sourceDir.trim().length === 0) {
    throw new Error('stagePlatformBinaries requires a sourceDir')
  }
  const resolvedSource = resolve(sourceDir)
  if (!existsSync(resolvedSource)) {
    throw new Error(`Build output directory does not exist: ${resolvedSource}`)
  }

  const targetKey = resolveTargetKey({ target, platform, arch })
  const spec = PLATFORM_PACKAGES[targetKey]
  const pkgDir = join(resolve(packagesRoot), targetKey)
  const binDir = join(pkgDir, 'bin')
  mkdirSync(binDir, { recursive: true })

  const copied = []
  for (const stem of binaries) {
    const fileName = stem.endsWith(spec.exe) && spec.exe ? stem : `${stem}${spec.exe}`
    const srcPath = join(resolvedSource, fileName)
    if (!existsSync(srcPath)) continue
    const destPath = join(binDir, fileName)
    copyFileSync(srcPath, destPath)
    try {
      chmodSync(destPath, 0o755)
    } catch {
      // Filesystems without POSIX mode bits ignore chmod.
    }
    copied.push(fileName)
  }

  if (copied.length === 0) {
    throw new Error(
      `No Stet binaries (${binaries.map((s) => `${s}${spec.exe}`).join(', ')}) found in ${resolvedSource}`,
    )
  }
  const unifiedFile = `stet${spec.exe}`
  if (requireUnified && !copied.includes(unifiedFile)) {
    throw new Error(`Unified binary ${unifiedFile} was not found in ${resolvedSource}`)
  }

  const verified = await verifyPlatformPackage(pkgDir, {
    expectedTarget: targetKey,
    requireBinaries: true,
  })
  return {
    ...verified,
    staged: verified.binaries.filter((entry) => copied.includes(entry.name)),
  }
}

function parseCliArgs(argv) {
  const opts = {
    sourceDir: resolve(HERE, '..', '..', 'target', 'release'),
    target: undefined,
    verifyOnly: false,
    requireUnified: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--source' || arg === '-s') {
      opts.sourceDir = argv[++i]
    } else if (arg === '--target' || arg === '-t') {
      opts.target = argv[++i]
    } else if (arg === '--verify-only') {
      opts.verifyOnly = true
    } else if (arg === '--require-unified') {
      opts.requireUnified = true
    } else if (arg === '--help' || arg === '-h') {
      opts.help = true
    } else {
      throw new Error(`Unknown CLI flag: ${arg}`)
    }
  }
  return opts
}

async function runCli() {
  const opts = parseCliArgs(process.argv.slice(2))
  if (opts.help) {
    console.log(
      'Usage: node stage-binaries.mjs [--source <dir>] [--target <platform-arch|rust-triple>] [--verify-only] [--require-unified]',
    )
    return
  }
  if (opts.verifyOnly) {
    const targets = opts.target ? [resolveTargetKey({ target: opts.target })] : Object.keys(PLATFORM_PACKAGES)
    const results = []
    for (const targetKey of targets) {
      results.push(
        await verifyPlatformPackage(join(HERE, targetKey), {
          expectedTarget: targetKey,
          requireBinaries: false,
        }),
      )
    }
    console.log(JSON.stringify({ ok: true, verified: results }, null, 2))
    return
  }
  const result = await stagePlatformBinaries({
    sourceDir: opts.sourceDir,
    target: opts.target,
    requireUnified: opts.requireUnified,
  })
  console.log(JSON.stringify({ ok: true, ...result }, null, 2))
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  runCli().catch((error) => {
    console.error(`[stage-binaries] ${error.message}`)
    process.exit(1)
  })
}
