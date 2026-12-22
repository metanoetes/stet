// `Stet.app` Tier 1 Desktop Runtime Supervisor (`@stet/desktop`).
//
// Responsibilities:
// 1. OS-appropriate App Data & Vault bootstrap (`~/Library/Application Support/Stet` on macOS,
//    `%APPDATA%/Stet` on Windows, `~/.local/share/stet` on Linux), creating `vault/` (`0700`) and
//    `vault.key` (`0600`, 32-byte hex), never exposing key material in argv, URLs, or logs.
// 2. Binary discovery for `stet` (`stet daemon`) / `stet-vaultd` and optional pinned `dsh` runtime.
// 3. Dual-runtime boot strategy:
//    - Ensures `stet daemon` / `stet-vaultd` is healthy over `<appDataDir>/vault/vault.sock`.
//    - Mode 1 (`dsh`): boots embedded/local DSH on `127.0.0.1:<ephemeralPort>` with a per-launch
//      32-byte bearer token and shared vault environment.
//    - Mode 2 (`standalone`): boots the built-in localhost HTTP host (`local-web-host.mjs`) on
//      `127.0.0.1:<ephemeralPort>`, serving `desktop-shell.html`, `/api/stet-v8`, & `/api/stet-essay`.
// 4. Clean lifecycle & crash safety: health check, owner-only `0600` PID lockfile, signal traps,
//    graceful `SIGTERM` -> timeout -> `SIGKILL` shutdown, and stale socket cleanup.

