// `POST /api/stet-essay` — the authenticated Host file bridge used by Essay mode.
//
// Essay mode edits a Stet post in the browser and mirrors every successful Save into one UTF-8
// Markdown file on disk. The browser never gets filesystem access of its own: it asks this route to
// read the file and to write it, and a write is accepted only while the file still hashes to the
// value the browser last saw, so an edit made outside the app is never silently clobbered.
//
// Like `host/route.js`, this module has no imports from the DSH runtime so the envelope logic, the
// hash guard, and the disposal can be tested with plain Node fakes and temporary files.

import { createHash, randomBytes } from 'node:crypto'
import {
  closeSync,
  fstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { homedir } from 'node:os'
import { dirname, isAbsolute, join, resolve } from 'node:path'

export const STET_ESSAY_API_PATH = '/api/stet-essay'
export const DEFAULT_MAX_ESSAY_BYTES = 8 * 1024 * 1024
export const NOTE_FILE_PATTERN = /\.(md|markdown|txt)$/i

export const ESSAY_METHODS = Object.freeze(['read', 'write', 'stat', 'create', 'list'])

const METHOD_SET = new Set(ESSAY_METHODS)

class EssayApiError extends Error {
  constructor(code, message, status) {
    super(message)
    this.name = 'EssayApiError'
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

export function sha256Hex(buffer) {
  return createHash('sha256').update(buffer).digest('hex')
}

function looksLikeHash(value) {
  return typeof value === 'string' && /^[0-9a-f]{64}$/i.test(value)
}

function expandHome(rawPath) {
  if (rawPath === '~') return homedir()
  if (rawPath.startsWith('~/') || rawPath.startsWith('~\\')) {
    return join(homedir(), rawPath.slice(2))
  }
  return rawPath
}

/** Validate the path parameter: an absolute (or ~/), normalized path to a `.md`/`.markdown`/`.txt` file. */
export function normalizeEssayPath(value) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new EssayApiError('invalid_params', 'params.path must be a non-empty absolute Markdown or text file path.', 400)
  }
  const path = expandHome(value.trim())
  if (!isAbsolute(path)) {
    throw new EssayApiError('invalid_params', 'params.path must be an absolute Markdown or text file path.', 400)
  }
  if (NOTE_FILE_PATTERN.test(path) === false) {
    throw new EssayApiError('invalid_params', 'Note files must end in .md, .markdown, or .txt.', 400)
  }
  return resolve(path)
}

export function normalizeBrowseDir(value) {
  if (value === undefined || value === null || (typeof value === 'string' && value.trim() === '')) {
    try {
      return resolve(process.cwd())
    } catch {
      return resolve(homedir())
    }
  }
  if (typeof value !== 'string') {
    throw new EssayApiError('invalid_params', 'params.dir must be a directory path string.', 400)
  }
  const expanded = expandHome(value.trim())
  if (!isAbsolute(expanded)) {
    throw new EssayApiError('invalid_params', 'params.dir must be an absolute directory path.', 400)
  }
  return resolve(expanded)
}

function describe(path, stats) {
  return { path, size: stats.size, mtimeMs: stats.mtimeMs }
}

function readCurrentBytes(path, maxBytes) {
  let handle
  try {
    handle = openSync(path, 'r')
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new EssayApiError('file_not_found', 'That essay file does not exist.', 404)
    }
    throw new EssayApiError('io', 'The essay file could not be opened: ' + (error && error.message ? error.message : String(error)), 500)
  }
  try {
    const stats = fstatSync(handle)
    if (!stats.isFile()) {
      throw new EssayApiError('not_a_file', 'That path is not a regular file.', 400)
    }
    if (Number.isFinite(maxBytes) && maxBytes > 0 && stats.size > maxBytes) {
      throw new EssayApiError('file_too_large', 'That essay file is larger than the allowed ' + Math.floor(maxBytes / (1024 * 1024)) + ' MB.', 413)
    }
    return readAll(handle, stats.size)
  } catch (error) {
    throw error instanceof EssayApiError ? error : new EssayApiError('io', 'The essay file could not be read: ' + (error && error.message ? error.message : String(error)), 500)
  } finally {
    closeSync(handle)
  }
}

