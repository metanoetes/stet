// Interactive tests for Essay mode: the real bundle in jsdom, a mocked `/api/stet` host and a
// mocked `/api/stet-essay` file bridge, driving the actual "Essay" button, composer takeover,
// Save → file write, feedback request, conflict handling and exit.
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import vm from 'node:vm'

const require = createRequire(import.meta.url)
const { JSDOM } = require('jsdom')
const React = require('react')
const { act } = React

const clientPath = fileURLToPath(new URL('../client.js', import.meta.url))
const source = readFileSync(clientPath, 'utf8')
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const sha256 = (text) => createHash('sha256').update(text).digest('hex')

const ESSAY_PATH = '/Users/me/essays/draft.md'

async function createApp({ fileText = '# Draft\n\nFirst paragraph.\n', noSessions = false, promptResult } = {}) {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'http://127.0.0.1:3080/', pretendToBeVisual: true })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in globalThis) continue
    try { globalThis[key] = dom.window[key] } catch { /* skip */ }
  }
  const { createRoot } = require('react-dom/client')

  const stet = {
    calls: [],
    nextId: 10,
    posts: [],
    state: () => ({ author_pubkey: 'a'.repeat(64), active_profile: 'summoned', posts: JSON.parse(JSON.stringify(stet.posts)), edges: [], bursts: [], cards: [] }),
  }
  const file = {
    text: fileText,
    reads: 0,
    writes: [],
    read() {
      file.reads += 1
      return { ok: true, value: { path: ESSAY_PATH, text: file.text, sha256: sha256(file.text), size: file.text.length, mtimeMs: 1 } }
    },
    write(params) {
      file.writes.push(params)
      if (params.expectedHash !== sha256(file.text)) {
        return { ok: false, error: { code: 'file_changed', message: 'changed on disk' } }
      }
      file.text = params.text
      return { ok: true, value: { path: ESSAY_PATH, sha256: sha256(file.text), size: params.text.length, mtimeMs: 2 } }
    },
  }
  const methods = {
    state: () => stet.state(),
    createPost(params) {
      stet.nextId += 1
      const id = 'essay_' + stet.nextId
      stet.posts.push({
        post_id: id, parent_post_id: null, visibility: 'open', vault_only: false, created_at: 1, author_pubkey: 'a'.repeat(64),
        tx_id: stet.nextId, nodes: [{ node_id: 'n' + stet.nextId, ordinal: 0, kind: 'paragraph', text: params.text }],
      })
      return { post_id: id, tx_id: stet.nextId }
    },
    updatePost(params) {
      const post = stet.posts.find((row) => row.post_id === params.post_id)
      if (post.tx_id !== params.base_tx_id) {
        const error = new Error('stale')
        error.code = 'stale_base'
        throw error
      }
      stet.nextId += 1
      post.tx_id = stet.nextId
      post.nodes = (params.nodes || [{ node_id: post.nodes[0].node_id, kind: 'paragraph', text: params.text }]).map((node, index) => ({
        node_id: node.node_id, ordinal: index, kind: node.kind, text: node.text, attribution_json: '[]', tx_id: stet.nextId,
      }))
      return { post_id: params.post_id, tx_id: stet.nextId }
    },
    ingestPulse: () => ({ accepted: true, burst_ids: [] }),
  }
  const envelope = (body) => {
    const text = JSON.stringify(body)
    return { ok: true, status: 200, text: async () => text, json: async () => JSON.parse(text) }
  }
  const fetchMock = async (url, init) => {
    const request = JSON.parse(init.body)
    try {
      if (url === '/api/stet-essay') {
        assert.ok(['read', 'write'].includes(request.method), 'only the two bridge methods are called')
        return envelope(file[request.method](request.params))
      }
      assert.equal(url, '/api/stet')
      stet.calls.push({ method: request.method, params: request.params })
      return envelope({ ok: true, value: methods[request.method](request.params) })
    } catch (error) {
      return envelope({ ok: false, error: { code: error.code || 'test', message: String(error.message) } })
    }
  }

  let entry = null
  dom.window.__ModuleLoader__ = { load(spec) { entry = spec } }
  dom.window.__DSH_STET_TEST__ = true
  const prompts = []
  let confirmAnswer = true
  dom.window.confirm = () => confirmAnswer
  dom.window.prompt = () => ESSAY_PATH

  const sandbox = {
    window: dom.window, document: dom.window.document, performance: globalThis.performance, crypto: globalThis.crypto, console,
    setTimeout, clearTimeout, setInterval, clearInterval, fetch: fetchMock, navigator: dom.window.navigator,
    TextEncoder, TextDecoder, atob, btoa, queueMicrotask,
  }
  const vmIntrinsics = new Set(vm.runInNewContext('Object.getOwnPropertyNames(globalThis)', {}))
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in sandbox || vmIntrinsics.has(key)) continue
    try { sandbox[key] = dom.window[key] } catch { /* skip */ }
  }
  sandbox.globalThis = sandbox
  vm.runInNewContext(source, sandbox, { filename: clientPath })
  const plugin = entry.factory(() => React)

  const registrations = []
  const published = []
  const effects = []
  plugin.apply({
    slots: { inject(name, cb) { cb() }, register(meta, component) { registrations.push({ meta, component }); return () => {} } },
    uiSession: {
      registerPendingInteraction(precedence) {
        return (interaction, delegate) => {
          published.push({ interaction, delegate, precedence, live: true })
          return () => { published.find((row) => row.interaction === interaction).live = false }
        }
      },
    },
    sessions: noSessions ? undefined : {
      binding: (sessionId) => ({ session: { prompt: (content, mode) => { prompts.push({ sessionId, content, mode }); return Promise.resolve(promptResult === undefined ? { ok: true, value: { accepted: true } } : promptResult) } } }),
    },
    effect(execute, label) { const cleanup = execute(); effects.push({ cleanup, label }); return () => cleanup?.() },
  })
  const Button = registrations.find((row) => row.meta.id === 'stet-essay').component
  const Panel = registrations.find((row) => row.meta.name === 'conversation.composer').component

  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  let root = createRoot(container)
  const flush = async (ms = 0) => { await act(async () => { await sleep(ms) }) }
  const waitFor = async (predicate, timeoutMs = 5000) => {
    const deadline = Date.now() + timeoutMs
    while (!predicate()) {
      if (Date.now() > deadline) throw new Error('timed out waiting for a condition: ' + container.textContent.slice(0, 200))
      await flush(40)
    }
  }
  const click = (node) => { assert.ok(node, 'expected a control'); node.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true })) }
  const button = (label) => [...container.querySelectorAll('button')].find((node) => { const text = node.textContent.trim(); return text === label || text.endsWith(label) })
  const setEditorText = async (editor, text) => {
    await act(async () => { editor.view.dispatch({ changes: { from: 0, to: editor.view.state.doc.length, insert: text }, userEvent: 'input.type' }) })
  }
  const typeInto = async (input, value) => {
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, 'value').set
      setter.call(input, value)
      input.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
    })
  }
  const showButton = async () => {
    await act(async () => { root.render(React.createElement(Button, { sessionId: 's1' })) })
  }
  const showPanel = async () => {
    await act(async () => { root.render(React.createElement(Panel, { sessionId: 's1', matched: published.at(-1).interaction })) })
  }
  // Simulate the composer column going away and coming back (session switch, takeover) without
  // a plugin reload: the same container gets a fresh React root.
  const unmountAll = async () => {
    await act(async () => { root.unmount() })
    root = createRoot(container)
  }
  const waitComposer = async () => {
    await waitFor(() => plugin.__test.getActiveComposer() !== null && container.querySelector('[data-stet-composer-mode="edit"]'))
    return plugin.__test.getActiveComposer().editor
  }
  const cleanup = async () => { await unmountAll(); dom.window.close() }

  return { dom, stet, file, prompts, published, effects, container, plugin, unmountAll, flush, waitFor, click, button, setEditorText, typeInto, showButton, showPanel, waitComposer, cleanup,
    setConfirm: (value) => { confirmAnswer = value } }
}

