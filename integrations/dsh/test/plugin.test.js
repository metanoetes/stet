// Boots the plugin the way Cordis does — `apply(ctx, config)` — against a registry stub, then calls every tool.
// This is the seam check: it proves the module registers the tools the harness will show the model, and that each
// tool answers from a real trace file.

import assert from 'node:assert/strict'
import { join } from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

import { apply, Config, inject, name } from '../index.js'

const here = fileURLToPath(new URL('.', import.meta.url))
process.env.STET_TRACE = join(here, 'fixtures', 'trace.json')

function boot(configOverrides = {}) {
  const defs = new Map()
  const ctx = { tools: { register: (def) => defs.set(def.name, def) } }
  apply(ctx, Config(configOverrides))
  return defs
}

test('the module declares its harness contract', () => {
  assert.equal(name, 'stet')
  assert.deepEqual(inject, ['tools'])
  assert.equal(Config({}).maxChars, 24000)
})

test('all six tools register under the stet_ prefix', () => {
  const defs = boot()
  assert.deepEqual(
    [...defs.keys()].sort(),
    ['stet_bursts', 'stet_document', 'stet_lineage', 'stet_proposals', 'stet_status', 'stet_taste'],
  )
  for (const def of defs.values()) assert.ok(def.description.length > 40, `${def.name} needs a real description`)
})

test('every tool answers from the trace and renders markdown', async () => {
  const defs = boot()
  const cases = [
    ['stet_status', {}],
    ['stet_document', {}],
    ['stet_document', { nodeId: 'n_0k3a1b2c3d4e' }],
    ['stet_lineage', {}],
    ['stet_bursts', {}],
    ['stet_bursts', { highFrictionOnly: false }],
    ['stet_taste', {}],
    ['stet_proposals', {}],
    ['stet_proposals', { pendingOnly: true }],
  ]
  for (const [tool, args] of cases) {
    const value = await defs.get(tool).execute(args, { signal: new AbortController().signal })
    assert.equal(typeof value.markdown, 'string', `${tool} markdown`)
    assert.ok(value.markdown.length > 20, `${tool} returned too little: ${JSON.stringify(value.markdown)}`)
    assert.ok('data' in value, `${tool} data`)
    const content = defs.get(tool).output.render(args, value)
    assert.equal(content[0].type, 'text')
    assert.equal(content[0].text, value.markdown)
  }
})

test('stet_status reports the document and the history size', async () => {
  const defs = boot()
  const value = await defs.get('stet_status').execute({}, { signal: new AbortController().signal })
  assert.equal(value.data.available, true)
  assert.equal(value.data.summary.title, 'The Quiet Part')
  assert.match(value.markdown, /paragraphs: 4/)
})

test('an absent trace fails with instructions, not a stack trace', async () => {
  const defs = boot({ tracePath: '/nonexistent/trace.json' })
  const status = await defs.get('stet_status').execute({}, { signal: new AbortController().signal })
  assert.equal(status.data.available, false)
  await assert.rejects(defs.get('stet_document').execute({}, { signal: new AbortController().signal }), /Export trace for the harness/)
})
