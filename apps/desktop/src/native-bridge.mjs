// Native File & Essay Bridge (`POST /api/stet-essay`) for `Stet.app`.
//
// Replaces browser `window.prompt` file path hacks with safe, atomic local Markdown (`.md`,
// `.markdown`) and `.stet.jsonl` operations, optimistic SHA-256 concurrency (`expectedHash` /
// `file_changed`), CRLF preservation, recent-files persistence, a default `~/Documents/Stet`
// workspace initializer, and a native OS file-dialog command adapter with a clean test mock seam.

import { execFile } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import {
  chmodSync,
  closeSync,
  existsSync,
  fstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { homedir } from 'node:os'
import { basename, dirname, extname, isAbsolute, join, resolve } from 'node:path'

export const STET_ESSAY_API_PATH = '/api/stet-essay'
export const DEFAULT_MAX_ESSAY_BYTES = 8 * 1024 * 1024
export const MAX_RECENT_FILES = 20

export const NATIVE_BRIDGE_METHODS = Object.freeze([
  'read',
  'write',
  'create',
  'workspace_info',
  'list_recent',
  'list_workspace',
  'pick_open',
  'pick_save',
  'read_jsonl',
  'write_jsonl',
  'write_credo',
])

const METHOD_SET = new Set(NATIVE_BRIDGE_METHODS)

export class NativeBridgeError extends Error {
  constructor(code, message, status = 400) {
    super(message)
    this.name = 'NativeBridgeError'
    this.code = code
    this.status = status
  }
}

function isRecord(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
}

function errorEnvelope(code, message) {
  return { ok: false, error: { code, message } }
}

export function sha256Hex(bufferOrString) {
  return createHash('sha256').update(bufferOrString).digest('hex')
}

function looksLikeHash(value) {
  return typeof value === 'string' && /^[0-9a-f]{64}$/i.test(value)
}

export function detectEol(text) {
  const source = typeof text === 'string' ? text : ''
  if (source.includes('\r\n')) return '\r\n'
  if (source.includes('\r')) return '\r'
  return '\n'
}

export function applyEol(text, eol) {
  const lf = String(text ?? '').replace(/\r\n?/g, '\n')
  return eol === '\r\n' || eol === '\r' ? lf.replace(/\n/g, eol) : lf
}

/** Validate an absolute, normalized Markdown file path (`.md` or `.markdown`). */
export function normalizeEssayPath(value) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new NativeBridgeError(
      'invalid_params',
      'params.path must be a non-empty absolute Markdown file path.',
      400,
    )
  }
  const trimmed = value.trim()
  if (trimmed.includes('\0')) {
    throw new NativeBridgeError('invalid_params', 'params.path must not contain NUL bytes.', 400)
  }
  if (!isAbsolute(trimmed)) {
    throw new NativeBridgeError(
      'invalid_params',
      'params.path must be an absolute Markdown file path.',
      400,
    )
  }
  if (!/\.(md|markdown)$/i.test(trimmed)) {
    throw new NativeBridgeError(
      'invalid_params',
      'Essay files must end in .md or .markdown.',
      400,
    )
  }
  return resolve(trimmed)
}

/** Validate an absolute, normalized `.stet.jsonl` or `.jsonl` file path. */
export function normalizeJsonlPath(value) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new NativeBridgeError(
      'invalid_params',
      'params.path must be a non-empty absolute .stet.jsonl file path.',
      400,
    )
  }
  const trimmed = value.trim()
  if (trimmed.includes('\0')) {
    throw new NativeBridgeError('invalid_params', 'params.path must not contain NUL bytes.', 400)
  }
  if (!isAbsolute(trimmed)) {
    throw new NativeBridgeError(
      'invalid_params',
      'params.path must be an absolute .stet.jsonl file path.',
      400,
    )
  }
  if (!/\.(stet\.jsonl|jsonl)$/i.test(trimmed)) {
    throw new NativeBridgeError(
      'invalid_params',
      'Slice files must end in .stet.jsonl or .jsonl.',
      400,
    )
  }
  return resolve(trimmed)
}