test('Essay button publishes the interaction once and the panel creates one post from the file', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  assert.equal(app.published.length, 0)
  app.click(app.button('Essay'))
  await app.flush()
  assert.equal(app.published.length, 1)
  assert.equal(app.published[0].precedence({ kind: 'x' }), -1, 'below the built-in approvals (0) and questions (1/2)')
  assert.equal(app.published[0].interaction.path, ESSAY_PATH)
  assert.equal(app.dom.window.localStorage.getItem('dsh.stetEssay.lastPath'), null, 'the path is remembered only after a successful open')

  await app.showPanel()
  const editor = await app.waitComposer()
  assert.equal(app.dom.window.localStorage.getItem('dsh.stetEssay.lastPath'), JSON.stringify({ path: ESSAY_PATH }))
  assert.equal(editor.view.state.doc.toString(), '# Draft\n\nFirst paragraph.\n')
  assert.equal(app.stet.calls.filter((row) => row.method === 'createPost').length, 1, 'createPost runs exactly once')
  assert.deepEqual(app.stet.calls.find((row) => row.method === 'createPost').params, { parent_post_id: null, text: '# Draft\n\nFirst paragraph.\n' })
  const record = JSON.parse(app.dom.window.localStorage.getItem('dsh.stetEssay.postByPath'))
  assert.equal(record[ESSAY_PATH].postId, 'essay_11')
  assert.match(app.container.textContent, /Essay mode/)
  assert.match(app.container.textContent, /no unsaved edits/)
  assert.equal(app.container.querySelector('#stet-essay'), null, 'the takeover has no chat Send')
})

