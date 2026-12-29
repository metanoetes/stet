#!/usr/bin/env node
/**
 * One-command clone-and-run bootstrap for Stet's DSH daily driver.
 *
 * Usage:
 *   node scripts/setup.mjs [options]
 *
 * Options:
 *   --profile <name>      Profile preset under profiles/ (default: stet; also stet-minimal)
 *   --target-name <name>  Profile directory name under $DSH_HOME/profiles/ (defaults to --profile)
 *   --dsh-home <path>     Override $DSH_HOME (default: ~/.dsh)
 *   --vault <path>        Override vault.db path (auto-detects ~/.stet/vault.db or existing DSH vault)
 *   --with-cjk            Include @stet/dsh-cjk when available (default: true)
 *   --no-cjk              Exclude @stet/dsh-cjk from the profile
 *   --no-brand            Exclude @stet/dsh-brand (keep stock DSH look)
 *   --no-focus            Exclude @stet/dsh-focus-monitor
 *   --skip-rust           Skip building/installing the `stet` Rust binary
 *   --rebuild-rust        Force `cargo build --release -p stet-cli` even if ~/.stet/bin/stet exists
 *   --skip-client         Skip rebuilding browser client.js bundles
 *   --dry-run             Print planned actions without writing files or running builds
 *   -h, --help            Show help
 */

import { execFileSync, spawnSync } from 'node:child_process'
import {
  chmodSync,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs'
import { homedir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const __dirname = dirname(fileURLToPath(import.meta.url))
export const REPO_ROOT = resolve(__dirname, '..')

export function parseArgs(argv) {
  const opts = {
    profile: 'stet',
    targetName: null,
    dshHome: null,
    vault: null,
    withCjk: true,
    withBrand: true,
    withFocus: true,
    skipRust: false,
    rebuildRust: false,
    skipClient: false,
    dryRun: false,
    help: false,
  }
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i]
    if (arg === '--profile' && i + 1 < argv.length) opts.profile = argv[++i]
    else if (arg === '--target-name' && i + 1 < argv.length) opts.targetName = argv[++i]
    else if (arg === '--dsh-home' && i + 1 < argv.length) opts.dshHome = argv[++i]
    else if (arg === '--vault' && i + 1 < argv.length) opts.vault = argv[++i]
    else if (arg === '--with-cjk') opts.withCjk = true
    else if (arg === '--no-cjk') opts.withCjk = false
    else if (arg === '--no-brand') opts.withBrand = false
    else if (arg === '--no-focus') opts.withFocus = false
    else if (arg === '--skip-rust') opts.skipRust = true
    else if (arg === '--rebuild-rust') opts.rebuildRust = true
    else if (arg === '--skip-client') opts.skipClient = true
    else if (arg === '--dry-run') opts.dryRun = true
    else if (arg === '-h' || arg === '--help') opts.help = true
    else throw new Error(`Unknown argument: ${arg}`)
  }
  return opts
}

export function resolvePluginDir(repoRoot, slug) {
  const pluginCandidate = join(repoRoot, 'plugins', slug)
  if (existsSync(join(pluginCandidate, 'package.json'))) return pluginCandidate
  const pkgCandidate = join(repoRoot, 'packages', slug)
  if (existsSync(join(pkgCandidate, 'package.json'))) return pkgCandidate
  throw new Error(`Could not locate workspace plugin "${slug}" under plugins/ or packages/`)
}

export function resolveDefaultVaultPaths({ vaultOverride, home = homedir(), env = process.env } = {}) {
  const explicit = vaultOverride || env.STET_VAULT_DB
  let dbPath
  if (explicit) {
    const resolved = resolve(explicit)
    dbPath = resolved.endsWith('.db') ? resolved : join(resolved, 'vault.db')
  } else {
    const standalone = join(home, '.stet', 'vault.db')
    const legacyDshWeb = join(home, '.dsh', 'profiles', 'web', 'stet', 'vault.db')
    if (existsSync(standalone)) dbPath = standalone
    else if (existsSync(legacyDshWeb)) dbPath = legacyDshWeb
    else dbPath = standalone
  }
  const baseDir = dirname(dbPath)
  return {
    dbPath,
    keyPath: env.STET_VAULT_KEY_FILE || join(baseDir, 'vault.key'),
    socketPath: env.STET_IPC_SOCKET || join(baseDir, 'vault.sock'),
  }
}