import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import {
  accessSync,
  chmodSync,
  constants as fsConstants,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { createServer } from 'node:net'
import { createConnection } from 'node:net'
import { homedir } from 'node:os'
import { basename, delimiter, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

import { DaemonSocketClient, startLocalWebHost, STET_V8_API_PATH } from './local-web-host.mjs'

const __dirname = dirname(fileURLToPath(import.meta.url))
const DEFAULT_PACKAGE_DIR = resolve(__dirname, '..')
const KEY_HEX_PATTERN = /^[0-9a-fA-F]{64}$/

/**
 * Resolve the OS-appropriate default application data directory for `Stet.app`.
 */
export function resolveAppDataDir({
  appDataDir,
  env = process.env,
  platform = process.platform,
  homeDir = homedir(),
} = {}) {
  if (typeof appDataDir === 'string' && appDataDir.trim()) {
    return resolve(appDataDir.trim())
  }
  if (typeof env?.STET_APP_DATA_DIR === 'string' && env.STET_APP_DATA_DIR.trim()) {
    return resolve(env.STET_APP_DATA_DIR.trim())
  }
  if (platform === 'darwin') {
    return join(homeDir, 'Library', 'Application Support', 'Stet')
  }
  if (platform === 'win32') {
    const appData =
      typeof env?.APPDATA === 'string' && env.APPDATA.trim()
        ? env.APPDATA.trim()
        : join(homeDir, 'AppData', 'Roaming')
    return join(appData, 'Stet')
  }
  const xdg =
    typeof env?.XDG_DATA_HOME === 'string' && env.XDG_DATA_HOME.trim()
      ? env.XDG_DATA_HOME.trim()
      : join(homeDir, '.local', 'share')
  return join(xdg, 'stet')
}

function normalizeKeyHex(raw, label) {
  if (typeof raw !== 'string') {
    throw new Error(`${label} must be a 64-character hex string`)
  }
  const trimmed = raw.trim()
  if (!KEY_HEX_PATTERN.test(trimmed)) {
    throw new Error(`${label} must be a 64-character hex string`)
  }
  return trimmed.toLowerCase()
}

/**
 * Read or generate a 32-byte (64-hex) vault key with strict `0600` permissions inside a `0700` dir.
 */
export function ensureVaultKeyFile(keyPath) {
  const dir = dirname(keyPath)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  try {
    chmodSync(dir, 0o700)
  } catch {
    // Best effort on non-POSIX filesystems
  }

  let existing
  try {
    existing = readFileSync(keyPath, 'utf8')
  } catch (error) {
    if (error?.code !== 'ENOENT') throw error
  }

  if (existing !== undefined) {
    const key = normalizeKeyHex(existing, `vault key ${keyPath}`)
    try {
      chmodSync(keyPath, 0o600)
    } catch {
      // Best effort
    }
    return key
  }

  const generated = randomBytes(32).toString('hex')
  try {
    writeFileSync(keyPath, `${generated}\n`, { encoding: 'utf8', flag: 'wx', mode: 0o600 })
  } catch (error) {
    if (error?.code === 'EEXIST') {
      return normalizeKeyHex(readFileSync(keyPath, 'utf8'), `vault key ${keyPath}`)
    }
    throw error
  }
  try {
    chmodSync(keyPath, 0o600)
  } catch {
    // Best effort
  }
  return generated
}

/**
 * Bootstrap `<appDataDir>/vault/` (`0700`), `vault.key` (`0600`), `vault.db` path, and `vault.sock`.
 * Returns public metadata separately from the private `keyHex`.
 */
export function bootstrapDesktopVault({
  appDataDir,
  socketPath,
  env = process.env,
  platform = process.platform,
  homeDir = homedir(),
} = {}) {
  const resolvedAppData = resolveAppDataDir({ appDataDir, env, platform, homeDir })
  const vaultDir = join(resolvedAppData, 'vault')
  mkdirSync(resolvedAppData, { recursive: true, mode: 0o700 })
  mkdirSync(vaultDir, { recursive: true, mode: 0o700 })
  try {
    chmodSync(resolvedAppData, 0o700)
    chmodSync(vaultDir, 0o700)
  } catch {
    // Best effort
  }

  const vaultPath = join(vaultDir, 'vault.db')
  const keyPath = join(vaultDir, 'vault.key')
  const keyHex = ensureVaultKeyFile(keyPath)
  const resolvedSocket =
    typeof socketPath === 'string' && socketPath.trim()
      ? resolve(socketPath.trim())
      : typeof env?.STET_IPC_SOCKET === 'string' && env.STET_IPC_SOCKET.trim()
        ? resolve(env.STET_IPC_SOCKET.trim())
        : join(vaultDir, 'vault.sock')

  return {
    appDataDir: resolvedAppData,
    vaultDir,
    vaultPath,
    keyPath,
    socketPath: resolvedSocket,
    lockfilePath: join(resolvedAppData, 'supervisor.lock.json'),
    keyHex,
  }
}

export function rustTargetTriple(platform = process.platform, arch = process.arch) {
  const archPart = arch === 'arm64' ? 'aarch64' : arch === 'x64' ? 'x86_64' : arch
  if (platform === 'darwin') return `${archPart}-apple-darwin`
  if (platform === 'win32') return `${archPart}-pc-windows-msvc`
  if (platform === 'linux') return `${archPart}-unknown-linux-gnu`
  return `${archPart}-${platform}`
}

function isExecutableFile(filePath, platform = process.platform) {
  try {
    const stats = statSync(filePath)
    if (!stats.isFile()) return false
    if (platform !== 'win32') {
      accessSync(filePath, fsConstants.X_OK)
    }
    return true
  } catch {
    return false
  }
}

function findOnPath(names, env = process.env, platform = process.platform) {
  const pathVar = typeof env?.PATH === 'string' ? env.PATH : ''
  if (!pathVar) return null
  const dirs = pathVar.split(delimiter).filter(Boolean)
  const exts = platform === 'win32' ? ['.exe', '.cmd', '.bat', ''] : ['']
  for (const dir of dirs) {
    for (const name of names) {
      for (const ext of exts) {
        const full = join(dir, `${name}${ext}`)
        if (isExecutableFile(full, platform)) return resolve(full)
      }
    }
  }
  return null
}

/**
 * Locate bundled or local `stet` (`stet daemon`) or `stet-vaultd` binary.
 */
export function resolveStetBinary({
  stetBin,
  vaultdBin,
  resourcesDir,
  packageDir = DEFAULT_PACKAGE_DIR,
  cwd = process.cwd(),
  env = process.env,
  platform = process.platform,
  arch = process.arch,
} = {}) {
  const exe = platform === 'win32' ? '.exe' : ''
  const triple = rustTargetTriple(platform, arch)
  const candidates = []

  const pushCandidate = (candidatePath, kindHint) => {
    if (typeof candidatePath !== 'string' || !candidatePath.trim()) return
    const full = resolve(candidatePath.trim())
    const base = basename(full).toLowerCase()
    const kind =
      kindHint || (base.includes('vaultd') ? 'stet-vaultd' : 'stet')
    candidates.push({ path: full, kind })
  }

  // 1. Explicit options & env overrides
  pushCandidate(stetBin, 'stet')
  pushCandidate(vaultdBin, 'stet-vaultd')
  pushCandidate(env?.STET_BIN, 'stet')
  pushCandidate(env?.STET_VAULTD_BIN, 'stet-vaultd')

  // 2. Bundled Tauri / staged resources (`<resourcesDir>/bin/`, sidecar target triple, `dist-bundle/bin/`)
  const resourceRoots = [
    resourcesDir,
    env?.STET_RESOURCES_DIR,
    join(packageDir, 'dist-bundle'),
    join(packageDir, 'binaries'),
  ].filter((v) => typeof v === 'string' && v.trim())

  for (const root of resourceRoots) {
    const resolvedRoot = resolve(root)
    pushCandidate(join(resolvedRoot, 'bin', `stet${exe}`), 'stet')
    pushCandidate(join(resolvedRoot, 'bin', `stet-${triple}${exe}`), 'stet')
    pushCandidate(join(resolvedRoot, 'bin', `stet-vaultd${exe}`), 'stet-vaultd')
    pushCandidate(join(resolvedRoot, 'bin', `stet-vaultd-${triple}${exe}`), 'stet-vaultd')
    pushCandidate(join(resolvedRoot, `stet-${triple}${exe}`), 'stet')
    pushCandidate(join(resolvedRoot, `stet${exe}`), 'stet')
    pushCandidate(join(resolvedRoot, `stet-vaultd${exe}`), 'stet-vaultd')
  }

  // 3. Optional npm platform binary package `@stet/bin-<platform>-<arch>`
  const pkgName = `@stet/bin-${platform}-${arch}`
  let cursor = resolve(packageDir)
  for (let depth = 0; depth < 6; depth += 1) {
    const binPkgDir = join(cursor, 'node_modules', ...pkgName.split('/'))
    pushCandidate(join(binPkgDir, 'bin', `stet${exe}`), 'stet')
    pushCandidate(join(binPkgDir, 'bin', `stet-vaultd${exe}`), 'stet-vaultd')
    pushCandidate(join(binPkgDir, `stet${exe}`), 'stet')
    pushCandidate(join(binPkgDir, `stet-vaultd${exe}`), 'stet-vaultd')
    const parent = dirname(cursor)
    if (parent === cursor) break
    cursor = parent
  }

  // 4. Cargo `target/{release,debug}/{stet,stet-vaultd}`
  if (typeof env?.CARGO_TARGET_DIR === 'string' && env.CARGO_TARGET_DIR.trim()) {
    const targetDir = resolve(env.CARGO_TARGET_DIR.trim())
    pushCandidate(join(targetDir, 'release', `stet${exe}`), 'stet')
    pushCandidate(join(targetDir, 'release', `stet-vaultd${exe}`), 'stet-vaultd')
    pushCandidate(join(targetDir, 'debug', `stet${exe}`), 'stet')
    pushCandidate(join(targetDir, 'debug', `stet-vaultd${exe}`), 'stet-vaultd')
  }

  for (const startDir of [resolve(packageDir), resolve(cwd)]) {
    let dir = startDir
    for (let depth = 0; depth < 6; depth += 1) {
      pushCandidate(join(dir, 'target', 'release', `stet${exe}`), 'stet')
      pushCandidate(join(dir, 'target', 'release', `stet-vaultd${exe}`), 'stet-vaultd')
      pushCandidate(join(dir, 'target', 'debug', `stet${exe}`), 'stet')
      pushCandidate(join(dir, 'target', 'debug', `stet-vaultd${exe}`), 'stet-vaultd')
      const parent = dirname(dir)
      if (parent === dir) break
      dir = parent
    }
  }

  for (const candidate of candidates) {
    if (isExecutableFile(candidate.path, platform)) {
      return {
        path: candidate.path,
        kind: candidate.kind,
        daemonArgs: candidate.kind === 'stet' ? ['daemon'] : [],
      }
    }
  }

  // 5. System PATH
  const onPathStet = findOnPath(['stet'], env, platform)
  if (onPathStet) {
    return { path: onPathStet, kind: 'stet', daemonArgs: ['daemon'] }
  }
  const onPathVaultd = findOnPath(['stet-vaultd'], env, platform)
  if (onPathVaultd) {
    return { path: onPathVaultd, kind: 'stet-vaultd', daemonArgs: [] }
  }

  return null
}

/**
 * Detect an embedded or explicitly configured DSH runtime (`Mode 1`).
 */
export function resolveDshRuntime({
  dshBin,
  dshProfileDir,
  resourcesDir,
  packageDir = DEFAULT_PACKAGE_DIR,
  env = process.env,
  platform = process.platform,
  preferDsh = true,
} = {}) {
  if (preferDsh === false) return null
  const exe = platform === 'win32' ? '.exe' : ''

  const explicitBin = dshBin || env?.STET_DSH_BIN
  if (typeof explicitBin === 'string' && explicitBin.trim()) {
    const resolvedBin = resolve(explicitBin.trim())
    if (isExecutableFile(resolvedBin, platform)) {
      const profile =
        typeof dshProfileDir === 'string' && dshProfileDir.trim()
          ? resolve(dshProfileDir.trim())
          : typeof env?.DSH_PROFILE_DIR === 'string' && env.DSH_PROFILE_DIR.trim()
            ? resolve(env.DSH_PROFILE_DIR.trim())
            : null
      return { path: resolvedBin, profileDir: profile, source: 'explicit' }
    }
  }

  const resourceRoots = [
    resourcesDir,
    env?.STET_RESOURCES_DIR,
    join(packageDir, 'dist-bundle'),
  ].filter((v) => typeof v === 'string' && v.trim())

  for (const root of resourceRoots) {
    const resolvedRoot = resolve(root)
    const candidate = join(resolvedRoot, 'dsh', 'bin', `dsh${exe}`)
    if (isExecutableFile(candidate, platform)) {
      const bundledProfile = join(resolvedRoot, 'dsh', 'profile')
      return {
        path: candidate,
        profileDir:
          typeof dshProfileDir === 'string' && dshProfileDir.trim()
            ? resolve(dshProfileDir.trim())
            : existsSync(bundledProfile)
              ? bundledProfile
              : null,
        source: 'bundled',
      }
    }
  }

  // Only pick up a global `dsh` from PATH when an explicit DSH profile is provided or requested.
  const configuredProfile = dshProfileDir || env?.STET_DSH_PROFILE_DIR
  if (typeof configuredProfile === 'string' && configuredProfile.trim()) {
    const pathDsh = findOnPath(['dsh'], env, platform)
    if (pathDsh) {
      return {
        path: pathDsh,
        profileDir: resolve(configuredProfile.trim()),
        source: 'path',
      }
    }
  }

  return null
}

async function allocateEphemeralPort() {
  return new Promise((resolvePromise, rejectPromise) => {
    const srv = createServer()
    srv.once('error', rejectPromise)
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address()
      const port = typeof addr === 'object' && addr ? addr.port : 0
      srv.close(() => resolvePromise(port))
    })
  })
}