function describeStats(filePath, stats) {
  return {
    path: filePath,
    name: basename(filePath),
    size: stats.size,
    mtimeMs: stats.mtimeMs,
  }
}

function readAllFromFd(fd, size) {
  const buffer = Buffer.alloc(size)
  let offset = 0
  while (offset < size) {
    const count = readSync(fd, buffer, offset, size - offset, offset)
    if (count <= 0) break
    offset += count
  }
  return offset === size ? buffer : buffer.subarray(0, offset)
}

function readCurrentBytes(filePath, maxBytes = DEFAULT_MAX_ESSAY_BYTES) {
  let handle
  try {
    handle = openSync(filePath, 'r')
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new NativeBridgeError('file_not_found', 'That file does not exist.', 404)
    }
    throw new NativeBridgeError(
      'io',
      `The file could not be opened: ${error?.message || String(error)}`,
      500,
    )
  }
  try {
    const stats = fstatSync(handle)
    if (!stats.isFile()) {
      throw new NativeBridgeError('not_a_file', 'That path is not a regular file.', 400)
    }
    if (Number.isFinite(maxBytes) && maxBytes > 0 && stats.size > maxBytes) {
      throw new NativeBridgeError(
        'file_too_large',
        `That file is larger than the allowed ${Math.floor(maxBytes / (1024 * 1024))} MB.`,
        413,
      )
    }
    return { bytes: readAllFromFd(handle, stats.size), stats }
  } catch (error) {
    throw error instanceof NativeBridgeError
      ? error
      : new NativeBridgeError('io', `The file could not be read: ${error?.message || String(error)}`, 500)
  } finally {
    closeSync(handle)
  }
}

function decodeUtf8Strict(buffer) {
  const text = buffer.toString('utf8')
  if (text.includes('\uFFFD') && !buffer.includes(Buffer.from('\uFFFD', 'utf8'))) {
    throw new NativeBridgeError('not_utf8', 'That file is not valid UTF-8 text.', 415)
  }
  return text
}

function atomicWriteFile(filePath, nextBytes, { mode = 0o644, beforeRenameCheck } = {}) {
  mkdirSync(dirname(filePath), { recursive: true })
  const tempPath = `${filePath}.stet-tmp-${randomBytes(6).toString('hex')}`
  try {
    writeFileSync(tempPath, nextBytes, { mode: mode & 0o777, flag: 'wx' })
    try {
      if (typeof beforeRenameCheck === 'function') {
        beforeRenameCheck()
      }
      renameSync(tempPath, filePath)
    } catch (error) {
      rmSync(tempPath, { force: true })
      throw error
    }
  } catch (error) {
    throw error instanceof NativeBridgeError
      ? error
      : new NativeBridgeError('io', `The file could not be written: ${error?.message || String(error)}`, 500)
  }
}