function readAll(handle, size) {
  const buffer = Buffer.alloc(size)
  let offset = 0
  while (offset < size) {
    const read = readSync(handle, buffer, offset, size - offset, offset)
    if (read <= 0) break
    offset += read
  }
  return offset === size ? buffer : buffer.subarray(0, offset)
}

function decodeUtf8(buffer) {
  const text = buffer.toString('utf8')
  // A replacement character that was not literally U+FFFD in the file means the bytes were not UTF-8.
  if (text.includes('\uFFFD') && !buffer.includes(Buffer.from('\uFFFD', 'utf8'))) {
    throw new EssayApiError('not_utf8', 'That file is not valid UTF-8 text.', 415)
  }
  return text
}

export async function readEssay(params) {
  const path = normalizeEssayPath(params.path)
  const bytes = readCurrentBytes(path, DEFAULT_MAX_ESSAY_BYTES)
  const text = decodeUtf8(bytes)
  const stats = statSync(path)
  return { ...describe(path, stats), sha256: sha256Hex(bytes), text }
}

export async function statEssay(params) {
  const path = normalizeEssayPath(params.path)
  const bytes = readCurrentBytes(path, DEFAULT_MAX_ESSAY_BYTES)
  const stats = statSync(path)
  return { ...describe(path, stats), sha256: sha256Hex(bytes) }
}

export async function createEssay(params) {
  const path = normalizeEssayPath(params.path)
  const text = params.text === undefined ? '' : params.text
  if (typeof text !== 'string') {
    throw new EssayApiError('invalid_params', 'params.text must be a string.', 400)
  }
  const bytes = Buffer.from(text, 'utf8')
  if (bytes.byteLength > DEFAULT_MAX_ESSAY_BYTES) {
    throw new EssayApiError('file_too_large', 'The note text is too large to write.', 413)
  }
  try {
    mkdirSync(dirname(path), { recursive: true })
    writeFileSync(path, bytes, { flag: 'wx' })
  } catch (error) {
    if (error && error.code === 'EEXIST') {
      throw new EssayApiError('file_exists', 'A file already exists at that path. Open it instead or pick a different filename.', 409)
    }
    throw new EssayApiError('io', 'The note file could not be created: ' + (error && error.message ? error.message : String(error)), 500)
  }
  return { ...describe(path, statSync(path)), sha256: sha256Hex(bytes), text }
}

export async function listEssayFiles(params = {}) {
  const dir = normalizeBrowseDir(params.dir)
  const includeHidden = params.includeHidden === true
  let dirStats
  try {
    dirStats = statSync(dir)
  } catch (error) {
    if (error && error.code === 'ENOENT') {
      throw new EssayApiError('file_not_found', 'That directory does not exist.', 404)
    }
    throw new EssayApiError('io', 'The directory could not be read: ' + (error && error.message ? error.message : String(error)), 500)
  }
  if (!dirStats.isDirectory()) {
    throw new EssayApiError('not_a_directory', 'That path is not a directory.', 400)
  }

  let rawEntries
  try {
    rawEntries = readdirSync(dir, { withFileTypes: true })
  } catch (error) {
    throw new EssayApiError('io', 'The directory could not be listed: ' + (error && error.message ? error.message : String(error)), 500)
  }

  const dirs = []
  const files = []
  for (const entry of rawEntries) {
    const name = entry.name
    if (!includeHidden && (name.startsWith('.') || name === 'node_modules')) continue
    const fullPath = join(dir, name)
    let isDir = entry.isDirectory()
    let isFile = entry.isFile()
    if (entry.isSymbolicLink()) {
      try {
        const target = statSync(fullPath)
        isDir = target.isDirectory()
        isFile = target.isFile()
      } catch {
        continue
      }
    }
    if (isDir) {
      dirs.push({ name, path: fullPath, kind: 'dir' })
    } else if (isFile && NOTE_FILE_PATTERN.test(name)) {
      let size = 0
      let mtimeMs = 0
      try {
        const st = statSync(fullPath)
        size = st.size
        mtimeMs = st.mtimeMs
      } catch {
        // Keep minimal metadata when stat fails mid-listing.
      }
      files.push({ name, path: fullPath, kind: 'file', size, mtimeMs })
    }
  }

  dirs.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))
  files.sort((a, b) => (b.mtimeMs - a.mtimeMs) || a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }))

  const parent = dirname(dir)
  return {
    dir,
    parentDir: parent && parent !== dir ? parent : null,
    entries: [...dirs, ...files].slice(0, 300),
  }
}

