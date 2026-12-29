// @vitest-environment jsdom
// The v8 Field composer, driven through a real React tree in jsdom against a fake `/api/stet-v8`
// that mirrors the daemon contract: create document -> draft under a node -> save & settle ->
// the draft becomes an immutable child node and leaves the scratchpad; discard drops a draft
// without minting anything; reader mode hides every write control.

import { act } from 'react'
import React from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'

import { createV8FieldPanel, FIELD_API } from './v8-panel.js'

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function node(id, extra = {}) {
  return {
    id,
    kind: 'block',
    author_pubkey: 'aa'.repeat(32),
    author_role: 'human',
    parent_id: null,
    span_start: null,
    span_end: null,
    content: '',
    visibility: 'staged',
    publish_after: null,
    meta_json: '{}',
    created_at: 1000,
    ...extra,
  }
}

/** A fake daemon with the same shapes the real `stet-vaultd` answers (see tests/v8-cutover.test.mjs). */
function fakeVault() {
  const state = { author_pubkey: 'aa'.repeat(32), schema_version: 8, nodes: [], arrows: [], live_projections: [] }
  const calls = []
  let seq = 0
  const now = () => 2000 + (seq += 1)
  const methods = {
    field_state: () => JSON.parse(JSON.stringify(state)),
    create_document({ text }) {
      if (typeof text !== 'string' || text.trim() === '') throw Object.assign(new Error('text must be a non-empty string'), { code: 'invalid_params' })
      const minted = node(`n_doc${seq}`, { content: text.trim(), meta_json: JSON.stringify({ head_hash: '', heads: [], ui_state: 'canon' }), created_at: now() })
      state.nodes.push(minted)
      return minted
    },
    upsert_live_projection({ doc_id, block_id, content }) {
      if (!state.nodes.some((row) => row.id === doc_id)) throw Object.assign(new Error(`post not found: ${doc_id}`), { code: 'not_found' })
      const row = { doc_id, block_id, kind: 'paragraph', content, head_hash: 'f'.repeat(64), updated_at: now() }
      state.live_projections = state.live_projections.filter((live) => !(live.doc_id === doc_id && live.block_id === block_id))
      state.live_projections.push(row)
      return row
    },
    settle_live_projections({ doc_id, block_ids }) {
      const rows = state.live_projections.filter((live) => live.doc_id === doc_id && (block_ids.length === 0 || block_ids.includes(live.block_id)))
      const settled = rows.map((row) => {
        const minted = node(`n_${row.block_id}${seq}`, { parent_id: doc_id, content: row.content, meta_json: JSON.stringify({ head_hash: 'e'.repeat(64), heads: ['f'.repeat(64)], settled_from: { doc_id, block_id: row.block_id } }), created_at: now() })
        const arrow = { id: `a_${row.block_id}${seq}`, source_id: doc_id, target_id: minted.id, role: 'structural', type: 'contains', status: 'canon' }
        state.nodes.push(minted)
        state.arrows.push(arrow)
        return { block_id: row.block_id, node_id: minted.id, arrow_id: arrow.id, projection_head_hash: row.head_hash, head_hash: 'e'.repeat(64), heads: ['f'.repeat(64)] }
      })
      state.live_projections = state.live_projections.filter((live) => live.doc_id !== doc_id || !rows.some((row) => row.block_id === live.block_id))
      return { doc_id, settled, remaining: state.live_projections.filter((live) => live.doc_id === doc_id).length }
    },
    delete_live_projection({ doc_id, block_id }) {
      const before = state.live_projections.length
      state.live_projections = state.live_projections.filter((live) => !(live.doc_id === doc_id && live.block_id === block_id))
      return { doc_id, block_id, deleted: state.live_projections.length !== before }
    },
  }
  const fetchImpl = async (url, init) => {
    if (url !== FIELD_API) throw new Error(`unexpected url ${url}`)
    const { method, params } = JSON.parse(init.body)
    calls.push({ method, params })
    const handler = methods[method]
    if (!handler) return { ok: true, status: 200, json: async () => ({ ok: false, error: { code: 'unknown_method', message: `Unknown v8 Field method: ${method}` } }) }
    // The handler runs eagerly, like the daemon does before it answers the socket.
    let envelope
    try {
      envelope = { ok: true, value: handler(params) }
    } catch (error) {
      envelope = { ok: false, error: { code: error.code || 'internal', message: error.message } }
    }
    const body = envelope
    return { ok: true, status: 200, json: async () => JSON.parse(JSON.stringify(body)) }
  }
  return { state, calls, fetchImpl }
}

