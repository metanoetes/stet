#!/usr/bin/env node
// Staging bundler for `Stet.app` (`apps/desktop/scripts/bundle-desktop.mjs`).
//
// Stages:
//   1. `stet` (or `stet-vaultd`) native binary + Tauri sidecar target-triple copy (`bin/stet-<triple>`)
//   2. `@stet/dsh-plugin-stet` runtime files (`client.js`, `index.js`, `cordis.patch.yml`, `host/*`, `locale/*`)
//   3. `@stet/desktop` supervisor & standalone web shell (`supervisor/*`)
//   4. Optional pinned DSH runtime (`--with-dsh --dsh-dir <path>`), gated on explicit redistribution
//      license confirmation + exact semver version pin (`PROTOCOL.md` §4.3 pre-release gate).
// Emits `dist-bundle/bundle-manifest.json` with SHA-256 checksums, byte sizes, platform/arch, and mode.

import { createHash } from 'node:crypto'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { basename, dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { resolveStetBinary, rustTargetTriple } from '../src/supervisor.mjs'

const __dirname = dirname(fileURLToPath(import.meta.url))
const DESKTOP_ROOT = resolve(__dirname, '..')
const REPO_ROOT = resolve(DESKTOP_ROOT, '..', '..')

function sha256File(filePath) {
  const bytes = readFileSync(filePath)
  return createHash('sha256').update(bytes).digest('hex')
}

function copyTree(srcDir, destDir, filterFn = () => true) {
  if (!existsSync(srcDir)) return
  mkdirSync(destDir, { recursive: true })
  for (const entry of readdirSync(srcDir, { withFileTypes: true })) {
    const srcPath = join(srcDir, entry.name)
    const destPath = join(destDir, entry.name)
    if (!filterFn(srcPath, entry)) continue
    if (entry.isDirectory()) {
      copyTree(srcPath, destPath, filterFn)
    } else if (entry.isFile()) {
      mkdirSync(dirname(destPath), { recursive: true })
      copyFileSync(srcPath, destPath)
      const mode = statSync(srcPath).mode & 0o777
      try {
        chmodSync(destPath, mode)
      } catch {
        // Ignore on filesystems without POSIX modes
      }
    }
  }
}

function collectFilesRecursive(rootDir, currentDir = rootDir, acc = []) {
  if (!existsSync(currentDir)) return acc
  for (const entry of readdirSync(currentDir, { withFileTypes: true })) {
    const full = join(currentDir, entry.name)
    if (entry.isDirectory()) {
      collectFilesRecursive(rootDir, full, acc)
    } else if (entry.isFile()) {
      const rel = relative(rootDir, full).split('\\').join('/')
      if (rel === 'bundle-manifest.json') continue
      const stats = statSync(full)
      acc.push({
        path: rel,
        size: stats.size,
        sha256: sha256File(full),
        executable: Boolean(stats.mode & 0o111),
      })
    }
  }
  return acc
}

function verifyDshLicenseGate({ dshDir, dshVersion, confirmDshLicense, env = process.env }) {
  if (!dshDir || !existsSync(dshDir)) {
    throw Object.assign(
      new Error('--with-dsh requires an existing --dsh-dir <path> containing the pinned DSH bundle.'),
      { code: 'dsh_dir_missing' },
    )
  }

  const confirmed =
    confirmDshLicense === true ||
    env?.STET_CONFIRM_DSH_LICENSE === '1' ||
    env?.STET_CONFIRM_DSH_LICENSE === 'true'

  if (!confirmed) {
    throw Object.assign(
      new Error(
        'DSH redistribution license gate blocked staging: pass --confirm-dsh-license (or STET_CONFIRM_DSH_LICENSE=1) after verifying @deepseek-ai/dsh-* redistribution terms.',
      ),
      { code: 'dsh_license_unconfirmed' },
    )
  }

  // Determine pinned version from explicit option or `<dshDir>/package.json`
  let resolvedVersion = typeof dshVersion === 'string' && dshVersion.trim() ? dshVersion.trim() : null
  const pkgPath = join(dshDir, 'package.json')
  if (!resolvedVersion && existsSync(pkgPath)) {
    try {
      const pkg = JSON.parse(readFileSync(pkgPath, 'utf8'))
      if (typeof pkg.version === 'string' && pkg.version.trim()) {
        resolvedVersion = pkg.version.trim()
      }
    } catch {
      // Ignore malformed JSON
    }
  }

  if (!resolvedVersion || /^[\^~*]/.test(resolvedVersion)) {
    throw Object.assign(
      new Error(
        'DSH bundle requires an exact pinned version (no ^ or ~ ranges) via --dsh-version or dshDir/package.json.',
      ),
      { code: 'dsh_version_unpinned' },
    )
  }

  const licenseCandidates = ['LICENSE', 'LICENSE.md', 'LICENSE.txt']
  const foundLicense = licenseCandidates.find((name) => existsSync(join(dshDir, name))) || null

  return {
    version: resolvedVersion,
    licenseConfirmed: true,
    licenseFile: foundLicense,
  }
}

export function bundleDesktop({
  desktopDir = DESKTOP_ROOT,
  repoRoot = REPO_ROOT,
  outDir = join(desktopDir, 'dist-bundle'),
  pluginDir = join(repoRoot, 'packages', 'dsh-plugin-stet'),
  stetBin,
  allowMissingBin = false,
  withDsh = false,
  dshDir,
  dshVersion,
  confirmDshLicense = false,
  platform = process.platform,
  arch = process.arch,
  env = process.env,
} = {}) {
  const resolvedOut = resolve(outDir)
  const exe = platform === 'win32' ? '.exe' : ''
  const triple = rustTargetTriple(platform, arch)

  // Validate DSH pre-release license gate BEFORE mutating output directory
  let dshMetadata = {
    bundled: false,
    version: null,
    licenseConfirmed: false,
    licenseFile: null,
  }
  if (withDsh) {
    const verified = verifyDshLicenseGate({
      dshDir: dshDir ? resolve(dshDir) : null,
      dshVersion,
      confirmDshLicense,
      env,
    })
    dshMetadata = {
      bundled: true,
      ...verified,
    }
  }

  // Locate native `stet` / `stet-vaultd` binary
  const resolvedBinary = resolveStetBinary({
    stetBin,
    packageDir: desktopDir,
    cwd: repoRoot,
    env,
    platform,
    arch,
  })

  if (!resolvedBinary && !allowMissingBin) {
    throw Object.assign(
      new Error(
        'Native stet/stet-vaultd binary not found. Pass --stet-bin <path> or --allow-missing-bin for JS-only staging.',
      ),
      { code: 'stet_binary_missing' },
    )
  }

  rmSync(resolvedOut, { recursive: true, force: true })
  mkdirSync(resolvedOut, { recursive: true })

  // 1. Stage desktop supervisor & standalone web shell
  const stagedSupervisorDir = join(resolvedOut, 'supervisor')
  mkdirSync(stagedSupervisorDir, { recursive: true })
  copyFileSync(join(desktopDir, 'package.json'), join(stagedSupervisorDir, 'package.json'))
  copyFileSync(
    join(desktopDir, 'tauri.desktop.conf.json'),
    join(stagedSupervisorDir, 'tauri.desktop.conf.json'),
  )
  copyTree(join(desktopDir, 'src'), join(stagedSupervisorDir, 'src'))

  // 2. Stage `@stet/dsh-plugin-stet` runtime artifacts (when present)
  const stagedPluginDir = join(resolvedOut, 'plugin')
  if (pluginDir && existsSync(pluginDir)) {
    mkdirSync(stagedPluginDir, { recursive: true })
    for (const fileName of ['package.json', 'index.js', 'client.js', 'cordis.patch.yml', 'icon.svg']) {
      const src = join(pluginDir, fileName)
      if (existsSync(src)) {
        copyFileSync(src, join(stagedPluginDir, fileName))
      }
    }
    copyTree(join(pluginDir, 'host'), join(stagedPluginDir, 'host'))
    copyTree(join(pluginDir, 'locale'), join(stagedPluginDir, 'locale'))
  }

  // 3. Stage native `stet` binary + Tauri externalBin target-triple sidecar copy
  const stagedBinDir = join(resolvedOut, 'bin')
  mkdirSync(stagedBinDir, { recursive: true })
  let binaryRecord = null
  if (resolvedBinary) {
    const primaryDest = join(stagedBinDir, `${resolvedBinary.kind}${exe}`)
    const sidecarDest = join(stagedBinDir, `stet-${triple}${exe}`)
    copyFileSync(resolvedBinary.path, primaryDest)
    copyFileSync(resolvedBinary.path, sidecarDest)
    try {
      chmodSync(primaryDest, 0o755)
      chmodSync(sidecarDest, 0o755)
    } catch {
      // Best effort
    }
    binaryRecord = {
      sourceName: basename(resolvedBinary.path),
      kind: resolvedBinary.kind,
      stagedPrimary: relative(resolvedOut, primaryDest).split('\\').join('/'),
      stagedSidecar: relative(resolvedOut, sidecarDest).split('\\').join('/'),
      sha256: sha256File(primaryDest),
    }
  }

  // 4. Stage optional pinned DSH bundle
  if (withDsh && dshDir) {
    copyTree(resolve(dshDir), join(resolvedOut, 'dsh'))
  }

  // 5. Compute deterministic file inventory & write `bundle-manifest.json`
  const files = collectFilesRecursive(resolvedOut).sort((a, b) => a.path.localeCompare(b.path))
  const manifest = {
    schema: 'stet.desktop.bundle.v1',
    productName: 'Stet',
    identifier: 'us.chiasm.stet',
    version: '0.1.0',
    generatedAt: new Date().toISOString(),
    platform,
    arch,
    targetTriple: triple,
    defaultRuntimeMode: dshMetadata.bundled ? 'dsh' : 'standalone',
    binary: binaryRecord,
    dsh: dshMetadata,
    fileCount: files.length,
    totalBytes: files.reduce((sum, f) => sum + f.size, 0),
    files,
  }

  const manifestPath = join(resolvedOut, 'bundle-manifest.json')
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8')

  return {
    outDir: resolvedOut,
    manifestPath,
    manifest,
  }
}

export function parseBundleArgs(argv = process.argv.slice(2)) {
  const opts = {
    outDir: undefined,
    stetBin: undefined,
    allowMissingBin: false,
    withDsh: false,
    dshDir: undefined,
    dshVersion: undefined,
    confirmDshLicense: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--allow-missing-bin') opts.allowMissingBin = true
    else if (arg === '--with-dsh') opts.withDsh = true
    else if (arg === '--confirm-dsh-license') opts.confirmDshLicense = true
    else if (arg === '--out-dir' && i + 1 < argv.length) opts.outDir = resolve(argv[++i])
    else if (arg === '--stet-bin' && i + 1 < argv.length) opts.stetBin = resolve(argv[++i])
    else if (arg === '--dsh-dir' && i + 1 < argv.length) opts.dshDir = resolve(argv[++i])
    else if (arg === '--dsh-version' && i + 1 < argv.length) opts.dshVersion = argv[++i]
  }
  return opts
}

const isMain =
  process.argv[1] && resolve(fileURLToPath(import.meta.url)) === resolve(process.argv[1])

if (isMain) {
  try {
    const parsed = parseBundleArgs()
    const result = bundleDesktop(parsed)
    process.stdout.write(
      `Staged Stet.app bundle (${result.manifest.fileCount} files, mode=${result.manifest.defaultRuntimeMode}) -> ${result.manifestPath}\n`,
    )
  } catch (error) {
    process.stderr.write(`[bundle-desktop] error: ${error?.message || String(error)}\n`)
    process.exit(1)
  }
}