function escapeAppleScriptString(value) {
  return String(value ?? '').replace(/\\/g, '\\\\').replace(/"/g, '\\"')
}

/**
 * Default native OS dialog runner (macOS `osascript`, Linux `zenity`, Windows PowerShell).
 * Returns `{ canceled: true, path: null }` if headless or canceled.
 */
export async function defaultDialogAdapter({
  action,
  defaultDir,
  defaultName = 'Untitled.md',
  prompt = 'Select a Stet file',
  platform = process.platform,
  execFileImpl = execFile,
} = {}) {
  const runCmd = (bin, args) =>
    new Promise((resolvePromise) => {
      execFileImpl(bin, args, { timeout: 60000 }, (error, stdout) => {
        if (error) {
          resolvePromise({ canceled: true, path: null, reason: error.message })
          return
        }
        const out = String(stdout ?? '').trim()
        if (!out) {
          resolvePromise({ canceled: true, path: null })
          return
        }
        resolvePromise({ canceled: false, path: resolve(out) })
      })
    })

  if (platform === 'darwin') {
    const safePrompt = escapeAppleScriptString(prompt)
    const safeDir = defaultDir ? escapeAppleScriptString(defaultDir) : ''
    const safeName = escapeAppleScriptString(defaultName)
    const script =
      action === 'save'
        ? safeDir
          ? `POSIX path of (choose file name with prompt "${safePrompt}" default name "${safeName}" default location (POSIX file "${safeDir}"))`
          : `POSIX path of (choose file name with prompt "${safePrompt}" default name "${safeName}")`
        : safeDir
          ? `POSIX path of (choose file with prompt "${safePrompt}" default location (POSIX file "${safeDir}"))`
          : `POSIX path of (choose file with prompt "${safePrompt}")`
    return runCmd('osascript', ['-e', script])
  }

  if (platform === 'linux') {
    const initial = defaultDir ? join(defaultDir, defaultName) : defaultName
    const args =
      action === 'save'
        ? ['--file-selection', '--save', '--confirm-overwrite', `--title=${prompt}`, `--filename=${initial}`]
        : ['--file-selection', `--title=${prompt}`, ...(defaultDir ? [`--filename=${defaultDir}/`] : [])]
    return runCmd('zenity', args)
  }

  return { canceled: true, path: null, reason: 'native_dialog_unavailable' }
}

/**
 * Resolve and initialize the user's default Stet documents workspace (`~/Documents/Stet`).
 */
export function ensureWorkspaceDir({
  workspaceDir,
  appDataDir,
  homeDir = homedir(),
  env = process.env,
} = {}) {
  const explicit =
    typeof workspaceDir === 'string' && workspaceDir.trim()
      ? workspaceDir.trim()
      : typeof env?.STET_WORKSPACE_DIR === 'string' && env.STET_WORKSPACE_DIR.trim()
        ? env.STET_WORKSPACE_DIR.trim()
        : null
  let target = resolve(explicit || join(homeDir, 'Documents', 'Stet'))
  try {
    mkdirSync(target, { recursive: true })
  } catch (error) {
    if (!explicit && appDataDir && (error?.code === 'EPERM' || error?.code === 'EACCES')) {
      target = join(resolve(appDataDir), 'Documents')
      mkdirSync(target, { recursive: true })
    } else {
      throw error
    }
  }
  const welcomeEssay = join(target, 'Welcome.md')
  if (!existsSync(welcomeEssay)) {
    const initial = [
      '# Welcome to Stet',
      '',
      'This Markdown file lives in your local `Documents/Stet` folder.',
      'Edits saved in Essay mode write atomically to disk with SHA-256 conflict protection.',
      '',
    ].join('\n')
    try {
      writeFileSync(welcomeEssay, initial, { encoding: 'utf8', flag: 'wx', mode: 0o644 })
    } catch {
      // Ignore concurrent creation race.
    }
  }
  return target
}

/**
 * Create a stateful NativeBridge instance bound to an appDataDir and workspaceDir.
 */
export function createNativeBridge({
  appDataDir,
  workspaceDir,
  homeDir = homedir(),
  env = process.env,
  maxBytes = DEFAULT_MAX_ESSAY_BYTES,
  dialogAdapter = defaultDialogAdapter,
  logger = console,
} = {}) {
  const resolvedWorkspace = ensureWorkspaceDir({ workspaceDir, appDataDir, homeDir, env })
  const recentStorePath = appDataDir ? join(resolve(appDataDir), 'recent-files.json') : null

  function loadRecent() {
    if (!recentStorePath || !existsSync(recentStorePath)) return []
    try {
      const parsed = JSON.parse(readFileSync(recentStorePath, 'utf8'))
      if (!Array.isArray(parsed)) return []
      return parsed
        .filter((item) => isRecord(item) && typeof item.path === 'string' && isAbsolute(item.path))
        .slice(0, MAX_RECENT_FILES)
    } catch {
      return []
    }
  }

  function recordRecent(filePath, kind = 'essay') {
    if (!recentStorePath) return
    try {
      mkdirSync(dirname(recentStorePath), { recursive: true, mode: 0o700 })
      const now = Date.now()
      const existing = loadRecent().filter((entry) => entry.path !== filePath)
      const next = [{ path: filePath, name: basename(filePath), kind, touchedAt: now }, ...existing].slice(
        0,
        MAX_RECENT_FILES,
      )
      writeFileSync(recentStorePath, `${JSON.stringify(next, null, 2)}\n`, {
        encoding: 'utf8',
        mode: 0o600,
      })
      try {
        chmodSync(recentStorePath, 0o600)
      } catch {
        // Ignore on non-POSIX filesystems.
      }
    } catch (error) {
      logger?.warn?.('[stet-native-bridge] failed to persist recent files:', error?.message || error)
    }
  }

  async function readEssay(params = {}) {
    const filePath = normalizeEssayPath(params.path)
    const { bytes, stats } = readCurrentBytes(filePath, maxBytes)
    const text = decodeUtf8Strict(bytes)
    const eol = detectEol(text)
    recordRecent(filePath, 'essay')
    return {
      ...describeStats(filePath, stats),
      sha256: sha256Hex(bytes),
      eol: eol === '\r\n' ? 'crlf' : eol === '\r' ? 'cr' : 'lf',
      text,
    }
  }

  async function writeEssay(params = {}) {
    const filePath = normalizeEssayPath(params.path)
    if (typeof params.text !== 'string') {
      throw new NativeBridgeError('invalid_params', 'params.text must be a string.', 400)
    }
    if (!looksLikeHash(params.expectedHash)) {
      throw new NativeBridgeError(
        'invalid_params',
        'params.expectedHash must be the sha256 the file had when it was read.',
        400,
      )
    }

    const { bytes: currentBytes, stats: currentStats } = readCurrentBytes(filePath, maxBytes)
    const currentHash = sha256Hex(currentBytes)
    if (currentHash.toLowerCase() !== params.expectedHash.toLowerCase()) {
      throw new NativeBridgeError(
        'file_changed',
        'The essay file changed on disk since it was loaded. Nothing was written; reload the file or save a copy.',
        409,
      )
    }

    const existingText = decodeUtf8Strict(currentBytes)
    const existingEol = detectEol(existingText)
    const preserveEol = params.preserveEol !== false
    const finalText =
      preserveEol && (existingEol === '\r\n' || existingEol === '\r') && !params.text.includes('\r')
        ? applyEol(params.text, existingEol)
        : params.text

    const nextBytes = Buffer.from(finalText, 'utf8')
    if (nextBytes.byteLength > maxBytes) {
      throw new NativeBridgeError('file_too_large', 'The essay text is too large to write.', 413)
    }

    atomicWriteFile(filePath, nextBytes, {
      mode: currentStats.mode & 0o777,
      beforeRenameCheck: () => {
        const { bytes: justBefore } = readCurrentBytes(filePath, maxBytes)
        if (sha256Hex(justBefore).toLowerCase() !== params.expectedHash.toLowerCase()) {
          throw new NativeBridgeError(
            'file_changed',
            'The essay file changed on disk while it was being saved. Nothing was written.',
            409,
          )
        }
      },
    })

    const nextStats = statSync(filePath)
    recordRecent(filePath, 'essay')
    return {
      ...describeStats(filePath, nextStats),
      sha256: sha256Hex(nextBytes),
      eol: detectEol(finalText) === '\r\n' ? 'crlf' : 'lf',
    }
  }

  async function createEssay(params = {}) {
    const rawName = typeof params.name === 'string' && params.name.trim() ? params.name.trim() : null
    let targetPath
    if (typeof params.path === 'string' && params.path.trim()) {
      targetPath = normalizeEssayPath(params.path)
    } else if (rawName) {
      const safeBase = basename(rawName)
      const withExt = /\.(md|markdown)$/i.test(safeBase) ? safeBase : `${safeBase}.md`
      targetPath = normalizeEssayPath(join(resolvedWorkspace, withExt))
    } else {
      throw new NativeBridgeError('invalid_params', 'Provide params.path or params.name.', 400)
    }

    const overwrite = params.overwrite === true
    if (!overwrite && existsSync(targetPath)) {
      throw new NativeBridgeError('file_exists', 'A file already exists at that path.', 409)
    }

    const text = typeof params.text === 'string' ? params.text : `# ${basename(targetPath, extname(targetPath))}\n\n`
    const bytes = Buffer.from(text, 'utf8')
    if (bytes.byteLength > maxBytes) {
      throw new NativeBridgeError('file_too_large', 'The essay text is too large to write.', 413)
    }

    atomicWriteFile(targetPath, bytes, { mode: 0o644 })
    const stats = statSync(targetPath)
    recordRecent(targetPath, 'essay')
    return {
      ...describeStats(targetPath, stats),
      sha256: sha256Hex(bytes),
      eol: detectEol(text) === '\r\n' ? 'crlf' : 'lf',
      text,
    }
  }

  async function listWorkspace() {
    mkdirSync(resolvedWorkspace, { recursive: true })
    const entries = readdirSync(resolvedWorkspace, { withFileTypes: true })
    const files = []
    for (const entry of entries) {
      if (!entry.isFile()) continue
      if (!/\.(md|markdown|jsonl)$/i.test(entry.name)) continue
      const fullPath = join(resolvedWorkspace, entry.name)
      try {
        const stats = statSync(fullPath)
        files.push({
          ...describeStats(fullPath, stats),
          kind: /\.(jsonl)$/i.test(entry.name) ? 'jsonl' : 'essay',
        })
      } catch {
        // Ignore racing deletion.
      }
    }
    files.sort((a, b) => b.mtimeMs - a.mtimeMs)
    return { workspaceDir: resolvedWorkspace, files }
  }

  async function readJsonl(params = {}) {
    const filePath = normalizeJsonlPath(params.path)
    const { bytes, stats } = readCurrentBytes(filePath, maxBytes)
    const text = decodeUtf8Strict(bytes)
    recordRecent(filePath, 'jsonl')
    return {
      ...describeStats(filePath, stats),
      sha256: sha256Hex(bytes),
      jsonl: text,
    }
  }

  async function writeJsonl(params = {}) {
    const defaultName =
      typeof params.name === 'string' && params.name.trim()
        ? basename(params.name.trim())
        : 'credo.stet.jsonl'
    const normalizedName = /\.(stet\.jsonl|jsonl)$/i.test(defaultName)
      ? defaultName
      : `${defaultName}.stet.jsonl`
    const filePath =
      typeof params.path === 'string' && params.path.trim()
        ? normalizeJsonlPath(params.path)
        : normalizeJsonlPath(join(resolvedWorkspace, normalizedName))

    if (typeof params.jsonl !== 'string') {
      throw new NativeBridgeError('invalid_params', 'params.jsonl must be a string.', 400)
    }
    const content = params.jsonl.endsWith('\n') || params.jsonl.length === 0 ? params.jsonl : `${params.jsonl}\n`
    const bytes = Buffer.from(content, 'utf8')
    if (bytes.byteLength > maxBytes) {
      throw new NativeBridgeError('file_too_large', 'The JSONL payload exceeds the size limit.', 413)
    }
    atomicWriteFile(filePath, bytes, { mode: 0o644 })
    const stats = statSync(filePath)
    recordRecent(filePath, 'jsonl')
    return {
      ...describeStats(filePath, stats),
      sha256: sha256Hex(bytes),
    }
  }

  async function writeCredo(params = {}) {
    const markdown = typeof params.markdown === 'string' ? params.markdown : null
    const jsonl = typeof params.jsonl === 'string' ? params.jsonl : null
    if (markdown === null && jsonl === null) {
      throw new NativeBridgeError('invalid_params', 'Provide params.markdown and/or params.jsonl.', 400)
    }
    const dir =
      typeof params.dir === 'string' && params.dir.trim() && isAbsolute(params.dir.trim())
        ? resolve(params.dir.trim())
        : resolvedWorkspace
    mkdirSync(dir, { recursive: true })

    const out = {}
    if (markdown !== null) {
      const mdPath = normalizeEssayPath(join(dir, 'Credo.md'))
      const mdBytes = Buffer.from(markdown, 'utf8')
      atomicWriteFile(mdPath, mdBytes, { mode: 0o644 })
      recordRecent(mdPath, 'credo')
      out.markdown = { ...describeStats(mdPath, statSync(mdPath)), sha256: sha256Hex(mdBytes) }
    }
    if (jsonl !== null) {
      const jlPath = normalizeJsonlPath(join(dir, 'credo.stet.jsonl'))
      const formatted = jsonl.endsWith('\n') || jsonl.length === 0 ? jsonl : `${jsonl}\n`
      const jlBytes = Buffer.from(formatted, 'utf8')
      atomicWriteFile(jlPath, jlBytes, { mode: 0o644 })
      recordRecent(jlPath, 'jsonl')
      out.jsonl = { ...describeStats(jlPath, statSync(jlPath)), sha256: sha256Hex(jlBytes) }
    }
    return out
  }

  async function pickOpen(params = {}) {
    const kind = params.kind === 'jsonl' ? 'jsonl' : 'essay'
    const result = await dialogAdapter({
      action: 'open',
      defaultDir: resolvedWorkspace,
      prompt: kind === 'jsonl' ? 'Open a Stet .stet.jsonl slice' : 'Open a Markdown Essay',
    })
    if (!result || result.canceled || !result.path) {
      return { canceled: true, path: null, reason: result?.reason || null }
    }
    const validated = kind === 'jsonl' ? normalizeJsonlPath(result.path) : normalizeEssayPath(result.path)
    return { canceled: false, path: validated }
  }

  async function pickSave(params = {}) {
    const kind = params.kind === 'jsonl' ? 'jsonl' : 'essay'
    const defaultName =
      typeof params.defaultName === 'string' && params.defaultName.trim()
        ? basename(params.defaultName.trim())
        : kind === 'jsonl'
          ? 'credo.stet.jsonl'
          : 'Essay.md'
    const result = await dialogAdapter({
      action: 'save',
      defaultDir: resolvedWorkspace,
      defaultName,
      prompt: kind === 'jsonl' ? 'Save Stet .stet.jsonl slice' : 'Save Markdown Essay',
    })
    if (!result || result.canceled || !result.path) {
      return { canceled: true, path: null, reason: result?.reason || null }
    }
    const rawPath = result.path
    const withExt =
      kind === 'jsonl'
        ? /\.(stet\.jsonl|jsonl)$/i.test(rawPath)
          ? rawPath
          : `${rawPath}.stet.jsonl`
        : /\.(md|markdown)$/i.test(rawPath)
          ? rawPath
          : `${rawPath}.md`
    const validated = kind === 'jsonl' ? normalizeJsonlPath(withExt) : normalizeEssayPath(withExt)
    return { canceled: false, path: validated }
  }

  async function call(method, params = {}) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'A method name is required.')
    }
    if (!METHOD_SET.has(method)) {
      return errorEnvelope('unknown_method', `Unknown essay/native bridge method: ${method}`)
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    try {
      let value
      switch (method) {
        case 'read':
          value = await readEssay(normalized)
          break
        case 'write':
          value = await writeEssay(normalized)
          break
        case 'create':
          value = await createEssay(normalized)
          break
        case 'workspace_info':
          value = {
            workspaceDir: resolvedWorkspace,
            recentFiles: loadRecent(),
          }
          break
        case 'list_recent':
          value = { files: loadRecent() }
          break
        case 'list_workspace':
          value = await listWorkspace()
          break
        case 'pick_open':
          value = await pickOpen(normalized)
          break
        case 'pick_save':
          value = await pickSave(normalized)
          break
        case 'read_jsonl':
          value = await readJsonl(normalized)
          break
        case 'write_jsonl':
          value = await writeJsonl(normalized)
          break
        case 'write_credo':
          value = await writeCredo(normalized)
          break
        default:
          return errorEnvelope('unknown_method', `Unknown essay/native bridge method: ${method}`)
      }
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (error instanceof NativeBridgeError) {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet-native-bridge] operation failed:', error)
      return errorEnvelope('internal', 'The Stet native file bridge could not complete that request.')
    }
  }

  return {
    workspaceDir: resolvedWorkspace,
    readEssay,
    writeEssay,
    createEssay,
    readJsonl,
    writeJsonl,
    writeCredo,
    listWorkspace,
    listRecent: loadRecent,
    pickOpen,
    pickSave,
    call,
  }
}