async function probeDaemonHealth(
  socketPath,
  timeoutMs = 1500,
  connectSocket = createConnection,
) {
  if (connectSocket === createConnection && !existsSync(socketPath)) return null
  return new Promise((resolvePromise, rejectPromise) => {
    const socket = connectSocket(socketPath)
    let settled = false
    let buf = ''
    const done = (result, fatalError = null) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      try {
        socket.end()
      } catch {
        // Ignore
      }
      try {
        socket.destroy()
      } catch {
        // Ignore
      }
      if (fatalError) rejectPromise(fatalError)
      else resolvePromise(result)
    }
    const timer = setTimeout(() => done(null), timeoutMs)
    socket.setEncoding('utf8')
    socket.once('error', (err) => {
      if (err && (err.code === 'EPERM' || err.code === 'EACCES')) {
        done(
          null,
          Object.assign(
            new Error(`Permission denied connecting to vault socket ${socketPath}: ${err.message}`),
            { code: err.code },
          ),
        )
        return
      }
      done(null)
    })
    socket.once('connect', () => {
      socket.write(`${JSON.stringify({ id: 1, method: 'health', params: {} })}\n`)
    })
    socket.on('data', (chunk) => {
      buf += chunk
      const nl = buf.indexOf('\n')
      if (nl === -1) return
      try {
        const msg = JSON.parse(buf.slice(0, nl))
        done(msg?.ok === true ? msg.value : null)
      } catch {
        done(null)
      }
    })
  })
}