test('Save records the Stet change, writes the file with the loaded hash, and keeps the editor', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  assert.equal(app.button('Request feedback').disabled, false, 'the post just created from the file is a saved snapshot')

  await app.setEditorText(editor, '# Draft\n\nEdited **twice**.')
  assert.match(app.container.textContent, /Unsaved edits/)
  assert.equal(app.button('Request feedback').disabled, true, 'dirty text cannot be sent for feedback')

  // Type and immediately Save in the same tick: the written text must be the latest.
  await act(async () => {
    editor.view.dispatch({ changes: { from: editor.view.state.doc.length, insert: '!' }, userEvent: 'input.type' })
    app.container.querySelector('form.stet-composer button[type="submit"]').dispatchEvent(new app.dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  })
  await app.waitFor(() => app.file.writes.length === 1 && /Saved · Stet tx/.test(app.container.textContent))
  assert.equal(app.file.text, '# Draft\n\nEdited **twice**.!')
  assert.equal(app.file.writes[0].expectedHash, sha256('# Draft\n\nFirst paragraph.\n'))
  assert.deepEqual(app.stet.calls.filter((row) => row.method === 'updatePost').map((row) => row.params.base_tx_id), [11])
  assert.equal(app.plugin.__test.getActiveComposer().editor, editor, 'the same editor instance stays mounted after Save')
  assert.equal(editor.view.state.doc.toString(), '# Draft\n\nEdited **twice**.!', 'Save never clears the editor')
  assert.equal(app.button('Request feedback').disabled, false)
  const savedNodes = app.stet.posts[0].nodes.map((node) => node.node_id)
  assert.ok(savedNodes.length >= 2, 'the saved projection has multiple paragraph nodes')

  // Leaving the column and coming back (session switch) resumes from the kept document: no new
  // file read, no new post, the text and the cursor document are still there.
  const reads = app.file.reads
  await act(async () => { app.unmountAll() })
  await app.showPanel()
  const again = await app.waitComposer()
  assert.equal(app.file.reads, reads, 'no reload while the session stays in Essay mode')
  assert.equal(app.stet.calls.filter((row) => row.method === 'createPost').length, 1)
  assert.equal(again.view.state.doc.toString(), '# Draft\n\nEdited **twice**.!')
  assert.equal(app.published[0].live, true, 'an unmount alone never leaves Essay mode')
  // A save before the unmount refreshed the kept post: resuming and saving again keeps the
  // vault's paragraph ids instead of minting replacements for the same paragraphs.
  app.click(app.button('Save'))
  await app.waitFor(() => app.stet.calls.filter((row) => row.method === 'updatePost').length === 2)
  const secondSave = app.stet.calls.filter((row) => row.method === 'updatePost').at(-1)
  assert.deepEqual(secondSave.params.nodes.map((node) => node.node_id), savedNodes)
})

