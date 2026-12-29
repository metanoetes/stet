import assert from 'node:assert/strict'
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import {
  ESSAY_METHODS,
  STET_ESSAY_API_PATH,
  createEssayFileRoute,
  createEssayHandler,
  sha256Hex,
} from '../host/essay-file.js'

function tempDir(t) {
  const directory = mkdtempSync(join(tmpdir(), 'stet-essay-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  return directory
}

function fakeWebServer() {
  const registrations = []
  let active = null
  return {
    registrations,
    get active() { return active },
    register(route) {
      registrations.push(route)
      active = route
      return () => { if (active === route) active = null }
    },
  }
}

async function invoke(handler, { body, raw, headers = { host: '127.0.0.1:3080' }, method = 'POST' } = {}) {
  const payload = raw !== undefined ? raw : body === undefined ? undefined : JSON.stringify(body)
  const req = {
    method,
    headers: { 'content-type': 'application/json', ...headers, ...(payload ? { 'content-length': String(Buffer.byteLength(payload)) } : {}) },
    async *[Symbol.asyncIterator]() { if (payload) yield Buffer.from(payload) },
  }
  const res = {
    status: 0,
    headers: {},
    text: '',
    setHeader(name, value) { res.headers[name.toLowerCase()] = value },
    writeHead(status, headers) { res.status = status; res.headers = { ...res.headers, ...headers } },
    end(text) { res.text = text ?? '' },
  }
  await handler(req, res)
  return { status: res.status, headers: res.headers, body: JSON.parse(res.text) }
}

test('read returns the text, sha256, size and mtime of an existing UTF-8 Markdown file', async (t) => {
  const directory = tempDir(t)
  const path = join(directory, 'essay.md')
  writeFileSync(path, '# Title\n\nBody \u2014 with unicode.\n', 'utf8')
  const before = statSync(path)
  const route = createEssayFileRoute({ webServer: fakeWebServer() })

  const value = await route.call('read', { path })
  assert.equal(value.ok, true)
  assert.equal(value.value.path, path)
  assert.equal(value.value.text, '# Title\n\nBody \u2014 with unicode.\n')
  assert.equal(value.value.sha256, sha256Hex(readFileSync(path)))
  assert.equal(value.value.size, before.size)
  assert.equal(typeof value.value.mtimeMs, 'number')
  await route.dispose()
})

test('write replaces the file atomically, preserves its mode, and returns the new hash', async (t) => {
  const directory = tempDir(t)
  const path = join(directory, 'essay.md')
  writeFileSync(path, 'first\n', 'utf8')
  chmodSync(path, 0o640)
  const originalMode = statSync(path).mode & 0o777
  const originalIno = statSync(path).ino
  const route = createEssayFileRoute({ webServer: fakeWebServer() })
  const read = await route.call('read', { path })

  const written = await route.call('write', { path, text: 'second \u2014 text\n', expectedHash: read.value.sha256 })
  assert.equal(written.ok, true)
  assert.equal(readFileSync(path, 'utf8'), 'second \u2014 text\n')
  assert.equal(written.value.sha256, sha256Hex(Buffer.from('second \u2014 text\n')))
  assert.equal(written.value.size, Buffer.byteLength('second \u2014 text\n'))
  assert.equal(typeof written.value.mtimeMs, 'number')
  if (process.platform !== 'win32') {
    assert.equal(statSync(path).mode & 0o777, originalMode)
    assert.notEqual(statSync(path).ino, originalIno, 'the file is replaced through a renamed temp file')
  }
  // No temp files are left behind.
  assert.deepEqual(readdirNames(directory), ['essay.md'])

  // A second write with the OLD hash is a conflict and leaves the file untouched.
  const conflict = await route.call('write', { path, text: 'third\n', expectedHash: read.value.sha256 })
  assert.equal(conflict.ok, false)
  assert.equal(conflict.error.code, 'file_changed')
  assert.match(conflict.error.message, /changed on disk/i)
  assert.equal(readFileSync(path, 'utf8'), 'second \u2014 text\n')
  assert.deepEqual(readdirNames(directory), ['essay.md'])
  await route.dispose()
})

function readdirNames(directory) {
  return readdirSync(directory).sort()
}

test('a hash mismatch never writes: the file on disk is byte-for-byte unchanged', async (t) => {
  const directory = tempDir(t)
  const path = join(directory, 'essay.md')
  writeFileSync(path, 'on disk\n', 'utf8')
  const route = createEssayFileRoute({ webServer: fakeWebServer() })
  const seen = await route.call('read', { path })
  // Someone edits the file outside the app after the browser read it.
  writeFileSync(path, 'edited elsewhere\n', 'utf8')
  const staleHash = seen.value.sha256

  const result = await route.call('write', { path, text: 'from the app\n', expectedHash: staleHash })
  assert.equal(result.ok, false)
  assert.equal(result.error.code, 'file_changed')
  assert.equal(readFileSync(path, 'utf8'), 'edited elsewhere\n')
  await route.dispose()
})

test('missing files, bad paths, bad hashes and wrong types are rejected before any write', async (t) => {
  const directory = tempDir(t)
  const route = createEssayFileRoute({ webServer: fakeWebServer() })

  const missing = await route.call('read', { path: join(directory, 'nope.md') })
  assert.equal(missing.ok, false)
  assert.equal(missing.error.code, 'file_not_found')

  const relative = await route.call('read', { path: 'essay.md' })
  assert.equal(relative.error.code, 'invalid_params')
  const notMarkdownOrText = await route.call('read', { path: join(directory, 'script.js') })
  assert.equal(notMarkdownOrText.error.code, 'invalid_params')
  const empty = await route.call('read', { path: '   ' })
  assert.equal(empty.error.code, 'invalid_params')
  const noPath = await route.call('read', {})
  assert.equal(noPath.error.code, 'invalid_params')

  const existing = join(directory, 'essay.md')
  writeFileSync(existing, 'keep\n', 'utf8')
  const noHash = await route.call('write', { path: existing, text: 'x' })
  assert.equal(noHash.error.code, 'invalid_params')
  const badHash = await route.call('write', { path: existing, text: 'x', expectedHash: 'zz' })
  assert.equal(badHash.error.code, 'invalid_params')
  const badText = await route.call('write', { path: existing, text: 42, expectedHash: sha256Hex(Buffer.from('keep\n')) })
  assert.equal(badText.error.code, 'invalid_params')
  const paramsArray = await route.call('write', ['not', 'an', 'object'])
  assert.equal(paramsArray.error.code, 'invalid_request')
  const unknown = await route.call('delete', { path: existing })
  assert.equal(unknown.error.code, 'unknown_method')
  assert.equal(typeof route.call('', {}), 'object')
  assert.equal((await route.call('', {})).error.code, 'invalid_request')
  assert.deepEqual([...ESSAY_METHODS], ['read', 'write', 'stat', 'create', 'list'])
  // Nothing above reached the disk.
  assert.equal(readFileSync(existing, 'utf8'), 'keep\n')

  // A write to a missing file is refused (use `create` explicitly to create new files).
  const missingWrite = await route.call('write', { path: join(directory, 'nope.md'), text: 'x', expectedHash: 'a'.repeat(64) })
  assert.equal(missingWrite.ok, false)
  assert.equal(missingWrite.error.code, 'file_not_found')
  await route.dispose()
})

test('plain .txt files, stat, create (non-clobbering), and directory list work cleanly', async (t) => {
  const directory = tempDir(t)
  const subDir = join(directory, 'notes')
  mkdirSync(subDir)
  mkdirSync(join(directory, '.hidden-dir'))
  mkdirSync(join(directory, 'node_modules'))
  writeFileSync(join(directory, 'ignore.js'), 'console.log(1)\n', 'utf8')
  writeFileSync(join(directory, '.secret.md'), 'hidden\n', 'utf8')

  const route = createEssayFileRoute({ webServer: fakeWebServer() })

  // 1. `create` creates new .txt and .md files (including nested dirs) and refuses overwrite on EEXIST
  const txtPath = join(subDir, 'scratch.txt')
  const created = await route.call('create', { path: txtPath, text: 'first note line\n' })
  assert.equal(created.ok, true)
  assert.equal(created.value.path, txtPath)
  assert.equal(created.value.text, 'first note line\n')
  assert.equal(created.value.sha256, sha256Hex(Buffer.from('first note line\n')))

  const dup = await route.call('create', { path: txtPath, text: 'overwrite attempt' })
  assert.equal(dup.ok, false)
  assert.equal(dup.error.code, 'file_exists')
  assert.equal(readFileSync(txtPath, 'utf8'), 'first note line\n')

  // 2. `stat` returns metadata + sha256 without shipping file text
  const st = await route.call('stat', { path: txtPath })
  assert.equal(st.ok, true)
  assert.equal(st.value.sha256, created.value.sha256)
  assert.equal('text' in st.value, false)

  // 3. `read` & `write` work on `.txt` files too
  const updated = await route.call('write', { path: txtPath, text: 'updated note\n', expectedHash: st.value.sha256 })
  assert.equal(updated.ok, true)
  const reread = await route.call('read', { path: txtPath })
  assert.equal(reread.ok, true)
  assert.equal(reread.value.text, 'updated note\n')

  // 4. `list` returns non-hidden folders + .md/.markdown/.txt files only
  const mdPath = join(directory, 'README.md')
  writeFileSync(mdPath, '# Top\n', 'utf8')
  const listedRoot = await route.call('list', { dir: directory })
  assert.equal(listedRoot.ok, true)
  assert.equal(listedRoot.value.dir, directory)
  assert.ok(listedRoot.value.parentDir)
  assert.deepEqual(
    listedRoot.value.entries.map((e) => `${e.kind}:${e.name}`),
    ['dir:notes', 'file:README.md'],
  )

  const listedSub = await route.call('list', { dir: subDir })
  assert.equal(listedSub.ok, true)
  assert.equal(listedSub.value.parentDir, directory)
  assert.deepEqual(
    listedSub.value.entries.map((e) => `${e.kind}:${e.name}`),
    ['file:scratch.txt'],
  )
  await route.dispose()
})

test('a directory or invalid UTF-8 at the path is refused', async (t) => {
  const directory = tempDir(t)
  const route = createEssayFileRoute({ webServer: fakeWebServer() })
  const asDir = join(directory, 'folder.md')
  mkdirSync(asDir)
  const dirResult = await route.call('read', { path: asDir })
  assert.equal(dirResult.ok, false)
  assert.equal(dirResult.error.code, 'not_a_file')
  const binary = join(directory, 'binary.md')
  writeFileSync(binary, Buffer.from([0xff, 0xfe, 0x00, 0x81]))
  const binResult = await route.call('read', { path: binary })
  assert.equal(binResult.ok, false)
  assert.equal(binResult.error.code, 'not_utf8')
  await route.dispose()
})

test('the HTTP handler enforces POST, same-origin, JSON shape, and maps codes to statuses', async (t) => {
  const directory = tempDir(t)
  const path = join(directory, 'essay.md')
  writeFileSync(path, 'hello\n', 'utf8')
  const webServer = fakeWebServer()
  const route = createEssayFileRoute({ webServer, logger: { error() {}, warn() {} } })
  const registration = webServer.registrations[0]
  assert.equal(registration.kind, 'exact')
  assert.equal(registration.path, STET_ESSAY_API_PATH)
  assert.equal(STET_ESSAY_API_PATH, '/api/stet-essay')
  assert.equal(registration.auth, 'required')

  const ok = await invoke(registration.handler, { body: { method: 'read', params: { path } } })
  assert.equal(ok.status, 200)
  assert.match(ok.headers['content-type'], /^application\/json/)
  assert.equal(ok.headers['cache-control'], 'no-store')
  assert.equal(ok.body.ok, true)
  assert.equal(ok.body.value.text, 'hello\n')

  // Business refusals ride the envelope with HTTP 200, exactly like /api/stet; the browser checks `ok`.
  const conflict = await invoke(registration.handler, {
    body: { method: 'write', params: { path, text: 'x', expectedHash: 'b'.repeat(64) } },
  })
  assert.equal(conflict.status, 200)
  assert.equal(conflict.body.ok, false)
  assert.equal(conflict.body.error.code, 'file_changed')
  assert.equal(readFileSync(path, 'utf8'), 'hello\n')

  const get = await invoke(registration.handler, { method: 'GET' })
  assert.equal(get.status, 405)
  assert.equal(get.headers.allow, 'POST')
  const cross = await invoke(registration.handler, {
    body: { method: 'read', params: { path } },
    headers: { origin: 'http://evil.example', host: '127.0.0.1:3080' },
  })
  assert.equal(cross.status, 403)
  assert.equal(cross.body.error.code, 'origin')
  const malformed = await invoke(createEssayHandler({ call: route.call }), {
    raw: '{not json',
  })
  assert.equal(malformed.status, 400)
  assert.equal(malformed.body.error.code, 'invalid_json')
  const noMethod = await invoke(registration.handler, { body: { params: {} } })
  assert.equal(noMethod.status, 400)
  assert.equal(noMethod.body.error.code, 'invalid_request')
  const internal = await invoke(createEssayHandler({ call: async () => { throw new Error('boom') }, logger: { error() {}, warn() {} } }), {
    body: { method: 'read', params: { path } },
  })
  assert.equal(internal.status, 500)
  assert.equal(internal.body.error.code, 'internal')
})

test('the route is unregistered on dispose, idempotently, and requires a webServer', async () => {
  const webServer = fakeWebServer()
  const route = createEssayFileRoute({ webServer })
  assert.equal(webServer.registrations.length, 1)
  assert.equal(route.disposed, false)
  await route.dispose()
  assert.equal(webServer.active, null)
  assert.equal(route.disposed, true)
  await route.dispose()
  assert.throws(() => createEssayFileRoute({ webServer: null }), /webServer/)
  const seams = createEssayFileRoute({ webServer: fakeWebServer(), readFile: async () => ({ path: 'x', text: 'y' }), writeFile: async () => ({ path: 'x' }) })
  assert.deepEqual(await seams.call('read', { path: 'x' }), { ok: true, value: { path: 'x', text: 'y' } })
  assert.deepEqual(await seams.call('write', { path: 'x' }), { ok: true, value: { path: 'x' } })
})