async function terminateChildProcess(child, timeoutMs = 3000) {
  if (!child || child.exitCode !== null || child.killed) return
  await new Promise((resolvePromise) => {
    let finished = false
    const finish = () => {
      if (finished) return
      finished = true
      clearTimeout(killTimer)
      resolvePromise()
    }
    child.once('exit', finish)
    child.once('close', finish)
    try {
      child.kill('SIGTERM')
    } catch {
      finish()
      return
    }
    const killTimer = setTimeout(() => {
      try {
        if (child.exitCode === null) child.kill('SIGKILL')
      } catch {
        // Ignore
      }
      setTimeout(finish, 150)
    }, timeoutMs)
  })
}

async function checkHttpV8Health(
  baseUrl,
  sessionToken,
  timeoutMs = 4000,
  fetchImpl = globalThis.fetch,
) {
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeoutMs)
  try {
    const response = await fetchImpl(`${baseUrl}${STET_V8_API_PATH}`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        accept: 'application/json',
        authorization: `Bearer ${sessionToken}`,
      },
      body: JSON.stringify({ method: 'health', params: {} }),
      signal: controller.signal,
    })
    if (!response.ok) {
      throw new Error(`HTTP health check returned status ${response.status}`)
    }
    const payload = await response.json()
    if (!payload || payload.ok !== true) {
      throw new Error(payload?.error?.message || 'v8 health check returned ok=false')
    }
    return payload.value
  } finally {
    clearTimeout(timer)
  }
}

