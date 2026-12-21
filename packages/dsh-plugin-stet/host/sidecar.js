// Host-side client for the long-lived `stet-vault-host` JSON-lines sidecar.
//
// The browser never imports this module. The sidecar receives the vault key on stdin's process
// environment, never in argv and never in a protocol frame.

import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { delimiter, dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'

const HOST_DIR = dirname(fileURLToPath(import.meta.url))
const PACKAGE_DIR = resolve(HOST_DIR, '..')
const BINARY_NAME = process.platform === 'win32' ? 'stet-vault-host.exe' : 'stet-vault-host'

export class SidecarError extends Error {
  constructor(code, message) {
    super(message)
    this.name = 'SidecarError'
    this.code = code
  }
}

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

/** Candidate sidecar binaries: explicit config/env first, then repo build outputs. */
export function sidecarCandidates({ config = {}, env = process.env, packageDir = PACKAGE_DIR } = {}) {
  const candidates = []
  const push = (value) => {
    if (typeof value === 'string' && value.length > 0) candidates.push(resolve(value))
  }
  push(config.sidecarPath)
  push(config.hostBin)
  push(config.vaultHostBin)
  push(env.STET_VAULT_HOST_BIN)
  if (env.CARGO_TARGET_DIR) {
    push(join(resolve(env.CARGO_TARGET_DIR), 'debug', BINARY_NAME))
    push(join(resolve(env.CARGO_TARGET_DIR), 'release', BINARY_NAME))
  }

  // Walk up from this package: packages/dsh-plugin-stet -> <repo>/target/{debug,release}.
  let directory = resolve(packageDir)
  for (let depth = 0; depth < 6; depth += 1) {
    push(join(directory, 'target', 'debug', BINARY_NAME))
    push(join(directory, 'target', 'release', BINARY_NAME))
    const parent = dirname(directory)
    if (parent === directory) break
    directory = parent
  }

  push(join(process.cwd(), 'target', 'debug', BINARY_NAME))
  push(join(process.cwd(), 'target', 'release', BINARY_NAME))
  const pathValue = env.PATH ?? process.env.PATH ?? ''
  for (const entry of pathValue.split(delimiter)) {
    if (entry.length > 0) push(join(entry, BINARY_NAME))
  }
  return [...new Set(candidates)]
}

/** Resolve an existing sidecar executable or throw a protocol-visible error. */
export function resolveSidecarBinary(options = {}) {
  const candidates = sidecarCandidates(options)
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate
  }
  throw new SidecarError(
    'sidecar_not_found',
    'stet-vault-host was not found. Run "cargo build -p stet-vault --bin stet-vault-host" '
      + `or set STET_VAULT_HOST_BIN. Tried: ${candidates.join(', ')}`,
  )
}

function waitForExit(child, timeoutMs) {
  if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve(true)
  return new Promise((resolvePromise) => {
    let settled = false
    const finish = (value) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      child.removeListener('exit', onExit)
      resolvePromise(value)
    }
    const onExit = () => finish(true)
    const timer = setTimeout(
      () => finish(child.exitCode !== null || child.signalCode !== null),
      timeoutMs,
    )
    child.once('exit', onExit)
  })
}

/**
 * One sidecar process and its request-id table.
 *
 * A line-buffered reader resolves each `{id, ok, value}` / `{id, ok:false, error}` frame against
 * the matching pending request, so many calls may be in flight at once. A dead process rejects
 * every pending request; `dispose()` sends the sidecar `shutdown` and then kills it if needed.
 */
export class SidecarClient {
  #command
  #args
  #env
  #cwd
  #logger
  #requestTimeoutMs
  #stderrLimit
  #child = null
  #nextId = 1
  #pending = new Map()
  #stderrTail = []
  #disposed = false
  #disposing = null

  constructor({
    command,
    args = [],
    env = process.env,
    cwd = process.cwd(),
    logger = console,
    requestTimeoutMs = 30_000,
    stderrLimit = 20,
  }) {
    this.#command = command
    this.#args = args
    this.#env = env
    this.#cwd = cwd
    this.#logger = logger
    this.#requestTimeoutMs = requestTimeoutMs
    this.#stderrLimit = stderrLimit
  }

  get pid() {
    return this.#child?.pid ?? null
  }

  get running() {
    return this.#child !== null
  }

