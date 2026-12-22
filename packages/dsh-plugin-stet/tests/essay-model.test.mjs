// Essay mode's browser-side model: entry planning, the feedback prompt, the session controller and
// the pure chain selector. Pure functions only — no React, no DOM at import time.
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  ESSAY_INTERACTION_KIND,
  buildFeedbackPrompt,
  createEssayController,
  createEssayStore,
  createJsonCaller,
  isDirty,
  planEssayEntry,
  selectEssayComposer,
} from '../src/essay-model.js'

function fakeStorage(initial = {}) {
  const data = new Map(Object.entries(initial))
  return {
    getItem: (key) => (data.has(key) ? data.get(key) : null),
    setItem: (key, value) => { data.set(key, String(value)) },
    removeItem: (key) => { data.delete(key) },
    dump: () => Object.fromEntries(data),
  }
}

test('the store remembers the last path and one post per path, tolerating a missing storage', () => {
  const storage = fakeStorage()
  const store = createEssayStore(storage)
  assert.equal(store.lastPath(), null)
  assert.equal(store.record('/x/a.md'), null)

  assert.equal(store.rememberPath('/x/a.md'), true)
  assert.equal(store.lastPath(), '/x/a.md')
  assert.equal(store.rememberRecord('/x/a.md', { postId: 'p1', sha256: 'h1' }), true)
  assert.deepEqual(store.record('/x/a.md'), { postId: 'p1', sha256: 'h1' })
  assert.equal(store.record('/x/b.md'), null)

  const reopened = createEssayStore(storage)
  assert.equal(reopened.lastPath(), '/x/a.md', 'the mapping survives a reload')
  assert.deepEqual(reopened.record('/x/a.md'), { postId: 'p1', sha256: 'h1' })
  reopened.rememberRecord('/x/a.md', { postId: 'p1', sha256: 'h2' })
  assert.equal(reopened.record('/x/a.md').sha256, 'h2', 'the hash is replaced, not appended')
  assert.equal(reopened.forgetPost('/x/a.md'), true)
  assert.equal(reopened.record('/x/a.md'), null)

  const none = createEssayStore(null)
  assert.equal(none.rememberPath('/x/a.md'), false)
  assert.equal(none.lastPath(), null)
  const broken = createEssayStore({ getItem: () => '{not json', setItem: () => { throw new Error('QuotaExceeded') } })
  assert.equal(broken.lastPath(), null)
  assert.equal(broken.rememberRecord('/x/a.md', { postId: 'p', sha256: 'h' }), false)
})

test('planEssayEntry creates once, edits from the post while the file is unchanged, and syncs from the file otherwise', () => {
  const fileText = '# File\n\nfrom disk'
  const postText = '# Post\n\nfrom stet'
  const post = { post_id: 'p1', tx_id: 7 }

  // No mapping or no post: create the post exactly once from the file text.
  assert.deepEqual(planEssayEntry({ record: null, post: null, fileHash: 'h', fileText }), { action: 'create' })
  assert.deepEqual(planEssayEntry({ record: { postId: 'gone', sha256: 'h' }, post: null, fileHash: 'h', fileText }), { action: 'create' })

  // Mapping + post + unchanged file: the post text is the draft.
  assert.deepEqual(
    planEssayEntry({ record: { postId: 'p1', sha256: 'h' }, post, fileHash: 'h', fileText, postText }),
    { action: 'edit', draft: postText },
  )

  // The file changed outside the app: the file wins, against the post's current tx.
  assert.deepEqual(
    planEssayEntry({ record: { postId: 'p1', sha256: 'old' }, post, fileHash: 'h', fileText, postText }),
    { action: 'sync', draft: fileText, baseTxId: 7 },
  )
  // A mapping without a recorded hash is treated the same way (never silently clobber the file).
  assert.deepEqual(
    planEssayEntry({ record: { postId: 'p1', sha256: null }, post: { post_id: 'p1' }, fileHash: 'h', fileText }),
    { action: 'sync', draft: fileText, baseTxId: null },
  )
})