test('a CRLF file opens clean in the LF editor and Save restores its line endings', async (t) => {
  const app = await createApp({ fileText: '# Draft\r\n\r\nFirst paragraph.\r\n' })
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  assert.equal(editor.view.state.doc.toString(), '# Draft\n\nFirst paragraph.\n')
  assert.equal(app.button('Request feedback').disabled, false, 'normalising the file must not look like an edit')
  assert.doesNotMatch(app.container.textContent, /Unsaved edits/)

  await app.setEditorText(editor, '# Draft\n\nEdited paragraph.\n')
  app.click(app.button('Save'))
  await app.waitFor(() => app.file.writes.length === 1)
  assert.equal(app.file.text, '# Draft\r\n\r\nEdited paragraph.\r\n')
  assert.equal(app.file.writes[0].expectedHash, sha256('# Draft\r\n\r\nFirst paragraph.\r\n'))
})

test('Save then feedback: the prompt carries the snapshot and boundary; only the instruction is cleared', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  const input = app.container.querySelector('[data-stet-essay-feedback-input]')
  assert.ok(input)
  await app.typeInto(input, 'Focus on the opening paragraph.')
  app.click(app.button('Request feedback'))
  await app.waitFor(() => app.prompts.length === 1 && /queued/.test(app.container.textContent))
  const [{ sessionId, content, mode }] = app.prompts
  assert.equal(sessionId, 's1')
  assert.equal(mode, 'queue')
  assert.equal(content.length, 1)
  assert.equal(content[0].type, 'text')
  assert.match(content[0].text, /Stet post_id: essay_11/)
  assert.match(content[0].text, /Stet tx_id: 11/)
  assert.match(content[0].text, /Feedback focus: Focus on the opening paragraph\./)
  assert.ok(content[0].text.includes('# Draft\n\nFirst paragraph.\n'))
  assert.match(content[0].text, /Do NOT edit the essay/)
  assert.equal(input.value, '', 'the instruction field alone is cleared')
  assert.equal(app.plugin.__test.getActiveComposer().editor, editor, 'the editor stays mounted')
  assert.equal(app.stet.calls.some((row) => row.method === 'createPost' && row.params.parent_post_id !== null), false)
  assert.equal(app.file.writes.length, 0, 'feedback never writes the file')
})

test('feedback refuses when the session prompt service is missing or refuses, and never fakes success', async (t) => {
  const app = await createApp({ noSessions: true })
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  await app.waitComposer()
  app.click(app.button('Request feedback'))
  await app.waitFor(() => /no session prompt service/.test(app.container.textContent))
  assert.equal(app.prompts.length, 0)

  const refused = await createApp({ promptResult: { ok: false, error: { message: 'session is busy' } } })
  t.after(() => refused.cleanup())
  await refused.showButton()
  refused.click(refused.button('Essay'))
  await refused.showPanel()
  await refused.waitComposer()
  await refused.typeInto(refused.container.querySelector('[data-stet-essay-feedback-input]'), 'keep me')
  refused.click(refused.button('Request feedback'))
  await refused.waitFor(() => /Feedback request failed: session is busy/.test(refused.container.textContent))
  assert.equal(refused.container.querySelector('[data-stet-essay-feedback-input]').value, 'keep me', 'a failed send keeps the instruction')
})