  start() {
    if (this.#disposed) {
      throw new SidecarError('sidecar_disposed', 'The Stet sidecar has been disposed.')
    }
    if (this.#child !== null) return this.#child

    const child = spawn(this.#command, this.#args, {
      cwd: this.#cwd,
      env: this.#env,
      stdio: ['pipe', 'pipe', 'pipe'],
    })
    this.#child = child
    this.#stderrTail = []

    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity })
    lines.on('line', (line) => this.#handleLine(line))

    child.stderr.setEncoding('utf8')
    child.stderr.on('data', (chunk) => {
      for (const raw of String(chunk).split(/\r?\n/)) {
        const line = raw.trim()
        if (line.length === 0) continue
        this.#stderrTail.push(line)
        if (this.#stderrTail.length > this.#stderrLimit) this.#stderrTail.shift()
        this.#logger?.warn?.(`[stet] sidecar: ${line}`)
      }
    })
    child.stdin.on('error', (error) => {
      // A write callback (or the exit handler) reports the failed request; this listener keeps
      // an EPIPE from becoming an unhandled stream error.
      this.#logger?.warn?.(`[stet] sidecar stdin: ${error.message}`)
    })
    child.once('error', (error) => {
      if (this.#child === child) this.#child = null
      this.#failPending(
        new SidecarError('sidecar_spawn_failed', `Could not start stet-vault-host: ${error.message}`),
      )
    })
    // `close` (not `exit`) fires after stdout has ended, so a final response line is never lost
    // to a pending-request rejection racing the process exit.
    child.once('close', (code, signal) => {
      if (this.#child === child) this.#child = null
      const tail = this.#stderrTail.at(-1)
      const suffix = tail === undefined ? '' : ` (${tail})`
      const detail = signal !== null
        ? `stet-vault-host was terminated by ${signal}${suffix}`
        : `stet-vault-host exited with code ${String(code)}${suffix}`
      this.#failPending(new SidecarError('sidecar_closed', detail))
      try {
        lines.close()
      } catch {
        // The reader may already be closed with its stream.
      }
    })
    return child
  }

  request(method, params = {}) {
    if (this.#disposed) {
      return Promise.reject(
        new SidecarError('sidecar_disposed', 'The Stet sidecar has been disposed.'),
      )
    }
    let child
    try {
      child = this.start()
    } catch (error) {
      return Promise.reject(error instanceof SidecarError ? error : new SidecarError('sidecar_spawn_failed', String(error?.message ?? error)))
    }

    const id = this.#nextId
    this.#nextId += 1
    const payload = `${JSON.stringify({ id, method, params })}\n`

    return new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        const pending = this.#pending.get(id)
        if (pending === undefined) return
        this.#pending.delete(id)
        pending.reject(
          new SidecarError(
            'sidecar_timeout',
            `stet-vault-host did not answer ${JSON.stringify(method)} within ${this.#requestTimeoutMs} ms`,
          ),
        )
      }, this.#requestTimeoutMs)
      timer.unref?.()
      this.#pending.set(id, { resolve: resolvePromise, reject: rejectPromise, timer })

      child.stdin.write(payload, (error) => {
        if (!error) return
        const pending = this.#pending.get(id)
        if (pending === undefined) return
        this.#pending.delete(id)
        clearTimeout(pending.timer)
        pending.reject(new SidecarError('sidecar_closed', `Could not send to stet-vault-host: ${error.message}`))
      })
    })
  }

  async dispose() {
    if (this.#disposing !== null) return this.#disposing
    this.#disposed = true
    const child = this.#child
    this.#failPending(new SidecarError('sidecar_disposed', 'The Stet sidecar was disposed.'))
    this.#disposing = (async () => {
      if (child === null) return
      try {
        if (child.stdin.writable) {
          child.stdin.write(`${JSON.stringify({ id: 0, method: 'shutdown', params: {} })}\n`)
          child.stdin.end()
        }
      } catch {
        // Fall through to the wait/kill path below.
      }
      if (!(await waitForExit(child, 1_500))) {
        try {
          child.kill('SIGTERM')
        } catch {
          // It may have exited between the check and the signal.
        }
        if (!(await waitForExit(child, 1_000))) {
          try {
            child.kill('SIGKILL')
          } catch {
            // Same race.
          }
          await waitForExit(child, 500)
        }
      }
      if (this.#child === child) this.#child = null
    })()
    return this.#disposing
  }

  #handleLine(line) {
    const text = line.trim()
    if (text.length === 0) return
    let message
    try {
      message = JSON.parse(text)
    } catch {
      this.#logger?.warn?.('[stet] sidecar wrote a non-JSON line on stdout')
      return
    }
    if (!isRecord(message) || typeof message.id !== 'number') return
    const pending = this.#pending.get(message.id)
    if (pending === undefined) return
    this.#pending.delete(message.id)
    clearTimeout(pending.timer)
    if (message.ok === true) {
      pending.resolve(message.value === undefined ? null : message.value)
      return
    }
    const error = isRecord(message.error) ? message.error : {}
    pending.reject(
      new SidecarError(
        typeof error.code === 'string' ? error.code : 'sidecar_error',
        typeof error.message === 'string' ? error.message : 'The Stet vault rejected the request.',
      ),
    )
  }

  #failPending(error) {
    for (const pending of this.#pending.values()) {
      clearTimeout(pending.timer)
      pending.reject(error)
    }
    this.#pending.clear()
  }
}