export function buildProfilePackageJson({
  repoRoot = REPO_ROOT,
  profilePreset,
  targetName,
  withCjk = true,
  withBrand = true,
  withFocus = true,
}) {
  const requestedSlugs = [...(profilePreset.stetPlugins || [])]
  for (const optSlug of profilePreset.optionalPlugins || []) {
    if (optSlug === 'dsh-cjk' && !withCjk) continue
    if (optSlug === 'dsh-brand' && !withBrand) continue
    if (optSlug === 'dsh-focus-monitor' && !withFocus) continue
    if (!requestedSlugs.includes(optSlug)) requestedSlugs.push(optSlug)
  }

  const filteredSlugs = requestedSlugs.filter((slug) => {
    if (slug === 'dsh-cjk' && !withCjk) return false
    if (slug === 'dsh-brand' && !withBrand) return false
    if (slug === 'dsh-focus-monitor' && !withFocus) return false
    return true
  })

  const dependencies = {}
  const stetBundleNames = []
  const pluginLinks = []

  for (const slug of filteredSlugs) {
    const dir = resolvePluginDir(repoRoot, slug)
    const manifest = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'))
    dependencies[manifest.name] = `link:${dir}`
    stetBundleNames.push(manifest.name)
    pluginLinks.push({ name: manifest.name, dir })
  }

  const bundles = [
    ...(profilePreset.coreBundles || []),
    ...stetBundleNames,
    ...(profilePreset.trailingBundles || []),
  ]

  return {
    manifest: {
      name: `dsh-profile-${targetName}`,
      private: true,
      dependencies,
      dsh: {
        profile: {
          bundles,
        },
      },
    },
    pluginLinks,
  }
}

function ensureSymlink(linkPath, targetPath) {
  mkdirSync(dirname(linkPath), { recursive: true })
  try {
    const st = lstatSync(linkPath)
    if (st.isSymbolicLink() || st.isFile()) {
      unlinkSync(linkPath)
    }
  } catch {
    // linkPath does not exist yet
  }
  symlinkSync(targetPath, linkPath, 'dir')
}

export function setupStetProfile(rawOpts = {}) {
  const opts = {
    profile: 'stet',
    targetName: null,
    dshHome: null,
    vault: null,
    withCjk: true,
    withBrand: true,
    withFocus: true,
    skipRust: false,
    rebuildRust: false,
    skipClient: false,
    dryRun: false,
    repoRoot: REPO_ROOT,
    home: homedir(),
    env: process.env,
    ...rawOpts,
  }

  const repoRoot = resolve(opts.repoRoot)
  const presetPath = join(repoRoot, 'profiles', opts.profile, 'profile.json')
  if (!existsSync(presetPath)) {
    throw new Error(`Unknown profile preset "${opts.profile}" (missing ${presetPath})`)
  }
  const profilePreset = JSON.parse(readFileSync(presetPath, 'utf8'))
  const targetName = opts.targetName || profilePreset.name || opts.profile
  const dshHome = resolve(opts.dshHome || opts.env.DSH_HOME || join(opts.home, '.dsh'))
  const profileDir = join(dshHome, 'profiles', targetName)
  const vaultPaths = resolveDefaultVaultPaths({
    vaultOverride: opts.vault,
    home: opts.home,
    env: opts.env,
  })
  const installedBin = join(opts.home, '.stet', 'bin', process.platform === 'win32' ? 'stet.exe' : 'stet')
  const builtReleaseBin = join(repoRoot, 'target', 'release', process.platform === 'win32' ? 'stet.exe' : 'stet')

  const { manifest, pluginLinks } = buildProfilePackageJson({
    repoRoot,
    profilePreset,
    targetName,
    withCjk: opts.withCjk,
    withBrand: opts.withBrand,
    withFocus: opts.withFocus,
  })

  const plan = {
    profile: opts.profile,
    targetName,
    profileDir,
    vaultPaths,
    installedBin,
    bundles: manifest.dsh.profile.bundles,
    pluginLinks,
    dryRun: opts.dryRun,
  }

  if (opts.dryRun) {
    return plan
  }

  // 1. Build/install release `stet` binary when needed.
  if (!opts.skipRust) {
    const needBuild = opts.rebuildRust || (!existsSync(builtReleaseBin) && !existsSync(installedBin))
    if (needBuild) {
      console.log('[stet setup] Building release `stet` binary (cargo build --release -p stet-cli)...')
      execFileSync('cargo', ['build', '--release', '-p', 'stet-cli'], {
        cwd: repoRoot,
        stdio: 'inherit',
      })
    }
    if (existsSync(builtReleaseBin)) {
      mkdirSync(dirname(installedBin), { recursive: true })
      copyFileSync(builtReleaseBin, installedBin)
      try {
        chmodSync(installedBin, 0o755)
      } catch {
        // ignore on non-POSIX filesystems
      }
      console.log(`[stet setup] Installed stet binary -> ${installedBin}`)
    }
  }

  // 2. Build plugin browser bundles.
  if (!opts.skipClient) {
    console.log('[stet setup] Building browser client bundles...')
    const buildRes = spawnSync('pnpm', ['run', 'build'], {
      cwd: repoRoot,
      stdio: 'inherit',
      shell: process.platform === 'win32',
    })
    if (buildRes.status !== 0) {
      throw new Error(`pnpm run build exited with status ${buildRes.status}`)
    }
  }

  // 3. Provision `$DSH_HOME/profiles/<targetName>`.
  mkdirSync(profileDir, { recursive: true })

  const cordisYmlPath = join(profileDir, 'cordis.yml')
  if (!existsSync(cordisYmlPath)) {
    writeFileSync(
      cordisYmlPath,
      '# dsh profile root — composed from package.json dsh.profile.bundles + cordis.patch.yml.\n[]\n',
      'utf8',
    )
  }

  const workspaceYmlPath = join(profileDir, 'pnpm-workspace.yaml')
  if (!existsSync(workspaceYmlPath)) {
    writeFileSync(
      workspaceYmlPath,
      'packages:\n  - .\n\nnodeLinker: hoisted\nautoInstallPeers: false\n',
      'utf8',
    )
  }

  writeFileSync(join(profileDir, 'package.json'), JSON.stringify(manifest, null, 2) + '\n', 'utf8')

  // Symlink each local workspace plugin directly under profileDir/node_modules so DSH boots offline.
  for (const { name, dir } of pluginLinks) {
    const linkPath = join(profileDir, 'node_modules', ...name.split('/'))
    ensureSymlink(linkPath, dir)
  }

  // Write starter cordis.patch.yml ONLY if missing (never clobber user overrides).
  const patchDest = join(profileDir, 'cordis.patch.yml')
  if (!existsSync(patchDest)) {
    const patchTemplatePath = join(repoRoot, 'profiles', 'stet', 'cordis.patch.yml')
    const rawPatch = existsSync(patchTemplatePath)
      ? readFileSync(patchTemplatePath, 'utf8')
      : '[]\n'
    const renderedPatch = rawPatch
      .replaceAll('__STET_VAULT_DB__', vaultPaths.dbPath)
      .replaceAll('__STET_VAULT_KEY__', vaultPaths.keyPath)
      .replaceAll('__STET_IPC_SOCKET__', vaultPaths.socketPath)
    writeFileSync(patchDest, renderedPatch, 'utf8')
  }

  return plan
}

