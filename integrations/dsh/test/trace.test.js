import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  defaultTracePath,
  loadTrace,
  parseTrace,
  renderBursts,
  renderDocument,
  renderLineage,
  renderProposals,
  renderTaste,
  resolveTracePath,
  summarize,
  TraceError,
} from '../lib/trace.js'

const here = fileURLToPath(new URL('.', import.meta.url))
const fixturePath = join(here, 'fixtures', 'trace.json')
const fixture = JSON.parse(await readFile(fixturePath, 'utf8'))

test('parseTrace accepts stet.trace/1 and normalises missing collections to arrays', () => {
  const trace = parseTrace({ format: 'stet.trace/1', doc: { title: 'x' } })
  assert.deepEqual(trace.paragraphs, [])
  assert.deepEqual(trace.proposals, [])
  assert.deepEqual(trace.taste, {})
})

test('parseTrace refuses another format and bad JSON with an actionable message', () => {
  assert.throws(() => parseTrace({ format: 'stet.trace/2' }), /unsupported trace format/)
  assert.throws(() => parseTrace('{not json'), (e) => e instanceof TraceError && e.code === 'BAD_JSON')
})

test('resolveTracePath: config beats STET_TRACE beats the app-data default', () => {
  assert.equal(resolveTracePath({ tracePath: '/tmp/a.json' }, { STET_TRACE: '/tmp/b.json' }), '/tmp/a.json')
  assert.equal(resolveTracePath({}, { STET_TRACE: '/tmp/b.json' }), '/tmp/b.json')
  assert.equal(resolveTracePath({}, {}), defaultTracePath())
  assert.match(defaultTracePath(), /us\.chiasm\.stet\/trace\/current\.json$/)
})

test('loadTrace on a missing file explains how to export one', async () => {
  await assert.rejects(loadTrace('/nonexistent/stet/trace.json'), (e) => {
    assert.equal(e.code, 'NO_TRACE')
    assert.match(e.message, /Export trace for the harness/)
    return true
  })
})

test('renderDocument carries anchors and history tags, and narrows to one paragraph', async () => {
  const { trace } = await loadTrace(fixturePath)
  const all = renderDocument(trace)
  assert.match(all, /# The Quiet Part/)
  assert.match(all, /\[n_0k3a1b2c3d4e\] · 3 bursts, 1 high-friction/)
  assert.match(all, /\[n_3b6d4e5f6071\] · .*deleted/)
  const one = renderDocument(trace, { nodeId: 'n_1f4b2c3d4e5f' })
  assert.match(one, /n_1f4b2c3d4e5f/)
  assert.doesNotMatch(one, /n_3b6d4e5f6071/)
})

test('renderDocument on an unknown anchor lists the known ones', async () => {
  const { trace } = await loadTrace(fixturePath)
  assert.throws(() => renderDocument(trace, { nodeId: 'n_zzz' }), /Known anchors: n_0k3a1b2c3d4e/)
})

test('renderDocument clips at maxChars', async () => {
  const { trace } = await loadTrace(fixturePath)
  const clipped = renderDocument(trace, { maxChars: 40 })
  assert.ok(clipped.length < 200, clipped)
  assert.match(clipped, /more characters/)
})

test('renderLineage shows classification, intent, and the AI involvement verdict', async () => {
  const { trace } = await loadTrace(fixturePath)
  const out = renderLineage(trace)
  assert.match(out, /abandoned_branch · rejected_ai_suggestion/)
  assert.match(out, /Replace a stated sentimental object/)
  assert.match(out, /structural_cut/)
  assert.equal(renderLineage(trace, { nodeId: 'n_2a5c3d4e5f60' }), 'No lineage recorded for n_2a5c3d4e5f60.')
})

test('renderBursts defaults to high-friction only and can list everything', async () => {
  const { trace } = await loadTrace(fixturePath)
  const hot = renderBursts(trace)
  assert.match(hot, /n_3b6d4e5f6071/)
  assert.doesNotMatch(hot, /tx 10–13/, 'the enter-closed low-friction burst is filtered by default')
  const everything = renderBursts(trace, { highFrictionOnly: false })
  assert.match(everything, /tx 10–13/)
})

test('renderProposals reads the author verdict, including the rewrite they chose', async () => {
  const { trace } = await loadTrace(fixturePath)
  const out = renderProposals(trace)
  assert.match(out, /dismissed/)
  assert.match(out, /accepted after the author rewrote it as/)
  assert.match(out, /pending/)
  const pending = renderProposals(trace, { pendingOnly: true })
  assert.match(pending, /pr_03|pending/)
  assert.doesNotMatch(pending, /dismissed/)
})

test('renderTaste surfaces rules as binding constraints', async () => {
  const { trace } = await loadTrace(fixturePath)
  const out = renderTaste(trace)
  assert.match(out, /Author rules \(binding\)/)
  assert.match(out, /No em-dashes in dialogue\./)
  assert.match(out, /Dislikes the word 'specific'/)
})

test('summarize counts what the status tool reports', async () => {
  const { trace } = await loadTrace(fixturePath)
  const s = summarize(trace)
  assert.equal(s.paragraphs, 4)
  assert.equal(s.alive_paragraphs, 3)
  assert.equal(s.high_friction_bursts, 2)
  assert.equal(s.lineages, 2)
  assert.equal(s.proposals, 3)
  assert.equal(s.pending_proposals, 1)
  assert.equal(s.author_rules, 2)
})