export async function writeEssay(params) {
  const path = normalizeEssayPath(params.path)
  if (typeof params.text !== 'string') {
    throw new EssayApiError('invalid_params', 'params.text must be a string.', 400)
  }
  if (Buffer.byteLength(params.text, 'utf8') > DEFAULT_MAX_ESSAY_BYTES) {
    throw new EssayApiError('file_too_large', 'The essay text is too large to write.', 413)
  }
  if (!looksLikeHash(params.expectedHash)) {
    throw new EssayApiError('invalid_params', 'params.expectedHash must be the sha256 the file had when it was read.', 400)
  }

  const current = readCurrentBytes(path, DEFAULT_MAX_ESSAY_BYTES)
  const currentHash = sha256Hex(current)
  if (currentHash.toLowerCase() !== params.expectedHash.toLowerCase()) {
    throw new EssayApiError('file_changed', 'The essay file changed on disk since it was loaded. Nothing was written; reopen Essay mode to load the file again.', 409)
  }

  const next = Buffer.from(params.text, 'utf8')
  const temp = path + '.stet-tmp-' + randomBytes(6).toString('hex')
  try {
    const stats = statSync(path)
    writeFileSync(temp, next, { mode: stats.mode & 0o777, flag: 'wx' })
    try {
      // Re-check immediately before the rename so a write landing between the first check and now
      // is still refused: the rename is the only step that touches the file.
      const justBefore = sha256Hex(readCurrentBytes(path))
      if (justBefore.toLowerCase() !== params.expectedHash.toLowerCase()) {
        throw new EssayApiError('file_changed', 'The essay file changed on disk while it was being saved. Nothing was written; reopen Essay mode to load the file again.', 409)
      }
      renameSync(temp, path)
    } catch (error) {
      rmSync(temp, { force: true })
      throw error
    }
  } catch (error) {
    throw error instanceof EssayApiError ? error : new EssayApiError('io', 'The essay file could not be written: ' + (error && error.message ? error.message : String(error)), 500)
  }
  return { ...describe(path, statSync(path)), sha256: sha256Hex(next) }
}

/** Wrap the file bridge operations in the stable protocol envelope. */
export function createEssayApiHandler({
  logger = console,
  readFile,
  writeFile,
  statFile,
  createFile,
  listFiles,
}) {
  const ops = {
    read: typeof readFile === 'function' ? readFile : readEssay,
    write: typeof writeFile === 'function' ? writeFile : writeEssay,
    stat: typeof statFile === 'function' ? statFile : statEssay,
    create: typeof createFile === 'function' ? createFile : createEssay,
    list: typeof listFiles === 'function' ? listFiles : listEssayFiles,
  }
  return async function call(method, params) {
    if (typeof method !== 'string' || method.length === 0) {
      return errorEnvelope('invalid_request', 'An essay method name is required.')
    }
    if (!METHOD_SET.has(method)) {
      return errorEnvelope('unknown_method', `Unknown essay method: ${method}`)
    }
    const normalized = params === undefined || params === null ? {} : params
    if (!isRecord(normalized)) {
      return errorEnvelope('invalid_request', 'params must be a JSON object.')
    }
    try {
      const value = await ops[method](normalized)
      return { ok: true, value: value === undefined ? null : value }
    } catch (error) {
      if (error instanceof EssayApiError) {
        return errorEnvelope(error.code, error.message)
      }
      logger?.error?.('[stet-essay] host request failed:', error)
      return errorEnvelope('internal', 'The Stet essay file bridge could not complete that request.')
    }
  }
}