test('isDirty compares the live draft with the saved snapshot', () => {
  assert.equal(isDirty('a', 'a'), false)
  assert.equal(isDirty('a', 'b'), true)
  assert.equal(isDirty('', ''), false)
  assert.equal(isDirty(undefined, 'a'), false)
})

test('buildFeedbackPrompt includes the instruction, the identity, the snapshot and a do-not-edit boundary', () => {
  const snapshotText = '# My essay\n\nFirst paragraph.\n\n```code```'
  const prompt = buildFeedbackPrompt({
    instruction: '  Focus on the opening.  ',
    path: '/home/me/essays/my-essay.md',
    title: 'My essay',
    postId: 'post_123',
    txId: 42,
    snapshotText,
  })
  assert.match(prompt, /Feedback focus: Focus on the opening\./)
  assert.match(prompt, /Essay: My essay/)
  assert.match(prompt, /File: \/home\/me\/essays\/my-essay\.md/)
  assert.match(prompt, /Stet post_id: post_123/)
  assert.match(prompt, /Stet tx_id: 42/)
  assert.ok(prompt.includes(snapshotText), 'the full snapshot text is embedded verbatim')
  assert.match(prompt, /feedback only/i)
  assert.match(prompt, /Do NOT edit the essay, the Markdown file, or the Stet post/)
  assert.match(prompt, /read-only snapshot/)

  // Without an instruction there is a sensible default; without a title the path is used.
  const bare = buildFeedbackPrompt({ path: '/x.md', postId: 'p', txId: null, snapshotText: 'body' })
  assert.match(bare, /Feedback focus: Give feedback on this essay\./)
  assert.match(bare, /Essay: \/x\.md/)
  assert.match(bare, /Stet tx_id: unknown/)

  // A request without a saved snapshot or path is a programming error, not a prompt.
  assert.throws(() => buildFeedbackPrompt({ path: '/x.md', postId: 'p', snapshotText: undefined }), /snapshot/)
  assert.throws(() => buildFeedbackPrompt({ postId: 'p', snapshotText: 't' }), /path/)
  assert.throws(() => buildFeedbackPrompt({ path: '/x.md', snapshotText: 't' }), /post id/)
})

test('the controller publishes one interaction per session, replaces it on reopen, and unpublishes on close', () => {
  const published = []
  const publish = (interaction, delegate) => {
    published.push({ interaction, delegate, live: true })
    return () => { published.find((row) => row.interaction === interaction).live = false }
  }
  const controller = createEssayController({ publish })
  assert.equal(controller.isActive('s1'), false)
  const first = controller.open('s1', '/a.md')
  assert.equal(first.kind, ESSAY_INTERACTION_KIND)
  assert.equal(first.sessionId, 's1')
  assert.equal(first.path, '/a.md')
  assert.equal(controller.isActive('s1'), true)
  assert.equal(controller.interactionFor('s1'), first)
  assert.equal(published.length, 1)

  const second = controller.open('s1', '/b.md')
  assert.notEqual(second.key, first.key, 'a replacement request uses a new key')
  assert.equal(published[0].live, false, 'the earlier interaction was unpublished')
  assert.equal(controller.interactionFor('s1'), second)

  controller.open('s2', '/c.md')
  assert.equal(published.length, 3)
  assert.equal(controller.close('s1'), true)
  assert.equal(controller.close('s1'), false)
  assert.equal(controller.isActive('s2'), true)

  // Teardown delegation leaves the mode too.
  const row = published.find((entry) => entry.interaction.path === '/c.md')
  return row.delegate().then(() => {
    assert.equal(controller.isActive('s2'), false)
    controller.open('s3', '/d.md')
    controller.dispose()
    assert.equal(published.filter((entry) => entry.live).length, 0)
  })
})