function main() {
  const opts = parseArgs(process.argv.slice(2))
  if (opts.help) {
    console.log([
      'Usage: node scripts/setup.mjs [options]',
      '',
      'Options:',
      '  --profile <name>      Preset under profiles/ (default: stet; also stet-minimal)',
      '  --target-name <name>  Profile directory under $DSH_HOME/profiles/ (default: preset name)',
      '  --dsh-home <path>     Override $DSH_HOME (default: ~/.dsh)',
      '  --vault <path>        Override vault.db path',
      '  --with-cjk / --no-cjk Toggle @stet/dsh-cjk (default: on)',
      '  --no-brand            Keep stock DSH look (omit @stet/dsh-brand)',
      '  --no-focus            Omit @stet/dsh-focus-monitor',
      '  --skip-rust           Skip cargo build / ~/.stet/bin/stet install',
      '  --rebuild-rust        Force rebuild of release stet binary',
      '  --skip-client         Skip pnpm run build',
      '  --dry-run             Show plan without modifying files',
    ].join('\n'))
    return
  }

  const plan = setupStetProfile(opts)
  if (opts.dryRun) {
    console.log(JSON.stringify(plan, null, 2))
    return
  }

  console.log('')
  console.log(`[stet setup] Ready! Profile "${plan.targetName}" provisioned at:`)
  console.log(`  Profile dir : ${plan.profileDir}`)
  console.log(`  Vault DB    : ${plan.vaultPaths.dbPath}`)
  console.log(`  Plugins     : ${plan.pluginLinks.map((p) => p.name).join(', ')}`)
  console.log('')
  console.log('Next steps:')
  console.log(`  1. Launch Stet Studio : pnpm start${plan.targetName !== 'stet' ? ` -- --profile ${plan.targetName}` : ''}`)
  console.log('  2. Wire MCP agents    : ~/.stet/bin/stet setup --host all --with-hooks --with-skills')
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    main()
  } catch (err) {
    console.error(`[stet setup] ${err instanceof Error ? err.message : String(err)}`)
    process.exit(1)
  }
}