test('a file changed outside the app is never overwritten: the Stet save is kept and the conflict is shown', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  await app.setEditorText(editor, 'edited in app')
  app.file.text = 'edited elsewhere'
  app.click(app.button('Save'))
  await app.waitFor(() => /NOT written: the file changed on disk/.test(app.container.textContent))
  assert.equal(app.file.text, 'edited elsewhere')
  assert.equal(app.file.writes.length, 1, 'no retry over the conflict')
  assert.equal(app.stet.calls.filter((row) => row.method === 'updatePost').length, 1)
  assert.equal(editor.view.state.doc.toString(), 'edited in app')
  assert.match(app.container.textContent, /Saved to Stet \(tx 12\)/)
  const record = JSON.parse(app.dom.window.localStorage.getItem('dsh.stetEssay.postByPath'))
  assert.equal(record[ESSAY_PATH].sha256, sha256('# Draft\n\nFirst paragraph.\n'), 'the stored hash is not advanced on a failed write')
  app.setConfirm(false)
  app.click(app.button('Close essay'))
  await app.flush()
  assert.equal(app.published[0].live, true, 'a Stet-only save is not treated as fully saved')
  app.setConfirm(true)
})

test('reopening an unchanged file edits from the post without creating another post; a changed file is synced into it', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  await app.setEditorText(editor, 'saved in app')
  app.click(app.button('Save'))
  await app.waitFor(() => app.file.writes.length === 1)
  await app.waitFor(() => /Saved · Stet tx/.test(app.container.textContent))
  app.click(app.button('Close essay'))
  await app.flush()
  assert.equal(app.published[0].live, false, 'closing unpublishes the pending interaction')

  // Open again: the remembered path is reused (prompt is never consulted again) and no post is created.
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const reopened = await app.waitComposer()
  assert.equal(app.dom.window.localStorage.getItem('dsh.stetEssay.lastPath'), JSON.stringify({ path: ESSAY_PATH }))
  assert.equal(app.stet.calls.filter((row) => row.method === 'createPost').length, 1, 'never a post per open')
  assert.equal(reopened.view.state.doc.toString(), 'saved in app')
  assert.equal(app.stet.calls.filter((row) => row.method === 'updatePost').length, 1, 'an unchanged file does not sync')

  // Edit the file elsewhere, close, reopen: the file wins and is recorded as a new change.
  app.click(app.button('Close essay'))
  await app.flush()
  app.file.text = 'changed outside'
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const synced = await app.waitComposer()
  assert.equal(synced.view.state.doc.toString(), 'changed outside')
  const sync = app.stet.calls.filter((row) => row.method === 'updatePost').at(-1)
  assert.equal(sync.params.text, 'changed outside')
  assert.match(app.container.textContent, /changed outside Stet/)
})

test('closing with unsaved edits asks first; declining keeps the editor, confirming leaves the mode', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  await app.showPanel()
  const editor = await app.waitComposer()
  await app.setEditorText(editor, 'unsaved work')
  app.setConfirm(false)
  app.click(app.button('Close essay'))
  await app.flush()
  assert.equal(app.published[0].live, true)
  assert.equal(editor.view.state.doc.toString(), 'unsaved work')
  app.setConfirm(true)
  app.click(app.button('Close essay'))
  await app.flush()
  assert.equal(app.published[0].live, false)
})

test('plugin disposal leaves Essay mode in every session', async (t) => {
  const app = await createApp()
  t.after(() => app.cleanup())
  await app.showButton()
  app.click(app.button('Essay'))
  assert.equal(app.published[0].live, true)
  app.effects.find((row) => row.label === 'stet: essay mode').cleanup()
  assert.equal(app.published[0].live, false)
})