test('the controller keeps a session document while open and drops it on close; it works without a publisher', () => {
  const controller = createEssayController({})
  assert.equal(controller.open('s1', '/a.md').kind, 'stet-essay')
  assert.equal(controller.document('s1'), null)
  assert.equal(controller.stash('s1', { post: { post_id: 'p' }, draft: 'abc', savedText: 'ab', baseTxId: 3, fileHash: 'h' }), true)
  assert.deepEqual(controller.document('s1'), {
    post: { post_id: 'p' }, draft: 'abc', savedText: 'ab', baseTxId: 3, fileHash: 'h', eol: '\n', fileFailed: false,
  })
  assert.equal(controller.stash('s9', { draft: 'x' }), false, 'an unknown session is ignored')
  controller.close('s1')
  assert.equal(controller.document('s1'), null)

  const seen = []
  controller.subscribe(() => seen.push('changed'))
  controller.open('s1', '/a.md')
  controller.close('s1')
  assert.deepEqual(seen, ['changed', 'changed'])
  assert.throws(() => controller.open('', '/a.md'), /sessionId/)
  assert.throws(() => controller.open('s1', ''), /path/)
})

test('selectEssayComposer elects only this session\'s Essay interaction and is pure', () => {
  const mine = { key: 'stet-essay:s1:1', kind: 'stet-essay', sessionId: 's1', path: '/a.md' }
  assert.equal(selectEssayComposer({ sessionId: 's1', pendingInteraction: mine }), mine)
  assert.equal(selectEssayComposer({ sessionId: 's1', pendingInteraction: undefined }), null)
  assert.equal(selectEssayComposer({ sessionId: 's1', pendingInteraction: { kind: 'approval', sessionId: 's1', key: 'k' } }), null)
  assert.equal(selectEssayComposer({ sessionId: 's1', pendingInteraction: { kind: 'stet-essay', sessionId: 's2', path: '/a.md', key: 'k' } }), null)
  assert.equal(selectEssayComposer({ sessionId: 's1', pendingInteraction: { kind: 'stet-essay', sessionId: 's1', key: 'k' } }), null, 'a path is required')
  assert.equal(selectEssayComposer({ sessionId: undefined, pendingInteraction: mine }), mine, 'the framework resolves the id; an absent owner id still matches')
  assert.equal(selectEssayComposer(undefined), null)
  const owner = { sessionId: 's1', pendingInteraction: mine }
  const copy = JSON.stringify(owner)
  selectEssayComposer(owner)
  assert.equal(JSON.stringify(owner), copy, 'the selector never mutates its owner')
})

test('createJsonCaller unwraps the envelope and surfaces the host error code', async () => {
  const calls = []
  const fetchImpl = async (url, init) => {
    calls.push({ url, init })
    return { ok: true, json: async () => ({ ok: true, value: { sha256: 'abc' } }) }
  }
  const call = createJsonCaller('/api/stet-essay', fetchImpl, 'The essay route')
  assert.deepEqual(await call('read', { path: '/a.md' }), { sha256: 'abc' })
  assert.equal(calls[0].url, '/api/stet-essay')
  assert.deepEqual(JSON.parse(calls[0].init.body), { method: 'read', params: { path: '/a.md' } })
  assert.equal(calls[0].init.credentials, 'same-origin')

  const conflict = createJsonCaller('/api/stet-essay', async () => ({
    ok: true,
    json: async () => ({ ok: false, error: { code: 'file_changed', message: 'changed on disk' } }),
  }), 'The essay route')
  await assert.rejects(() => conflict('write', {}), (error) => error.code === 'file_changed' && /changed on disk/.test(error.message))

  const http = createJsonCaller('/api/stet-essay', async () => ({ ok: false, status: 503, json: async () => ({ error: { message: 'down' } }) }), 'The essay route')
  await assert.rejects(() => http('read', {}), /HTTP 503: down/)
  const offline = createJsonCaller('/api/stet-essay', async () => { throw new Error('refused') }, 'The essay route')
  await assert.rejects(() => offline('read', {}), /The essay route is unavailable\. refused/)
  const garbage = createJsonCaller('/api/stet-essay', async () => ({ ok: true, json: async () => { throw new Error('nope') } }), 'The essay route')
  await assert.rejects(() => garbage('read', {}), /unexpected response/)
})
