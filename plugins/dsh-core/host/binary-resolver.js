// Distributable binary resolution for @stet/dsh-plugin-stet.
//
// Resolves both the v8 vault daemon (`stet daemon` or standalone `stet-vaultd`) and the zero-key
// stdio MCP server (`stet mcp` or standalone `stet-mcp`) across five deterministic tiers:
//   1. Explicit plugin config / STET_* environment overrides
//   2. Installed platform npm package `@stet/bin-<platform>-<arch>`
//   3. Plugin-bundled `bin/` directory (`packages/dsh-plugin-stet/bin/`)
//   4. Cargo build output (`CARGO_TARGET_DIR` and ancestor `target/{release,debug}`)
//   5. System `PATH`

import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { delimiter, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const HOST_DIR = dirname(fileURLToPath(import.meta.url))
const DEFAULT_PACKAGE_DIR = resolve(HOST_DIR, '..')

export const SUPPORTED_PLATFORMS = Object.freeze([
  'darwin-arm64',
  'darwin-x64',
  'linux-x64',
  'linux-arm64',
  'win32-x64',
])

const SUPPORTED_PLATFORM_SET = new Set(SUPPORTED_PLATFORMS)

/**
 * Return the platform npm package name (`@stet/bin-<platform>-<arch>`) when supported, else `null`.
 */
export function platformPackageName(platform = process.platform, arch = process.arch) {
  const key = `${platform}-${arch}`
  return SUPPORTED_PLATFORM_SET.has(key) ? `@stet/bin-${key}` : null
}

function exeSuffix(platform) {
  return platform === 'win32' ? '.exe' : ''
}

function buildCandidates(kind, options = {}) {
  const config = options.config ?? {}
  const env = options.env ?? process.env
  const platform = options.platform ?? process.platform
  const arch = options.arch ?? process.arch
  const packageDir = resolve(options.packageDir ?? DEFAULT_PACKAGE_DIR)
  const workingDir = options.cwd !== undefined
    ? (options.cwd ? resolve(options.cwd) : null)
    : (options.packageDir ? null : process.cwd())

  const ext = exeSuffix(platform)
  const subcommand = kind === 'daemon' ? 'daemon' : 'mcp'
  const unifiedName = `stet${ext}`
  const standaloneName = kind === 'daemon' ? `stet-vaultd${ext}` : `stet-mcp${ext}`

  const candidates = []
  const seen = new Set()

  const add = (commandPath, args, source) => {
    if (typeof commandPath !== 'string' || commandPath.trim().length === 0) return
    const resolved = resolve(commandPath)
    const key = `${resolved}\0${args.join('\0')}`
    if (seen.has(key)) return
    seen.add(key)
    candidates.push({ command: resolved, args: [...args], source })
  }

  // 1. Explicit config / environment overrides.
  add(config.stetBin, [subcommand], 'config.stetBin')
  if (kind === 'daemon') {
    add(config.vaultdPath, [], 'config.vaultdPath')
    add(config.daemonPath, [], 'config.daemonPath')
  } else {
    add(config.mcpPath, [], 'config.mcpPath')
  }
  add(env.STET_BIN, [subcommand], 'env.STET_BIN')
  if (kind === 'daemon') {
    add(env.STET_VAULTD_BIN, [], 'env.STET_VAULTD_BIN')
  } else {
    add(env.STET_MCP_BIN, [], 'env.STET_MCP_BIN')
  }

  // 2. Platform npm package `@stet/bin-${platform}-${arch}`.
  const pkgName = platformPackageName(platform, arch)
  if (pkgName !== null) {
    const targetTuple = `${platform}-${arch}`
    try {
      const req = createRequire(join(packageDir, 'package.json'))
      const pkgJsonPath = req.resolve(`${pkgName}/package.json`)
      const pkgRoot = dirname(pkgJsonPath)
      add(join(pkgRoot, 'bin', unifiedName), [subcommand], `${pkgName} (require)`)
      add(join(pkgRoot, 'bin', standaloneName), [], `${pkgName} (require)`)
    } catch {
      // Optional dependency may not be installed or resolvable via createRequire.
    }

    let nmCursor = packageDir
    for (let depth = 0; depth < 6; depth += 1) {
      const nmBinDir = join(nmCursor, 'node_modules', '@stet', `bin-${targetTuple}`, 'bin')
      add(join(nmBinDir, unifiedName), [subcommand], `${pkgName} (node_modules)`)
      add(join(nmBinDir, standaloneName), [], `${pkgName} (node_modules)`)
      const parent = dirname(nmCursor)
      if (parent === nmCursor) break
      nmCursor = parent
    }

    // Workspace sibling staging directory (`packages/stet-bin/<platform>-<arch>/bin`).
    const siblingStagedBin = resolve(packageDir, '..', 'stet-bin', targetTuple, 'bin')
    add(join(siblingStagedBin, unifiedName), [subcommand], `${pkgName} (workspace)`)
    add(join(siblingStagedBin, standaloneName), [], `${pkgName} (workspace)`)
    const monorepoStagedBin = resolve(packageDir, '..', '..', 'packages', 'stet-bin', targetTuple, 'bin')
    add(join(monorepoStagedBin, unifiedName), [subcommand], `${pkgName} (monorepo)`)
    add(join(monorepoStagedBin, standaloneName), [], `${pkgName} (monorepo)`)
  }

  // 3. Bundled `bin/` directory + `~/.stet/bin`.
  const bundledBinDir = join(packageDir, 'bin')
  add(join(bundledBinDir, unifiedName), [subcommand], 'bundled')
  add(join(bundledBinDir, standaloneName), [], 'bundled')
  if (typeof options.home === 'string' && options.home.trim().length > 0) {
    const userStetBin = join(resolve(options.home), '.stet', 'bin')
    add(join(userStetBin, unifiedName), [subcommand], 'user-stet-bin')
    add(join(userStetBin, standaloneName), [], 'user-stet-bin')
  } else if (options.env === undefined) {
    const userStetBin = join(homedir(), '.stet', 'bin')
    add(join(userStetBin, unifiedName), [subcommand], 'user-stet-bin')
    add(join(userStetBin, standaloneName), [], 'user-stet-bin')
  }

  // 4. CARGO_TARGET_DIR and ancestor `target/{release,debug}/{stet,stet-vaultd|stet-mcp}`.
  const addTargetRoot = (targetRoot, label) => {
    for (const profile of ['release', 'debug']) {
      add(join(targetRoot, profile, unifiedName), [subcommand], `${label}:${profile}`)
      add(join(targetRoot, profile, standaloneName), [], `${label}:${profile}`)
    }
  }

  if (typeof env.CARGO_TARGET_DIR === 'string' && env.CARGO_TARGET_DIR.trim().length > 0) {
    addTargetRoot(resolve(env.CARGO_TARGET_DIR), 'CARGO_TARGET_DIR')
  }

  let directory = packageDir
  for (let depth = 0; depth < 6; depth += 1) {
    addTargetRoot(join(directory, 'target'), 'ancestor-target')
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }

  if (workingDir !== null) {
    addTargetRoot(join(workingDir, 'target'), 'cwd-target')
  }

  // 5. System PATH entries.
  const rawPath = options.env !== undefined
    ? (env.PATH ?? env.Path ?? '')
    : (process.env.PATH ?? process.env.Path ?? '')
  const pathSep = platform === 'win32' ? ';' : delimiter
  for (const entry of String(rawPath).split(pathSep)) {
    const trimmed = entry.trim()
    if (trimmed.length === 0) continue
    add(join(trimmed, unifiedName), [subcommand], 'PATH')
    add(join(trimmed, standaloneName), [], 'PATH')
  }

  return candidates
}

export function daemonCommandCandidates(options = {}) {
  return buildCandidates('daemon', options)
}

export function mcpCommandCandidates(options = {}) {
  return buildCandidates('mcp', options)
}

/**
 * Resolve the v8 vault daemon executable and arguments (`{ command, args }`), or `null` if none exists.
 */
export function resolveDaemonCommand(options = {}) {
  const exists = typeof options.existsSync === 'function' ? options.existsSync : existsSync
  for (const candidate of daemonCommandCandidates(options)) {
    if (exists(candidate.command)) {
      return { command: candidate.command, args: candidate.args }
    }
  }
  return null
}

/**
 * Resolve the zero-key MCP stdio executable and arguments (`{ command, args }`), or `null` if none exists.
 */
export function resolveMcpCommand(options = {}) {
  const exists = typeof options.existsSync === 'function' ? options.existsSync : existsSync
  for (const candidate of mcpCommandCandidates(options)) {
    if (exists(candidate.command)) {
      return { command: candidate.command, args: candidate.args }
    }
  }
  return null
}

function resolveVaultMcpPaths({ config = {}, env = process.env, profileDir } = {}) {
  const cfg = config ?? {}
  const variables = env ?? {}

  let profileBase
  if (typeof profileDir === 'string' && profileDir.length > 0) profileBase = profileDir
  else if (typeof cfg.profileDir === 'string' && cfg.profileDir.length > 0) profileBase = cfg.profileDir
  else if (typeof variables.DSH_PROFILE_DIR === 'string' && variables.DSH_PROFILE_DIR.length > 0) {
    profileBase = variables.DSH_PROFILE_DIR
  } else if (typeof variables.DSH_HOME === 'string' && variables.DSH_HOME.length > 0) {
    profileBase = variables.DSH_HOME
  } else {
    profileBase = join(homedir(), '.dsh')
  }
  const dataDir = join(profileBase, 'stet')

  const vaultDb = resolve(String(cfg.vaultPath ?? variables.STET_VAULT_DB ?? join(dataDir, 'vault.db')))
  const keyFile = resolve(
    String(cfg.keyPath ?? cfg.keyFile ?? variables.STET_VAULT_KEY_FILE ?? join(dirname(vaultDb), 'vault.key')),
  )
  const ipcSocket = resolve(
    String(cfg.ipcSocket ?? variables.STET_IPC_SOCKET ?? join(dirname(vaultDb), 'vault.sock')),
  )
  return { vaultDb, keyFile, ipcSocket }
}

/**
 * Build a ready-to-use `@deepseek-ai/dsh-mcp-client` stdio server entry for Stet.
 *
 * Never places raw vault key hex into `args` or `env`; passes only file/socket coordinates.
 */
export function buildDshMcpServerConfig(options = {}) {
  const platform = options.platform ?? process.platform
  const resolved = resolveMcpCommand(options)
  const fallbackCommand = platform === 'win32' ? 'stet.exe' : 'stet'
  const { command, args } = resolved ?? { command: fallbackCommand, args: ['mcp'] }
  const { vaultDb, keyFile, ipcSocket } = resolveVaultMcpPaths(options)

  return {
    serverName: 'stet',
    transport: 'stdio',
    command,
    args: [...args],
    env: {
      STET_VAULT_DB: vaultDb,
      STET_VAULT_KEY_FILE: keyFile,
      STET_IPC_SOCKET: ipcSocket,
    },
  }
}