export class DesktopSupervisor {
  #keyHex = null
  #sessionToken = null
  #daemonProcess = null
  #daemonOwned = false
  #dshProcess = null
  #webHost = null
  #signalHandlers = []
  #stopping = null
  #started = false

  constructor(options = {}) {
    this.options = {
      port: 0,
      preferDsh: true,
      fallbackToStandalone: true,
      trapSignals: true,
      daemonStartupTimeoutMs: 6000,
      dshStartupTimeoutMs: 8000,
      shutdownTimeoutMs: 3000,
      logger: console,
      ...options,
    }
    this.state = null
  }

  get isRunning() {
    return this.#started && this.#stopping === null
  }

  async start() {
    if (this.#started) {
      return this.status()
    }

    const {
      appDataDir,
      socketPath,
      workspaceDir,
      port,
      preferDsh,
      fallbackToStandalone,
      resourcesDir,
      packageDir,
      stetBin,
      vaultdBin,
      dshBin,
      dshProfileDir,
      daemonArgs: customDaemonArgs,
      dshArgs: customDshArgs,
      dialogAdapter,
      connectSocket = createConnection,
      httpListen,
      fetchImpl = globalThis.fetch,
      allocatePort = allocateEphemeralPort,
      onDaemonSpawned,
      onDshSpawned,
      daemonStdio,
      dshStdio,
      env = process.env,
      platform = process.platform,
      arch = process.arch,
      homeDir = homedir(),
      logger,
    } = this.options

    // 1. Bootstrap App Data & Vault (`0700` dir, `0600` 32-byte hex `vault.key`)
    const vaultBootstrap = bootstrapDesktopVault({
      appDataDir,
      socketPath,
      env,
      platform,
      homeDir,
    })
    this.#keyHex = vaultBootstrap.keyHex
    this.#sessionToken = randomBytes(32).toString('hex')

    // 2. Ensure `stet daemon` / `stet-vaultd` is healthy over `vault.sock`
    let daemonHealth = await probeDaemonHealth(vaultBootstrap.socketPath, 1500, connectSocket)
    let resolvedStet = null

    if (!daemonHealth) {
      // Remove stale dead socket if present on disk and not listening.
      if (existsSync(vaultBootstrap.socketPath)) {
        try {
          rmSync(vaultBootstrap.socketPath, { force: true })
        } catch {
          // Ignore
        }
      }

      resolvedStet = resolveStetBinary({
        stetBin,
        vaultdBin,
        resourcesDir,
        packageDir,
        env,
        platform,
        arch,
      })

      if (!resolvedStet) {
        throw Object.assign(
          new Error(
            `Could not locate 'stet' or 'stet-vaultd' binary, and no live daemon answered at ${vaultBootstrap.socketPath}.`,
          ),
          { code: 'binary_not_found' },
        )
      }

      await this.#spawnVaultDaemon(resolvedStet, vaultBootstrap, customDaemonArgs, env, {
        connectSocket,
        onDaemonSpawned,
        daemonStdio,
      })
      daemonHealth = await probeDaemonHealth(vaultBootstrap.socketPath, 2000, connectSocket)
      if (!daemonHealth) {
        await this.stop()
        throw Object.assign(new Error('Vault daemon started but failed health probe.'), {
          code: 'vault_unavailable',
        })
      }
    }

    // 3. Boot UI Runtime (Mode 1: pinned DSH, or Mode 2: built-in standalone web host)
    const dshRuntime = resolveDshRuntime({
      dshBin,
      dshProfileDir,
      resourcesDir,
      packageDir,
      env,
      platform,
      preferDsh,
    })

    let mode = 'standalone'
    let boundPort = port
    let baseUrl = null
    let launchUrl = null
    let v8Health = null

    if (dshRuntime) {
      try {
        const dshBoot = await this.#bootDshRuntime({
          dshRuntime,
          vaultBootstrap,
          requestedPort: port,
          customDshArgs,
          env,
          allocatePort,
          fetchImpl,
          onDshSpawned,
          dshStdio,
        })
        mode = 'dsh'
        boundPort = dshBoot.port
        baseUrl = dshBoot.baseUrl
        launchUrl = dshBoot.launchUrl
        v8Health = dshBoot.health
      } catch (dshError) {
        if (!fallbackToStandalone) {
          await this.stop()
          throw dshError
        }
        logger?.warn?.(
          '[stet-desktop] Embedded DSH boot failed; falling back to standalone web host:',
          dshError?.message || dshError,
        )
        await terminateChildProcess(this.#dshProcess, this.options.shutdownTimeoutMs)
        this.#dshProcess = null
      }
    }

    if (mode === 'standalone') {
      const ensureDaemon = async () => {
        const alive = await probeDaemonHealth(vaultBootstrap.socketPath, 1000, connectSocket)
        if (alive) return
        const bin =
          resolvedStet ||
          resolveStetBinary({
            stetBin,
            vaultdBin,
            resourcesDir,
            packageDir,
            env,
            platform,
            arch,
          })
        if (!bin) {
          throw Object.assign(new Error('Vault daemon disconnected and no binary is available to respawn.'), {
            code: 'vault_unavailable',
          })
        }
        await this.#spawnVaultDaemon(bin, vaultBootstrap, customDaemonArgs, env, {
          connectSocket,
          onDaemonSpawned,
          daemonStdio,
        })
      }

      this.#webHost = await startLocalWebHost({
        port,
        host: '127.0.0.1',
        sessionToken: this.#sessionToken,
        socketPath: vaultBootstrap.socketPath,
        ensureDaemon,
        connectSocket,
        httpListen,
        appDataDir: vaultBootstrap.appDataDir,
        workspaceDir,
        dialogAdapter,
        logger,
      })
      boundPort = this.#webHost.port
      baseUrl = this.#webHost.baseUrl
      launchUrl = this.#webHost.launchUrl
      v8Health = await checkHttpV8Health(baseUrl, this.#sessionToken, 4000, fetchImpl)
    }

    // 4. Write owner-only (`0600`) supervisor lockfile (no keys or session tokens stored on disk!)
    const lockMetadata = {
      pid: process.pid,
      mode,
      host: '127.0.0.1',
      port: boundPort,
      baseUrl,
      appDataDir: vaultBootstrap.appDataDir,
      vaultPath: vaultBootstrap.vaultPath,
      socketPath: vaultBootstrap.socketPath,
      daemonPid: this.#daemonProcess?.pid || null,
      daemonOwned: this.#daemonOwned,
      dshPid: this.#dshProcess?.pid || null,
      startedAt: new Date().toISOString(),
    }
    writeFileSync(vaultBootstrap.lockfilePath, `${JSON.stringify(lockMetadata, null, 2)}\n`, {
      encoding: 'utf8',
      mode: 0o600,
    })
    try {
      chmodSync(vaultBootstrap.lockfilePath, 0o600)
    } catch {
      // Best effort
    }

    this.state = {
      ...lockMetadata,
      keyPath: vaultBootstrap.keyPath,
      lockfilePath: vaultBootstrap.lockfilePath,
      workspaceDir: this.#webHost?.nativeBridge?.workspaceDir || null,
      health: v8Health || daemonHealth,
      launchUrl,
    }

    if (this.options.trapSignals !== false) {
      this.#installSignalTraps()
    }

    this.#started = true
    return this.status()
  }

  /**
   * Public runtime snapshot (never exposes `vault.key` hex; `launchUrl` carries ephemeral session
   * token only for the local launcher / WebView window).
   */
  status() {
    if (!this.state) return null
    return { ...this.state }
  }

  /**
   * Ephemeral bearer token for in-process callers (e.g., Tauri IPC or supervisor tests).
   */
  get sessionToken() {
    return this.#sessionToken
  }

  async #spawnVaultDaemon(
    resolvedBin,
    vaultBootstrap,
    customArgs,
    baseEnv,
    { connectSocket = createConnection, onDaemonSpawned, daemonStdio } = {},
  ) {
    const args = Array.isArray(customArgs) ? customArgs : resolvedBin.daemonArgs
    // Security invariant: `keyHex` is passed ONLY via child environment, never in `argv`.
    const child = spawn(resolvedBin.path, args, {
      env: {
        ...baseEnv,
        STET_VAULT_DB: vaultBootstrap.vaultPath,
        STET_VAULT_KEY_HEX: this.#keyHex,
        STET_VAULT_KEY_FILE: vaultBootstrap.keyPath,
        STET_IPC_SOCKET: vaultBootstrap.socketPath,
      },
      stdio: daemonStdio || ['ignore', 'ignore', 'pipe'],
      detached: false,
    })
    if (typeof onDaemonSpawned === 'function') {
      onDaemonSpawned(child, vaultBootstrap.socketPath)
    }

    let stderrTail = ''
    let spawnError = null
    child.once('error', (err) => {
      spawnError = err
    })
    child.stderr?.setEncoding('utf8')
    child.stderr?.on('data', (chunk) => {
      stderrTail = (stderrTail + chunk).slice(-2048)
    })

    this.#daemonProcess = child
    this.#daemonOwned = true

    const deadline = Date.now() + this.options.daemonStartupTimeoutMs
    while (Date.now() < deadline) {
      if (spawnError) {
        throw Object.assign(
          new Error(`Failed to spawn vault daemon (${resolvedBin.path}): ${spawnError.message}`),
          { code: 'vault_unavailable' },
        )
      }
      if (child.exitCode !== null) {
        throw Object.assign(
          new Error(
            `Vault daemon (${resolvedBin.path}) exited prematurely with code ${child.exitCode}${
              stderrTail ? `: ${stderrTail.trim()}` : ''
            }`,
          ),
          { code: 'vault_unavailable' },
        )
      }
      const health = await probeDaemonHealth(vaultBootstrap.socketPath, 500, connectSocket)
      if (health) return health
      await new Promise((r) => setTimeout(r, 40))
    }

    throw Object.assign(
      new Error(`Vault daemon did not become ready within ${this.options.daemonStartupTimeoutMs}ms.`),
      { code: 'vault_unavailable' },
    )
  }

  async #bootDshRuntime({
    dshRuntime,
    vaultBootstrap,
    requestedPort,
    customDshArgs,
    env,
    allocatePort = allocateEphemeralPort,
    fetchImpl = globalThis.fetch,
    onDshSpawned,
    dshStdio,
  }) {
    const allocatedPort = requestedPort > 0 ? requestedPort : await allocatePort()
    const profileDir = dshRuntime.profileDir || join(vaultBootstrap.appDataDir, 'dsh-profile')
    mkdirSync(profileDir, { recursive: true, mode: 0o700 })

    const args = Array.isArray(customDshArgs)
      ? customDshArgs
      : ['--host', '127.0.0.1', '--port', String(allocatedPort)]

    const child = spawn(dshRuntime.path, args, {
      env: {
        ...env,
        DSH_HOST: '127.0.0.1',
        DSH_PORT: String(allocatedPort),
        DSH_AUTH_TOKEN: this.#sessionToken,
        DSH_PROFILE_DIR: profileDir,
        STET_APP_DATA_DIR: vaultBootstrap.appDataDir,
        STET_VAULT_DB: vaultBootstrap.vaultPath,
        STET_VAULT_KEY_FILE: vaultBootstrap.keyPath,
        STET_IPC_SOCKET: vaultBootstrap.socketPath,
      },
      stdio: dshStdio || ['ignore', 'ignore', 'pipe'],
      detached: false,
    })
    if (typeof onDshSpawned === 'function') {
      onDshSpawned(child, allocatedPort)
    }

    let stderrTail = ''
    let spawnError = null
    child.once('error', (err) => {
      spawnError = err
    })
    child.stderr?.setEncoding('utf8')
    child.stderr?.on('data', (chunk) => {
      stderrTail = (stderrTail + chunk).slice(-2048)
    })

    this.#dshProcess = child
    const baseUrl = `http://127.0.0.1:${allocatedPort}`
    const launchUrl = `${baseUrl}/?token=${this.#sessionToken}`

    const deadline = Date.now() + this.options.dshStartupTimeoutMs
    while (Date.now() < deadline) {
      if (spawnError) {
        throw new Error(`Failed to spawn DSH runtime (${dshRuntime.path}): ${spawnError.message}`)
      }
      if (child.exitCode !== null) {
        throw new Error(
          `DSH runtime exited with code ${child.exitCode}${stderrTail ? `: ${stderrTail.trim()}` : ''}`,
        )
      }
      try {
        const health = await checkHttpV8Health(baseUrl, this.#sessionToken, 800, fetchImpl)
        return { port: allocatedPort, baseUrl, launchUrl, health }
      } catch {
        await new Promise((r) => setTimeout(r, 60))
      }
    }
    throw new Error(`DSH runtime did not respond healthy on ${baseUrl} within ${this.options.dshStartupTimeoutMs}ms`)
  }

  #installSignalTraps() {
    const onSignal = () => {
      void this.stop().finally(() => {
        process.exit(0)
      })
    }
    const onExit = () => {
      // Synchronous best-effort cleanup on sudden process exit
      if (this.#dshProcess && this.#dshProcess.exitCode === null) {
        try {
          this.#dshProcess.kill('SIGTERM')
        } catch {
          // Ignore
        }
      }
      if (this.#daemonOwned && this.#daemonProcess && this.#daemonProcess.exitCode === null) {
        try {
          this.#daemonProcess.kill('SIGTERM')
        } catch {
          // Ignore
        }
      }
      if (this.state?.lockfilePath) {
        try {
          rmSync(this.state.lockfilePath, { force: true })
        } catch {
          // Ignore
        }
      }
    }
    process.on('SIGINT', onSignal)
    process.on('SIGTERM', onSignal)
    process.on('exit', onExit)
    this.#signalHandlers.push(
      ['SIGINT', onSignal],
      ['SIGTERM', onSignal],
      ['exit', onExit],
    )
  }

  #removeSignalTraps() {
    for (const [event, fn] of this.#signalHandlers) {
      process.removeListener(event, fn)
    }
    this.#signalHandlers = []
  }

  async stop() {
    if (this.#stopping) return this.#stopping
    this.#stopping = (async () => {
      this.#removeSignalTraps()

      if (this.#webHost) {
        try {
          await this.#webHost.close()
        } catch {
          // Ignore
        }
        this.#webHost = null
      }

      if (this.#dshProcess) {
        await terminateChildProcess(this.#dshProcess, this.options.shutdownTimeoutMs)
        this.#dshProcess = null
      }

      if (this.#daemonOwned && this.#daemonProcess) {
        await terminateChildProcess(this.#daemonProcess, this.options.shutdownTimeoutMs)
        this.#daemonProcess = null
        if (this.state?.socketPath && existsSync(this.state.socketPath)) {
          try {
            rmSync(this.state.socketPath, { force: true })
          } catch {
            // Ignore
          }
        }
      }

      if (this.state?.lockfilePath && existsSync(this.state.lockfilePath)) {
        try {
          rmSync(this.state.lockfilePath, { force: true })
        } catch {
          // Ignore
        }
      }

      this.#daemonOwned = false
      this.#started = false
      this.#keyHex = null
      this.#sessionToken = null
    })()

    try {
      await this.#stopping
    } finally {
      this.#stopping = null
    }
  }
}

export { DaemonSocketClient, startLocalWebHost }