async function readBody(req, maxBodyBytes) {
  const declared = Number(req.headers?.['content-length'])
  if (Number.isFinite(declared) && declared > maxBodyBytes) {
    throw new EssayApiError('body_too_large', 'Request body is too large.', 413)
  }
  const chunks = []
  let total = 0
  for await (const chunk of req) {
    const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)
    total += bytes.length
    if (total > maxBodyBytes) {
      throw new EssayApiError('body_too_large', 'Request body is too large.', 413)
    }
    chunks.push(bytes)
  }
  return Buffer.concat(chunks).toString('utf8')
}

function sameOrigin(req) {
  const origin = req.headers?.origin
  const host = req.headers?.['x-forwarded-host'] ?? req.headers?.host
  if (typeof origin !== 'string' || typeof host !== 'string') return true
  try {
    return new URL(origin).host === host
  } catch {
    return false
  }
}

/** Build the Node-style `(req, res)` handler used by a DSH webServer exact route. */
export function createEssayHandler({ call, maxBodyBytes = DEFAULT_MAX_ESSAY_BYTES, logger = console }) {
  if (typeof call !== 'function') throw new TypeError('createEssayHandler requires a call function')

  return async function handle(req, res) {
    let status = 200
    let body
    try {
      const verb = String(req.method ?? '').toUpperCase()
      if (verb !== 'POST') {
        status = 405
        res.setHeader?.('allow', 'POST')
        body = errorEnvelope('method_not_allowed', 'Use POST for /api/stet-essay.')
      } else if (!sameOrigin(req)) {
        status = 403
        body = errorEnvelope('origin', 'Cross-origin requests are not accepted.')
      } else {
        const text = await readBody(req, maxBodyBytes)
        let parsed
        try {
          parsed = JSON.parse(text)
        } catch {
          throw new EssayApiError('invalid_json', 'Request body must be valid JSON.', 400)
        }
        if (!isRecord(parsed)) {
          throw new EssayApiError('invalid_request', 'Request body must be a JSON object.', 400)
        }
        if (typeof parsed.method !== 'string' || parsed.method.length === 0) {
          throw new EssayApiError('invalid_request', 'Request body needs a method string.', 400)
        }
        const params = parsed.params === undefined || parsed.params === null ? {} : parsed.params
        if (!isRecord(params)) {
          throw new EssayApiError('invalid_request', 'params must be a JSON object.', 400)
        }
        body = await call(parsed.method, params)
      }
    } catch (error) {
      if (error instanceof EssayApiError) {
        status = error.status
        body = errorEnvelope(error.code, error.message)
      } else {
        logger?.error?.('[stet-essay] HTTP handler failed:', error)
        status = 500
        body = errorEnvelope('internal', 'The Stet essay file bridge could not complete that request.')
      }
    }
    try {
      res.writeHead(status, {
        'content-type': 'application/json; charset=utf-8',
        'cache-control': 'no-store',
      })
      res.end(JSON.stringify(body))
    } catch (error) {
      logger?.warn?.('[stet-essay] failed to write the API response:', error)
    }
  }
}

/**
 * Register `/api/stet-essay` on the DSH webServer. Disposal unregisters the route and is
 * idempotent.
 */
export function createEssayFileRoute({
  webServer,
  logger = console,
  maxBodyBytes,
  readFile,
  writeFile,
  statFile,
  createFile,
  listFiles,
} = {}) {
  if (webServer === undefined || webServer === null || typeof webServer.register !== 'function') {
    throw new Error('createEssayFileRoute requires a DSH webServer service')
  }
  const call = createEssayApiHandler({ logger, readFile, writeFile, statFile, createFile, listFiles })
  const handler = createEssayHandler({ call, maxBodyBytes, logger })
  const unregister = webServer.register({
    kind: 'exact',
    path: STET_ESSAY_API_PATH,
    auth: 'required',
    handler,
  })

  let disposed = false
  let disposing = null

  function dispose() {
    if (disposing !== null) return disposing
    disposed = true
    disposing = (async () => {
      try {
        if (typeof unregister === 'function') unregister()
      } catch (error) {
        logger?.warn?.('[stet-essay] failed to unregister the API route:', error)
      }
    })()
    return disposing
  }

  return { call, handler, path: STET_ESSAY_API_PATH, registration: unregister, dispose, get disposed() { return disposed } }
}