function setValue(element, value) {
  const proto = element instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype
  Object.getOwnPropertyDescriptor(proto, 'value').set.call(element, value)
  element.dispatchEvent(new Event('input', { bubbles: true }))
}

function buttonByText(container, text) {
  return [...container.querySelectorAll('button')].find((button) => button.textContent.trim() === text)
}

let container = null
let root = null

async function render(ui) {
  container = document.createElement('div')
  document.body.appendChild(container)
  root = createRoot(container)
  await act(async () => { root.render(ui) })
  await act(async () => { await Promise.resolve() })
}

beforeEach(() => {
  container = null
  root = null
})

afterEach(async () => {
  if (root !== null) await act(async () => root.unmount())
  if (container !== null) container.remove()
})

describe('v8 Field composer', () => {
  it('creates a document, drafts under it, saves and settles the draft into an immutable child', async () => {
    const vault = fakeVault()
    const V8FieldPage = createV8FieldPanel(React)
    const originalFetch = globalThis.fetch
    globalThis.fetch = vault.fetchImpl
    try {
      await render(React.createElement(V8FieldPage, { initialTab: 'field' }))
      expect(container.textContent).toMatch(/No nodes yet/)

      // New document -> create_document
      await act(async () => { setValue(container.querySelector('[data-stet-v8-new-document]'), 'Cutover document') })
      await act(async () => { container.querySelector('form.stet-v8-newDoc').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      expect(vault.calls.map((call) => call.method)).toEqual(['field_state', 'create_document', 'field_state'])
      expect(vault.calls[1].params).toEqual({ text: 'Cutover document', visibility: 'public' })
      const docId = vault.state.nodes[0].id
      expect(container.querySelector(`[data-node-id="${docId}"]`).textContent).toContain('Cutover document')
      expect(container.textContent).toMatch(/Created document/)

      // Draft under the document -> a textarea bound to the `draft` block
      await act(async () => { buttonByText(container, 'Draft under this node').click() })
      const textarea = container.querySelector(`[data-stet-v8-draft-input="${docId}"]`)
      expect(textarea).toBeTruthy()
      expect(buttonByText(container, 'Save draft').disabled).toBe(true, 'an empty draft cannot be saved')
      await act(async () => { setValue(textarea, 'A drafted paragraph.') })
      expect(buttonByText(container, 'Save draft').disabled).toBe(false)

      // Save & settle -> atomic upsert then settle under one lock; the draft becomes a child node and leaves the scratchpad
      await act(async () => { buttonByText(container, 'Save & settle').click() })
      const methods = vault.calls.map((call) => call.method)
      expect(methods.slice(-3)).toEqual(['upsert_live_projection', 'settle_live_projections', 'field_state'])
      const upsert = vault.calls.find((call) => call.method === 'upsert_live_projection').params
      expect(upsert).toEqual({ doc_id: docId, block_id: 'draft', kind: 'paragraph', content: 'A drafted paragraph.' })
      const settle = vault.calls.find((call) => call.method === 'settle_live_projections').params
      expect(settle).toEqual({ doc_id: docId, block_ids: ['draft'] })
      expect(vault.state.nodes).toHaveLength(2)
      const child = vault.state.nodes.find((row) => row.parent_id === docId)
      expect(child.content).toBe('A drafted paragraph.')
      expect(vault.state.arrows).toHaveLength(1)
      expect(vault.state.live_projections).toHaveLength(0)
      expect(container.querySelector(`[data-node-id="${docId}"] [data-node-id="${child.id}"]`).textContent).toContain('A drafted paragraph.')
      expect(container.querySelector('[data-stet-v8-draft-input]')).toBeNull()
      expect(container.textContent).toMatch(/Settled 1 block into immutable node/)

      // Settled content is never editable in place: the child offers a draft, not an edit box.
      expect(container.querySelector(`[data-node-id="${child.id}"] textarea`)).toBeNull()
      expect(buttonByText(container, 'Close draft')).toBeUndefined()
    } finally {
      globalThis.fetch = originalFetch
    }
  })

  it('keeps a saved draft on the scratchpad and lets it be settled or discarded from its card', async () => {
    const vault = fakeVault()
    vault.state.nodes.push(node('doc', { content: 'Existing document' }))
    vault.state.live_projections.push({ doc_id: 'doc', block_id: 'n_0', kind: 'paragraph', content: 'Migrated block', head_hash: 'a'.repeat(64), updated_at: 10 })
    const V8FieldPage = createV8FieldPanel(React)
    const originalFetch = globalThis.fetch
    globalThis.fetch = vault.fetchImpl
    try {
      await render(React.createElement(V8FieldPage, { initialTab: 'field' }))
      const draftCard = container.querySelector('[data-stet-v8-draft="doc:n_0"]')
      expect(draftCard.textContent).toContain('Migrated block')

      // Draft under the node, save only: the scratchpad keeps the unsaved draft block too.
      await act(async () => { buttonByText(container, 'Draft under this node').click() })
      await act(async () => { setValue(container.querySelector('[data-stet-v8-draft-input="doc"]'), 'Unsettled text') })
      await act(async () => { buttonByText(container, 'Save draft').click() })
      expect(vault.state.live_projections.map((row) => row.block_id).sort()).toEqual(['draft', 'n_0'])
      expect(container.querySelector('[data-stet-v8-draft="doc:draft"]').textContent).toContain('Unsettled text')

      // Discard the migrated block: nothing is minted.
      await act(async () => { [...draftCard.querySelectorAll('button')].find((button) => button.textContent.trim() === 'Discard').click() })
      const discard = vault.calls.find((call) => call.method === 'delete_live_projection')
      expect(discard.params).toEqual({ doc_id: 'doc', block_id: 'n_0' })
      expect(vault.state.nodes).toHaveLength(1)
      expect(vault.state.live_projections.map((row) => row.block_id)).toEqual(['draft'])

      // Settle everything left under the document from the card button.
      await act(async () => { buttonByText(container, 'Settle 1 draft').click() })
      expect(vault.calls.find((call) => call.method === 'settle_live_projections').params).toEqual({ doc_id: 'doc', block_ids: ['draft'] })
      expect(vault.state.nodes).toHaveLength(2)
      expect(vault.state.live_projections).toHaveLength(0)
    } finally {
      globalThis.fetch = originalFetch
    }
  })

  it('surfaces host refusals in the error box and keeps the panel usable', async () => {
    const vault = fakeVault()
    const V8FieldPage = createV8FieldPanel(React)
    const originalFetch = globalThis.fetch
    globalThis.fetch = vault.fetchImpl
    try {
      await render(React.createElement(V8FieldPage, { initialTab: 'field' }))
      await act(async () => { setValue(container.querySelector('[data-stet-v8-new-document]'), '   ') })
      expect(buttonByText(container, 'Create document').disabled).toBe(true)
      await act(async () => { setValue(container.querySelector('[data-stet-v8-new-document]'), 'Valid') })
      await act(async () => { container.querySelector('form.stet-v8-newDoc').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      const docId = vault.state.nodes[0].id
      // Draft under a node, then make the host refuse the save (the node "vanished").
      await act(async () => { buttonByText(container, 'Draft under this node').click() })
      await act(async () => { setValue(container.querySelector(`[data-stet-v8-draft-input="${docId}"]`), 'text') })
      vault.state.nodes.splice(0, 1)
      await act(async () => { buttonByText(container, 'Save draft').click() })
      const alert = container.querySelector('[role="alert"]')
      expect(alert.textContent).toMatch(/post not found/)
      expect(container.querySelector('[data-stet-v8-field]')).toBeTruthy()
      expect(buttonByText(container, 'Save draft').disabled).toBe(false, 'the composer is still usable after a refusal')
    } finally {
      globalThis.fetch = originalFetch
    }
  })

  it('reader mode hides every write control and keeps settled content readable', async () => {
    const vault = fakeVault()
    vault.state.nodes.push(node('doc', { content: 'Document' }), node('kid', { parent_id: 'doc', content: 'Child' }))
    vault.state.live_projections.push({ doc_id: 'doc', block_id: 'draft', kind: 'paragraph', content: 'Draft', head_hash: 'a'.repeat(64), updated_at: 10 })
    const V8FieldPage = createV8FieldPanel(React)
    const originalFetch = globalThis.fetch
    globalThis.fetch = vault.fetchImpl
    try {
      await render(React.createElement(V8FieldPage, { initialTab: 'field' }))
      await act(async () => { buttonByText(container, 'Reader Mode').click() })
      expect(container.querySelector('[data-stet-v8-new-document]')).toBeNull()
      expect(container.querySelector('.stet-v8-newDoc')).toBeNull()
      expect([...container.querySelectorAll('button')].map((button) => button.textContent.trim()).join('|')).not.toMatch(/Draft under this node|Settle|Discard/)
      expect(container.textContent).toContain('Child')
      expect(container.textContent).toContain('Draft')
      expect(vault.calls.map((call) => call.method)).toEqual(['field_state'])
    } finally {
      globalThis.fetch = originalFetch
    }
  })
})
