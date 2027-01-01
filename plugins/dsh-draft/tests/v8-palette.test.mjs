// Tests for Surface 1: Bottom-Left Workbench Portal & Vault-Global Essay Palette (`src/v8-palette.js`).
//
// Exercises:
// - Vault-global essay creation (`+ New` -> `create_document` + `save_essay_draft`, zero path prompt),
//   tab switching, unpinning (`×`) without deleting from vault, and reopening from `▾ All (N)`.
// - Real CodeMirror 6 + Automerge 3.5.0 + `@stet/pulse` editor via the built `client.js` bundle in
//   `v8` mode, debounced autosave (`save_essay_draft` preserving `block_id`), `@stet/pulse` batch
//   flushing to `ingest_v8_pulse`, Visibility pill (`set_visibility`), optional `.md ⇄` file mirror
//   (`/api/stet-essay` with `file_changed` protection), and non-destructive `Settle` (`settle_edition`)
//   keeping the editor mounted and editable!
// - Inline `v8` Margin Cards (`resolve_margin_card` Accept / Modify / Dismiss updating live CM6 blocks).
// - Explicit Seam Bridge (`↑ Quote selection to prompt` & `📎 Attach essay to prompt`) formatting
//   with `doc_id`, `block_id`, `anchor_tx_id` (`projection.updated_at`), and inserting into
//   `[data-composer-seat] [data-composer-input]`.
// - Portal into `[data-stet-workbench-host]` with zero `conversation.composer` takeover, plus
//   fallback `[✎ Palette (N)]` inline dock when `[data-stet-workbench-host]` is absent.

import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import test from 'node:test'
import { fileURLToPath, pathToFileURL } from 'node:url'
import vm from 'node:vm'

import {
  HEAD_PROMPTER_GUARDRAIL,
  PALETTE_AUTO_OPENED_KEY,
  STET_BURST_MAP_TAB_ID,
  STET_BURST_MAP_TAB_KIND,
  STET_DRAFT_TAB_ID,
  STET_DRAFT_TAB_KIND,
  buildEssayGhostModel,
  createPaletteStore,
  createV8Palette,
  formatHeadPrompterRef,
  insertIntoHeadPrompter,
  makeDraftTabKey,
} from '../src/v8-palette.js'
import { buildParagraphMarginAttachments } from '../../../packages/ui-shared/src/v8-field.js'
import { createHeadModeStore, HEAD_MODE_V8 } from '../../../packages/ui-shared/src/head-mode.js'

const require = createRequire(import.meta.url)
const { JSDOM } = require('jsdom')
const React = require('react')
const ReactDOM = require('react-dom')
const { act } = React

const clientPath = fileURLToPath(new URL('../client.js', import.meta.url))
const bundleSource = readFileSync(clientPath, 'utf8')
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
const sha256 = (text) => createHash('sha256').update(text).digest('hex')

function createMockV8Vault() {
  let seq = 100
  const tick = () => (seq += 1)
  const state = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [],
    arrows: [],
    live_projections: [],
    margin_cards: [],
    delegations: [],
    attestations: [],
  }
  const calls = []
  const pulseBatches = []
  let activeCompositionId = null
  let agentRevision = 0
  const files = new Map([
    ['/Users/me/notes/essay.md', '# Linked File\n\nBody on disk.\n'],
  ])

  const automergeBlobs = new Map()
  const methods = {
    field_state: () => JSON.parse(JSON.stringify(state)),
    composition_sync: () => ({
      active_doc_id: activeCompositionId,
      agent_revision: agentRevision,
    }),
    set_active_composition({ doc_id }) {
      activeCompositionId = doc_id
      const doc = state.nodes.find((n) => n.id === doc_id)
      if (doc) {
        const prev = JSON.parse(doc.local_meta_json || '{}')
        doc.local_meta_json = JSON.stringify({ ...prev, last_active_at: 1700000000000 + tick() })
      }
      return {
        doc_id,
        active_doc_id: activeCompositionId,
        agent_revision: agentRevision,
      }
    },
    create_document({ text, kind = 'block', visibility = 'staged', local_meta = {} }) {
      const id = `doc_${tick()}`
      const node = {
        id,
        kind,
        author_pubkey: state.author_pubkey,
        author_role: 'human',
        parent_id: null,
        span_start: null,
        span_end: null,
        content: text,
        visibility,
        publish_after: null,
        meta_json: JSON.stringify({}),
        local_meta_json: JSON.stringify(local_meta),
        created_at: 1700000000000 + tick(),
        author_sig: 'bb'.repeat(64),
      }
      state.nodes.push(node)
      return JSON.parse(JSON.stringify(node))
    },
    save_essay_draft({ doc_id, blocks = [], head_hash, automerge_doc_base64, local_meta }) {
      const doc = state.nodes.find((n) => n.id === doc_id)
      if (!doc) throw Object.assign(new Error(`doc not found: ${doc_id}`), { code: 'not_found' })
      const updatedAt = 1700000000000 + tick()
      const computedHead = head_hash || sha256(JSON.stringify(blocks))
      if (typeof automerge_doc_base64 === 'string' && automerge_doc_base64) {
        automergeBlobs.set(doc_id, { automerge_doc_base64, head_hash: computedHead })
      }
      state.live_projections = state.live_projections.filter((p) => p.doc_id !== doc_id)
      const savedBlocks = blocks.map((b, index) => ({
        doc_id,
        block_id: b.block_id || `b_${index}`,
        ordinal: b.ordinal ?? index,
        kind: b.kind || 'paragraph',
        content: b.content ?? '',
        head_hash: computedHead,
        updated_at: updatedAt,
      }))
      state.live_projections.push(...savedBlocks)
      doc.content = savedBlocks.map((b) => b.content).join('\n\n')
      if (local_meta && typeof local_meta === 'object') {
        const prev = JSON.parse(doc.local_meta_json || '{}')
        doc.local_meta_json = JSON.stringify({ ...prev, ...local_meta })
      }
      return {
        doc_id,
        head_hash: computedHead,
        updated_at: updatedAt,
        blocks: JSON.parse(JSON.stringify(savedBlocks)),
      }
    },
    load_essay_automerge({ doc_id }) {
      const found = automergeBlobs.get(doc_id)
      return {
        doc_id,
        automerge_doc_base64: found ? found.automerge_doc_base64 : null,
        head_hash: found ? found.head_hash : null,
      }
    },
    set_off_the_record({ doc_id, enabled }) {
      const doc = state.nodes.find((n) => n.id === doc_id)
      if (!doc) throw Object.assign(new Error(`doc not found: ${doc_id}`), { code: 'not_found' })
      const prev = JSON.parse(doc.local_meta_json || '{}')
      if (enabled) prev.off_the_record = true
      else delete prev.off_the_record
      doc.local_meta_json = JSON.stringify(prev)
      if (enabled) doc.visibility = 'vault_only'
      return { doc_id, off_the_record: Boolean(enabled), purged_trace_batches: 0 }
    },
    shred_scratchpad({ doc_id }) {
      const doc = state.nodes.find((n) => n.id === doc_id)
      if (!doc) throw Object.assign(new Error(`doc not found: ${doc_id}`), { code: 'not_found' })
      state.live_projections = state.live_projections.filter((p) => p.doc_id !== doc_id)
      automergeBlobs.delete(doc_id)
      doc.visibility = 'vault_only'
      doc.local_meta_json = JSON.stringify({ ui_state: 'pruned', essay: false, pinned: false, shredded: true })
      return { doc_id, wiped_blocks: 1, wiped_trace_batches: 0, shredded: true }
    },
    cite_external_source({ doc_id, block_id, quote_text, source_title, source_url, stance = 'stet:quotes' }) {
      const srcId = `src_${tick()}`
      const source_node = {
        id: srcId,
        kind: 'block',
        author_pubkey: state.author_pubkey,
        author_role: 'human',
        parent_id: null,
        content: quote_text,
        visibility: 'public',
        meta_json: JSON.stringify({ external_source: { quoted: true, title: source_title, url: source_url } }),
        local_meta_json: JSON.stringify({ external_source: true }),
        created_at: 1700000000000 + tick(),
        author_sig: 'dd'.repeat(64),
      }
      state.nodes.push(source_node)
      const arrow_id = `arr_${tick()}`
      state.arrows.push({
        id: arrow_id,
        source_id: doc_id,
        target_id: srcId,
        role: 'associative',
        type: stance,
        status: 'canon',
        weight: 1.0,
        votes: 0,
        author_pubkey: state.author_pubkey,
        valid_from: 1700000000000 + tick(),
        valid_until: null,
        meta_json: JSON.stringify({ origin: 'external_citation', block_id }),
      })
      return {
        doc_id,
        source_node,
        arrow_id,
        stance_type: stance,
        meme_node_ids: [],
        reused: false,
      }
    },
    burst_graph({ doc_id }) {
      const burstNodes = state.nodes.filter((n) => n.kind === 'snapshot' && (!doc_id || n.parent_id === doc_id))
      return {
        burst_nodes: JSON.parse(JSON.stringify(burstNodes)),
        meme_nodes: [],
        block_nodes: [],
        arrows: [],
        witnesses: [],
        dpo_pairs: state.dpo_pairs || [],
        open_burst: null,
      }
    },
    ingest_trace({ batch }) {
      pulseBatches.push(batch)
      return {
        doc_id: batch.doc_id,
        accepted_events: (batch.events || []).length,
        burst_count: pulseBatches.length,
        trace_summary: { schema: 'stet.trace.v1', burst_count: pulseBatches.length },
      }
    },
    ingest_v8_pulse({ batch }) {
      return methods.ingest_trace({ batch })
    },
    settle_edition({ doc_id }) {
      const doc = state.nodes.find((n) => n.id === doc_id)
      if (!doc) throw Object.assign(new Error(`doc not found: ${doc_id}`), { code: 'not_found' })
      const prevMeta = JSON.parse(doc.meta_json || '{}')
      const edition = (Number(prevMeta.edition) || 0) + 1
      const trace = { schema: 'stet.trace.v1', burst_count: Math.max(1, pulseBatches.length), revision_count: edition }
      doc.meta_json = JSON.stringify({ ...prevMeta, edition, trace })
      const docBlocks = state.live_projections.filter((p) => p.doc_id === doc_id)
      const minted = docBlocks.map((b) => {
        const child = {
          id: `blk_${doc_id}_e${edition}_${b.block_id}`,
          kind: 'block',
          author_pubkey: state.author_pubkey,
          author_role: 'human',
          parent_id: doc_id,
          content: b.content,
          visibility: doc.visibility,
          meta_json: JSON.stringify({ trace }),
          local_meta_json: '{}',
          created_at: 1700000000000 + tick(),
          author_sig: 'cc'.repeat(64),
        }
        state.nodes.push(child)
        return child
      })
      return {
        doc_id,
        edition,
        snapshot_id: `snap_${edition}`,
        minted_blocks: minted,
        reused_block_ids: [],
        superseded_arrow_ids: [],
        trace,
      }
    },
    set_visibility({ node_id, visibility }) {
      const doc = state.nodes.find((n) => n.id === node_id)
      if (!doc) throw Object.assign(new Error(`node not found: ${node_id}`), { code: 'not_found' })
      doc.visibility = visibility
      return JSON.parse(JSON.stringify(doc))
    },
    update_local_meta({ node_id, patch }) {
      const doc = state.nodes.find((n) => n.id === node_id)
      if (!doc) throw Object.assign(new Error(`node not found: ${node_id}`), { code: 'not_found' })
      const prev = JSON.parse(doc.local_meta_json || '{}')
      doc.local_meta_json = JSON.stringify({ ...prev, ...patch })
      return JSON.parse(JSON.stringify(doc))
    },
    resolve_margin_card({ card_id, decision, modified_text }) {
      const card = state.margin_cards.find((c) => c.card_id === card_id)
      if (!card) throw Object.assign(new Error(`card not found: ${card_id}`), { code: 'not_found' })
      card.status = decision === 'dismiss' ? 'dismissed' : 'accepted'
      card.resolved_at = 1700000000000 + tick()
      let projection = null
      if (card.action === 'INLINE_EDIT' && decision !== 'dismiss') {
        const nextContent = decision === 'modify' ? modified_text : card.body
        projection = state.live_projections.find(
          (p) => p.doc_id === card.node_id && p.block_id === card.target_block_id,
        )
        if (projection) {
          projection.content = nextContent
          projection.updated_at = 1700000000000 + tick()
        }
      }
      return {
        card: JSON.parse(JSON.stringify(card)),
        projection: projection ? JSON.parse(JSON.stringify(projection)) : null,
        dpo_pair_id: decision === 'dismiss' || decision === 'modify' ? `dpo_${tick()}` : null,
      }
    },
  }

  const fetchImpl = async (url, init) => {
    const req = JSON.parse(init.body)
    if (url === '/api/stet-essay') {
      calls.push({ route: 'essay', method: req.method, params: req.params })
      if (req.method === 'read') {
        if (!files.has(req.params.path)) {
          return {
            ok: true, status: 200,
            json: async () => ({ ok: false, error: { code: 'file_not_found', message: 'not found' } }),
          }
        }
        const text = files.get(req.params.path)
        return {
          ok: true, status: 200,
          json: async () => ({ ok: true, value: { path: req.params.path, text, sha256: sha256(text), size: text.length, mtimeMs: Date.now() } }),
        }
      }
      if (req.method === 'stat') {
        if (!files.has(req.params.path)) {
          return {
            ok: true, status: 200,
            json: async () => ({ ok: false, error: { code: 'file_not_found', message: 'not found' } }),
          }
        }
        const text = files.get(req.params.path)
        return {
          ok: true, status: 200,
          json: async () => ({ ok: true, value: { path: req.params.path, sha256: sha256(text), size: text.length, mtimeMs: Date.now() } }),
        }
      }
      if (req.method === 'create') {
        if (files.has(req.params.path)) {
          return {
            ok: true, status: 200,
            json: async () => ({ ok: false, error: { code: 'file_exists', message: 'already exists' } }),
          }
        }
        const text = String(req.params.text ?? '')
        files.set(req.params.path, text)
        return {
          ok: true, status: 200,
          json: async () => ({ ok: true, value: { path: req.params.path, text, sha256: sha256(text), size: text.length, mtimeMs: Date.now() } }),
        }
      }
      if (req.method === 'list') {
        const dir = req.params?.dir || '/workspace'
        const entries = [...files.keys()].map((p) => ({
          name: p.split('/').pop(),
          path: p,
          kind: 'file',
          size: files.get(p).length,
          mtimeMs: Date.now(),
        }))
        return {
          ok: true, status: 200,
          json: async () => ({ ok: true, value: { dir, parentDir: '/', entries } }),
        }
      }
      if (req.method === 'write') {
        const existing = files.get(req.params.path)
        if (existing !== undefined && req.params.expectedHash !== sha256(existing)) {
          return {
            ok: true, status: 200,
            json: async () => ({ ok: false, error: { code: 'file_changed', message: 'changed outside Stet' } }),
          }
        }
        files.set(req.params.path, req.params.text)
        return {
          ok: true, status: 200,
          json: async () => ({ ok: true, value: { path: req.params.path, sha256: sha256(req.params.text), size: req.params.text.length, mtimeMs: Date.now() } }),
        }
      }
    }
    assert.equal(url, '/api/stet-v8')
    calls.push({ route: 'v8', method: req.method, params: req.params })
    const handler = methods[req.method]
    if (!handler) {
      return {
        ok: true, status: 200,
        json: async () => ({ ok: false, error: { code: 'unknown_method', message: `unknown ${req.method}` } }),
      }
    }
    try {
      const value = handler(req.params || {})
      return { ok: true, status: 200, json: async () => ({ ok: true, value }) }
    } catch (err) {
      return {
        ok: true, status: 200,
        json: async () => ({ ok: false, error: { code: err.code || 'internal', message: err.message } }),
      }
    }
  }

  return {
    state,
    calls,
    pulseBatches,
    files,
    fetchImpl,
    methods,
    getActiveCompositionId: () => activeCompositionId,
    bumpAgentRevision(docId) {
      if (docId) activeCompositionId = docId
      agentRevision += 1
      return agentRevision
    },
  }
}

async function mountV8Bundle({ withWorkbenchHost = true } = {}) {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in globalThis) continue
    try { globalThis[key] = dom.window[key] } catch { /* skip */ }
  }
  const { createRoot } = require('react-dom/client')

  // Build simulated Left Column: Head Prompter `[data-composer-seat] [data-composer-input]`
  // and optional `[data-stet-workbench-host]` beneath it!
  const seat = dom.window.document.createElement('div')
  seat.setAttribute('data-composer-seat', '')
  const prompterInput = dom.window.document.createElement('div')
  prompterInput.setAttribute('data-composer-input', '')
  prompterInput.setAttribute('contenteditable', 'true')
  seat.appendChild(prompterInput)

  let workbenchHost = null
  if (withWorkbenchHost) {
    workbenchHost = dom.window.document.createElement('div')
    workbenchHost.setAttribute('data-stet-workbench-host', '')
    seat.appendChild(workbenchHost)
    dom.window.__DSH_WORKBENCH_HOST__ = workbenchHost
  }
  dom.window.document.body.appendChild(seat)

  const vault = createMockV8Vault()
  let entry = null
  dom.window.__ModuleLoader__ = { load(spec) { entry = spec } }
  dom.window.__DSH_STET_TEST__ = true
  dom.window.__DSH_STET_SYNC_MS__ = 80

  const sandbox = {
    window: dom.window,
    document: dom.window.document,
    performance: globalThis.performance,
    crypto: globalThis.crypto,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    fetch: vault.fetchImpl,
    navigator: dom.window.navigator,
    TextEncoder,
    TextDecoder,
    atob,
    btoa,
    queueMicrotask,
  }
  const vmIntrinsics = new Set(vm.runInNewContext('Object.getOwnPropertyNames(globalThis)', {}))
  for (const key of Object.getOwnPropertyNames(dom.window)) {
    if (key in sandbox || vmIntrinsics.has(key)) continue
    try { sandbox[key] = dom.window[key] } catch { /* skip */ }
  }
  sandbox.globalThis = sandbox
  vm.runInNewContext(bundleSource, sandbox, { filename: clientPath })

  const plugin = entry.factory((mod) => {
    if (mod === 'react') return React
    if (mod === 'react-dom') return ReactDOM
    throw new Error(`unexpected require(${mod})`)
  })

  const registrations = []
  const injects = []
  plugin.apply({
    slots: {
      inject(name, cb) { injects.push(name); return cb() },
      register(meta, component) { registrations.push({ meta, component }); return () => {} },
    },
    uiSession: {
      registerPendingInteraction() { return () => () => {} },
    },
  }, { v8Field: true })

  const AsideAnchor = registrations.find((r) => r.meta.name === 'conversation.chat.aside')?.component
  const InputLeft = registrations.find((r) => r.meta.name === 'conversation.input.left')?.component
  const MainPage = registrations.find((r) => r.meta.name === 'main')?.component

  const mountRootEl = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(mountRootEl)
  const root = createRoot(mountRootEl)

  await act(async () => {
    root.render(
      React.createElement(React.Fragment, null,
        AsideAnchor ? React.createElement(AsideAnchor) : null,
        InputLeft ? React.createElement(InputLeft, { sessionId: 'sess_alpha' }) : null),
    )
    await sleep(30)
  })

  const flush = async (ms = 20) => { await act(async () => { await sleep(ms) }) }
  const waitFor = async (predicate, timeoutMs = 6000) => {
    const deadline = Date.now() + timeoutMs
    while (!predicate()) {
      if (Date.now() > deadline) throw new Error('timed out waiting for v8-palette condition')
      await flush(40)
    }
  }
  const click = (el) => {
    assert.ok(el, 'expected element to click')
    el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }

  return {
    dom,
    vault,
    plugin,
    registrations,
    injects,
    seat,
    prompterInput,
    workbenchHost,
    mountRootEl,
    AsideAnchor,
    InputLeft,
    MainPage,
    root,
    flush,
    waitFor,
    click,
    async cleanup() {
      await act(async () => { root.unmount() })
      dom.window.close()
    },
  }
}

test('formatHeadPrompterRef and insertIntoHeadPrompter include exact anchor_tx_id and propose_margin_card guardrail', () => {
  const formatted = formatHeadPrompterRef({
    mode: 'quote',
    docId: 'doc_42',
    title: 'On Sovereignty',
    blockId: 'b_7',
    anchorTxId: 1766435123456,
    text: 'Every canon character is deliberately written.',
  })
  assert.ok(formatted.includes(HEAD_PROMPTER_GUARDRAIL))
  assert.match(formatted, /doc_id=doc_42/)
  assert.match(formatted, /block_id=b_7/)
  assert.match(formatted, /target_block_id=b_7/)
  assert.match(formatted, /anchor_tx_id=1766435123456/)
  assert.match(formatted, /Every canon character is deliberately written\./)

  const dom = new JSDOM('<div data-composer-seat=""><div data-composer-input="" contenteditable="true"></div></div>')
  const res = insertIntoHeadPrompter(formatted, dom.window.document, dom.window)
  assert.equal(res.ok, true)
  const input = dom.window.document.querySelector('[data-composer-input]')
  assert.ok(input.textContent.includes(HEAD_PROMPTER_GUARDRAIL))
  assert.ok(input.textContent.includes('anchor_tx_id=1766435123456'))
  dom.window.close()
})

test('createPaletteStore is vault-global, pins open tabs, unpins without deleting, and communicates Open in Palette', () => {
  const mem = new Map()
  const storage = {
    getItem: (k) => (mem.has(k) ? mem.get(k) : null),
    setItem: (k, v) => mem.set(k, v),
  }
  const store = createPaletteStore({ storage })
  store.setFieldState({
    nodes: [
      { id: 'e1', content: '# First', local_meta_json: JSON.stringify({ essay: true, pinned: true, title: 'First' }), created_at: 10 },
      { id: 'e2', content: '# Second', local_meta_json: JSON.stringify({ essay: true, pinned: true, title: 'Second' }), created_at: 20 },
      { id: 'claim_1', content: 'A standalone field claim', local_meta_json: '{}', created_at: 30 },
    ],
    arrows: [],
    live_projections: [],
  })

  let snap = store.getSnapshot()
  assert.equal(snap.essayCount, 2)
  assert.deepEqual(snap.openTabIds, ['e1', 'e2'])
  assert.equal(snap.activeDocId, 'e1')

  // Unpin e1: stays in essays list (`▾ All (2)`), removed from tab bar, e2 becomes active
  store.unpinTab('e1')
  snap = store.getSnapshot()
  assert.equal(snap.essayCount, 2)
  assert.deepEqual(snap.openTabIds, ['e2'])
  assert.equal(snap.activeDocId, 'e2')

  // Clicking "Open in Palette" on a Field claim node opens it in the Workbench immediately
  store.openEssay('claim_1')
  snap = store.getSnapshot()
  assert.equal(snap.activeDocId, 'claim_1')
  assert.ok(snap.openTabIds.includes('claim_1'))
  assert.equal(snap.essayCount, 3)
})

test('v8 Workbench portals into [data-stet-workbench-host] with NO composer takeover, runs CM6+Automerge+pulse, autosaves, settles non-destructively, resolves Margin Cards, and bridges ↑ Quote / 📎 Attach', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { dom, vault, plugin, injects, workbenchHost, prompterInput, click, flush, waitFor } = app

  // In explicit v8 mode, conversation.composer takeover is NOT registered — Head Prompter & Body Essay stay side-by-side!
  assert.equal(injects.includes('conversation.composer'), false, 'no composer takeover in v8 mode')
  assert.ok(workbenchHost.querySelector('[data-stet-v8-workbench]'), 'EssayWorkbench is portalled into [data-stet-workbench-host]')

  // 1. Click `+ New` -> zero path prompt, creates motif essay + initial draft, mounts real CM6 + Automerge + pulse
  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(workbenchHost.querySelector('.cm-editor')))
  await waitFor(() => plugin.__test.getActiveComposer() !== null)

  const docId = vault.state.nodes[0].id
  assert.equal(workbenchHost.querySelector('[data-stet-v8-workbench]').getAttribute('data-stet-active-doc'), docId)
  assert.equal(vault.state.nodes[0].kind, 'motif')
  assert.equal(vault.state.nodes[0].visibility, 'public')
  assert.equal(workbenchHost.querySelector('[data-stet-palette-vis]'), null, 'no Private/Staged visibility toggles in public-only GUI')

  const active = plugin.__test.getActiveComposer()
  assert.ok(active && active.editor, 'live CM6 + Automerge editor is mounted')

  // 2. Edit in CM6 + emit @stet/pulse keystrokes -> 1.2s debounced autosave (`save_essay_draft`) + `ingest_v8_pulse`
  await act(async () => {
    active.editor.view.dispatch({
      changes: {
        from: 0,
        to: active.editor.view.state.doc.length,
        insert: '# Essay on Craft\n\nFirst anchored paragraph.\n\nSecond paragraph for margin review.',
      },
      userEvent: 'input.type',
    })
    const now = performance.now() + 10
    active.attachment.session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: now })
    active.attachment.session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: now + 45 })
  })

  // Wait for 1.2s debounced autosave and 1.0s pulse flush
  await waitFor(() => vault.calls.filter((c) => c.method === 'save_essay_draft').length >= 2, 4000)
  await waitFor(() => vault.pulseBatches.length >= 1, 4000)

  const savedProjections = vault.state.live_projections.filter((p) => p.doc_id === docId)
  assert.equal(savedProjections.length, 3)
  assert.equal(savedProjections[0].block_id, 'b_0', 'existing block_id anchor b_0 is preserved across edits!')
  assert.equal(savedProjections[0].kind, 'heading')
  assert.equal(savedProjections[0].content, '# Essay on Craft')
  assert.equal(savedProjections[1].content, 'First anchored paragraph.')
  const thirdBlockId = savedProjections[2].block_id

  // 3. Public-only GUI & no manual `.md` export clutter: essays shoot straight to the prompt for the LLM
  assert.equal(vault.state.nodes[0].visibility, 'public')
  assert.equal(workbenchHost.querySelector('[data-stet-palette-md-toggle]'), null, '.md mirror button removed from composer')
  assert.equal(workbenchHost.querySelector('[data-stet-palette-md-bar]'), null)

  // 4. Redundant manual Save button is omitted (autosave + pre-prompt flush + ⌘S handle working saves)
  assert.equal(workbenchHost.querySelector('[data-stet-palette-save]'), null, 'manual Save button removed')

  // 4b. Markdown formatting toolbar is mounted on the Composition editor (B, I, S, </>, •, 1., →, ←)
  const formatBar = workbenchHost.querySelector('[data-stet-palette-format-bar]')
  assert.ok(formatBar, 'formatting toolbar is rendered on the Composition workbench')
  assert.equal(formatBar.getAttribute('role'), 'toolbar')
  for (const kind of ['bold', 'italic', 'strikethrough', 'inlineCode', 'bulletList', 'numberedList', 'indent', 'outdent']) {
    assert.ok(formatBar.querySelector(`[data-stet-format="${kind}"]`), `expected composer format button ${kind}`)
  }
  const craftPos = active.editor.view.state.doc.toString().indexOf('Craft')
  await act(async () => {
    active.editor.view.dispatch({ selection: { anchor: craftPos, head: craftPos + 'Craft'.length } })
  })
  click(formatBar.querySelector('[data-stet-format="bold"]'))
  await flush()
  assert.match(active.editor.view.state.doc.toString(), /# Essay on \*\*Craft\*\*/)
  // Clicking Bold again toggles **Craft** back to Craft so subsequent assertions see clean heading text
  click(formatBar.querySelector('[data-stet-format="bold"]'))
  await flush()
  assert.match(active.editor.view.state.doc.toString(), /# Essay on Craft/)

  // 5. Explicit Seam Bridge (`↑ Quote selection to prompt` & `📎 Attach essay to prompt`)
  const fullDocText = active.editor.view.state.doc.toString()
  const selStart = fullDocText.indexOf('First anchored paragraph.')
  const selEnd = selStart + 'First anchored paragraph.'.length
  await act(async () => {
    active.editor.view.dispatch({ selection: { anchor: selStart, head: selEnd } })
  })
  click(workbenchHost.querySelector('[data-stet-palette-quote]'))
  await waitFor(() => prompterInput.textContent.includes('First anchored paragraph.'))
  const latestProjections = vault.state.live_projections.filter((p) => p.doc_id === docId)
  assert.ok(prompterInput.textContent.includes(HEAD_PROMPTER_GUARDRAIL))
  assert.ok(prompterInput.textContent.includes(`doc_id=${docId}`))
  assert.ok(prompterInput.textContent.includes(`anchor_tx_id=${latestProjections[1].updated_at}`))

  prompterInput.textContent = ''
  click(workbenchHost.querySelector('[data-stet-palette-attach]'))
  await waitFor(() => prompterInput.textContent.includes('Second paragraph for margin review.'))
  assert.ok(prompterInput.textContent.includes('kind=essay_snapshot'))

  // 6. Inline v8 Margin Card (`INLINE_EDIT` -> Modify updates live CM6 block & calls `resolve_margin_card`)
  vault.state.margin_cards.push({
    card_id: 'mc_1',
    node_id: docId,
    target_block_id: thirdBlockId,
    anchor_tx_id: latestProjections[2].updated_at,
    action: 'INLINE_EDIT',
    kind: 'voice_drift',
    author_pubkey: 'dd'.repeat(32),
    body: 'Tightened third paragraph.',
    rationale: 'Cut filler noun.',
    status: 'proposed',
    created_at: 1700000009999,
  })
  // Trigger refresh via paletteStore
  await act(async () => {
    plugin.__test.paletteStore.setFieldState(vault.state)
  })
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-v8-margin-card="mc_1"]')))

  click(workbenchHost.querySelector('[data-stet-v8-card-modify="mc_1"]'))
  await flush()
  const cardTextarea = workbenchHost.querySelector('[data-stet-v8-card-textarea="mc_1"]')
  await act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, 'value')
      .set.call(cardTextarea, 'Author-refined third paragraph.')
    cardTextarea.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
  })
  click(workbenchHost.querySelector('[data-stet-v8-card-apply-modify="mc_1"]'))
  await waitFor(() => !workbenchHost.querySelector('[data-stet-v8-margin-card="mc_1"]'))
  const resolveCall = vault.calls.find((c) => c.method === 'resolve_margin_card')
  assert.deepEqual(resolveCall.params, {
    card_id: 'mc_1',
    decision: 'modify',
    modified_text: 'Author-refined third paragraph.',
  })
  assert.match(active.editor.view.state.doc.toString(), /Author-refined third paragraph\./)

  // 7. Non-destructive `Commit` Edition Checkpoint keeps editor mounted, live, and editable!
  assert.equal(workbenchHost.querySelector('[data-stet-palette-settle]')?.textContent, 'Commit')
  click(workbenchHost.querySelector('[data-stet-palette-settle]'))
  await waitFor(() => vault.calls.some((c) => c.method === 'settle_edition'))
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-notice]')))
  assert.match(workbenchHost.querySelector('[data-stet-palette-notice]').textContent, /Committed Edition 1 · 3 blocks · traced/)
  assert.ok(workbenchHost.querySelector('.cm-editor'), 'CM6 editor stays mounted and live after Commit!')
  assert.equal(plugin.__test.getActiveComposer().editor, active.editor, 'exact same live CM6 instance remains active')
})

test('fallback (no [data-stet-workbench-host]): omits Palette toggle pill/Hide button and always displays the composer across sessions', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: false })
  t.after(() => app.cleanup())
  const { vault, mountRootEl, InputLeft, root, click, waitFor } = app

  await waitFor(() => Boolean(mountRootEl.querySelector('[data-stet-v8-workbench]')))
  assert.equal(mountRootEl.querySelector('[data-stet-v8-palette-pill]'), null)
  const hideBtn = Array.from(mountRootEl.querySelectorAll('button')).find((b) => b.textContent.trim() === 'Hide')
  assert.equal(hideBtn, undefined)

  // Create an essay directly in the always-visible composer
  click(mountRootEl.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(mountRootEl.querySelector('[data-stet-active-doc]')))
  const createdId = vault.state.nodes[0].id

  // Switch DSH chat session (`sess_alpha` -> `sess_beta`): the vault-global Essay stays active!
  await act(async () => {
    root.render(React.createElement(InputLeft, { sessionId: 'sess_beta' }))
    await sleep(30)
  })
  assert.equal(
    mountRootEl.querySelector('[data-stet-v8-workbench]').getAttribute('data-stet-active-doc'),
    createdId,
    'active essay persists globally across DSH chat session switches',
  )
})

test('pre-prompt flush saves unsaved composition typing on prompter focusin, and live composition_sync hot-applies agent edits (Sally -> Susan) into CM6', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { dom, vault, plugin, workbenchHost, prompterInput, click, waitFor } = app

  // 1. Create a composition in the Workbench
  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(workbenchHost.querySelector('.cm-editor')))
  await waitFor(() => plugin.__test.getActiveComposer() !== null)

  const docId = vault.state.nodes[0].id
  await waitFor(() => vault.getActiveCompositionId() === docId)

  const active = plugin.__test.getActiveComposer()
  const initialDraftSaves = vault.calls.filter((c) => c.method === 'save_essay_draft').length

  // 2. Type unsaved text with "Sally" and IMMEDIATELY focus the Head Prompter (before autosave debounce!)
  await act(async () => {
    active.editor.view.dispatch({
      changes: {
        from: 0,
        to: active.editor.view.state.doc.length,
        insert: '# Sally on the Train\n\nSally waved to Sally from the platform.',
      },
      userEvent: 'input.type',
    })
    prompterInput.dispatchEvent(new dom.window.FocusEvent('focusin', { bubbles: true }))
  })

  // Assert immediate pre-prompt flush persisted the draft without waiting for debounce
  await waitFor(() => vault.calls.filter((c) => c.method === 'save_essay_draft').length > initialDraftSaves, 1500)
  assert.match(vault.state.nodes[0].content, /Sally waved to Sally/)

  // 3. Simulate the DSH agent calling `stet_composition({ action: "replace", find: "Sally", replace: "Susan" })`
  const existingProjs = vault.state.live_projections.filter((p) => p.doc_id === docId)
  vault.methods.save_essay_draft({
    doc_id: docId,
    blocks: existingProjs.map((p) => ({
      block_id: p.block_id,
      ordinal: p.ordinal,
      kind: p.kind,
      content: p.content.split('Sally').join('Susan'),
    })),
    local_meta: { essay: true, pinned: true, title: 'Susan on the Train' },
  })
  vault.bumpAgentRevision(docId)

  // 4. Live `composition_sync` hot-applies "Susan" into the exact same CM6 instance without remounting!
  await waitFor(
    () => active.editor.view.state.doc.toString() === '# Susan on the Train\n\nSusan waved to Susan from the platform.',
    3000,
  )
  assert.equal(plugin.__test.getActiveComposer().editor, active.editor, 'live CM6 instance stayed mounted across agent edit')
  assert.equal(workbenchHost.querySelector('.stet-wb-title')?.textContent, 'Susan on the Train')
  const statusDot = workbenchHost.querySelector('[data-stet-palette-status]')
  assert.equal(statusDot?.textContent, '', 'status indicator is a minimal fixed-width dot with no wrapping text')
  assert.equal(statusDot?.getAttribute('data-stet-state'), 'saved', 'external agent sync does not mark the editor dirty')
})

test('composer formatting toolbar wraps/toggles inline Markdown and prefixes/indents multi-line selections in CM6', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { vault, plugin, workbenchHost, click, flush, waitFor } = app

  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(workbenchHost.querySelector('.cm-editor')))
  await waitFor(() => plugin.__test.getActiveComposer() !== null)

  const active = plugin.__test.getActiveComposer()
  const formatBar = workbenchHost.querySelector('[data-stet-palette-format-bar]')
  assert.ok(formatBar)

  await act(async () => {
    active.editor.view.dispatch({
      changes: {
        from: 0,
        to: active.editor.view.state.doc.length,
        insert: 'Alpha line\nBeta line',
      },
      selection: { anchor: 0, head: 5 },
      userEvent: 'input.type',
    })
  })

  // Italic (`*Alpha*`), Strikethrough (`~~*Alpha*~~`), Inline Code (`` `~~*Alpha*~~` ``)
  click(formatBar.querySelector('[data-stet-format="italic"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '*Alpha* line\nBeta line')
  // Toggle italic off while inner text is selected
  click(formatBar.querySelector('[data-stet-format="italic"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), 'Alpha line\nBeta line')

  click(formatBar.querySelector('[data-stet-format="inlineCode"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '`Alpha` line\nBeta line')

  // Select across both lines -> Bulleted list -> Numbered list -> Indent -> Outdent
  await act(async () => {
    const len = active.editor.view.state.doc.length
    active.editor.view.dispatch({ selection: { anchor: 0, head: len } })
  })
  click(formatBar.querySelector('[data-stet-format="bulletList"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '- `Alpha` line\n- Beta line')

  click(formatBar.querySelector('[data-stet-format="numberedList"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '1. `Alpha` line\n2. Beta line')

  click(formatBar.querySelector('[data-stet-format="numberedList"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '`Alpha` line\nBeta line')

  click(formatBar.querySelector('[data-stet-format="indent"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '  `Alpha` line\n  Beta line')

  click(formatBar.querySelector('[data-stet-format="outdent"]'))
  await flush()
  assert.equal(active.editor.view.state.doc.toString(), '`Alpha` line\nBeta line')
})

test('streamlined title header omits tab strip and switches essays via the button next to the title', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { vault, plugin, workbenchHost, click, flush, waitFor } = app

  // No tab strip is rendered anywhere in the workbench
  assert.equal(workbenchHost.querySelector('[role="tablist"]'), null, 'no tablist rendered')
  assert.equal(workbenchHost.querySelector('[data-stet-palette-tab]'), null, 'no tabs rendered')

  // Create Essay 1 and give it a title
  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(workbenchHost.querySelector('.cm-editor')))
  await waitFor(() => plugin.__test.getActiveComposer() !== null)
  const firstDocId = vault.state.nodes[0].id
  await act(async () => {
    const ed = plugin.__test.getActiveComposer().editor
    ed.view.dispatch({
      changes: { from: 0, to: ed.view.state.doc.length, insert: '# First Essay\n\nOpening notes.' },
      userEvent: 'input.type',
    })
  })
  await flush()

  const titleGroup = workbenchHost.querySelector('.stet-wb-titleGroup')
  assert.ok(titleGroup, 'title and switcher button are grouped together')
  assert.equal(titleGroup.querySelector('.stet-wb-title')?.textContent, 'First Essay')
  const switcherBtn = titleGroup.querySelector('[data-stet-palette-all-toggle]')
  assert.ok(switcherBtn, 'essay switcher button sits immediately next to the title')

  // Click the switcher button next to the title and create a second essay from the menu
  click(switcherBtn)
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-drawer]')))
  click(workbenchHost.querySelector('[data-stet-palette-drawer-new]'))
  await waitFor(() => vault.state.nodes.length === 2)
  const secondDocId = vault.state.nodes[1].id
  await waitFor(() => workbenchHost.querySelector('[data-stet-v8-workbench]').getAttribute('data-stet-active-doc') === secondDocId)
  await waitFor(() => plugin.__test.getActiveComposer()?.docId === secondDocId)

  await act(async () => {
    const ed2 = plugin.__test.getActiveComposer().editor
    ed2.view.dispatch({
      changes: { from: 0, to: ed2.view.state.doc.length, insert: '# Second Essay\n\nFresh draft.' },
      userEvent: 'input.type',
    })
  })
  await flush()
  assert.equal(titleGroup.querySelector('.stet-wb-title')?.textContent, 'Second Essay')

  // Click the button next to the title to switch back to First Essay (auto-flushing Second Essay!)
  click(switcherBtn)
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-drawer]')))
  const items = workbenchHost.querySelectorAll('[data-stet-palette-drawer-item]')
  assert.equal(items.length, 2)
  click(workbenchHost.querySelector(`[data-stet-palette-drawer-item="${firstDocId}"]`))
  await waitFor(() => workbenchHost.querySelector('[data-stet-v8-workbench]').getAttribute('data-stet-active-doc') === firstDocId)
  assert.equal(workbenchHost.querySelector('[data-stet-palette-drawer]'), null, 'switcher menu closes after selecting an essay')
  assert.equal(titleGroup.querySelector('.stet-wb-title')?.textContent, 'First Essay')
  assert.match(vault.state.nodes[1].content, /# Second Essay/, 'switching essays flushes unsaved edits first')
})

test('cold-boot Automerge hydration preserves CRDT history without rendering Ghost Replay UI', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { vault, plugin, workbenchHost, click, flush, waitFor } = app

  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && plugin.__test.getActiveComposer() !== null)
  const docId = vault.state.nodes[0].id

  // Draft two paragraphs, then delete the second paragraph so Automerge CRDT captures a killed anchor cut!
  await act(async () => {
    const ed = plugin.__test.getActiveComposer().editor
    ed.view.dispatch({
      changes: {
        from: 0,
        to: ed.view.state.doc.length,
        insert: '# Ghost Essay\n\nSurviving argument.\n\nDeleted negative-space insight we want back.',
      },
      userEvent: 'input.type',
    })
  })
  await flush(40)
  await act(async () => {
    const ed = plugin.__test.getActiveComposer().editor
    const cur = ed.view.state.doc.toString()
    const cutIdx = cur.indexOf('\n\nDeleted negative-space')
    ed.view.dispatch({
      changes: { from: cutIdx, to: cur.length, insert: '' },
      userEvent: 'delete.backward',
    })
  })
  await waitFor(() => vault.calls.some((c) => c.method === 'save_essay_draft' && Boolean(c.params.automerge_doc_base64)))

  // Open another essay and switch back to verify cold-boot `load_essay_automerge` preserves CRDT history!
  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 2 && plugin.__test.getActiveComposer()?.docId === vault.state.nodes[1].id)
  click(workbenchHost.querySelector('[data-stet-palette-all-toggle]'))
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-drawer]')))
  click(workbenchHost.querySelector(`[data-stet-palette-drawer-item="${docId}"]`))
  await waitFor(() => plugin.__test.getActiveComposer()?.docId === docId)
  assert.ok(vault.calls.some((c) => c.method === 'load_essay_automerge' && c.params.doc_id === docId))

  // Ghost Replay UI is removed from Draft header and overflow menu, while Automerge CRDT still hydrates cleanly
  click(workbenchHost.querySelector('[data-stet-palette-more-toggle]'))
  await flush(20)
  assert.equal(workbenchHost.querySelector('[data-stet-palette-ghost-toggle]'), null, 'Ghost Replay button is removed from Draft')
  assert.equal(workbenchHost.querySelector('[data-stet-v8-ghost-panel]'), null, 'Ghost Replay viewer panel is removed from Draft')
  const hydratedDoc = plugin.__test.getActiveComposer().editor.doc
  assert.ok(hydratedDoc && typeof hydratedDoc === 'object', 'Automerge CRDT doc hydrated after cold reload')
  assert.equal(plugin.__test.getActiveComposer().editor.view.state.doc.toString(), '# Ghost Essay\n\nSurviving argument.')
})

test('+ Cite drawer inserts formatted blockquote and calls cite_external_source with epistemic stance', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { vault, plugin, workbenchHost, click, flush, waitFor } = app

  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && plugin.__test.getActiveComposer() !== null)

  click(workbenchHost.querySelector('[data-stet-palette-cite-toggle]'))
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-v8-cite-drawer]')))

  const setInputVal = (el, val) => {
    const proto = el.tagName === 'TEXTAREA'
      ? app.dom.window.HTMLTextAreaElement.prototype
      : el.tagName === 'SELECT'
        ? app.dom.window.HTMLSelectElement.prototype
        : app.dom.window.HTMLInputElement.prototype
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set
    setter.call(el, val)
    el.dispatchEvent(new app.dom.window.Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }))
  }

  await act(async () => {
    setInputVal(workbenchHost.querySelector('[data-stet-cite-quote]'), 'Knowledge is distributed across minds.')
    setInputVal(workbenchHost.querySelector('[data-stet-cite-title]'), 'Hayek 1945')
    setInputVal(workbenchHost.querySelector('[data-stet-cite-stance]'), 'supports')
  })
  await flush()

  click(workbenchHost.querySelector('[data-stet-cite-submit]'))
  await waitFor(() => vault.calls.some((c) => c.method === 'cite_external_source'))
  const citeCall = vault.calls.find((c) => c.method === 'cite_external_source')
  assert.equal(citeCall.params.stance, 'supports')
  assert.equal(citeCall.params.source_title, 'Hayek 1945')
  assert.match(plugin.__test.getActiveComposer().editor.view.state.doc.toString(), /> Knowledge is distributed across minds\./)
})

test('Off-the-Record Scratch Mode toggle disables Commit and Shred wipes the scratchpad', async (t) => {
  const app = await mountV8Bundle({ withWorkbenchHost: true })
  t.after(() => app.cleanup())
  const { vault, workbenchHost, click, waitFor } = app

  click(workbenchHost.querySelector('[data-stet-palette-new]'))
  await waitFor(() => vault.state.nodes.length === 1 && Boolean(workbenchHost.querySelector('[data-stet-palette-more-toggle]')))

  click(workbenchHost.querySelector('[data-stet-palette-more-toggle]'))
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-scratch-toggle]')))
  const scratchBtn = workbenchHost.querySelector('[data-stet-palette-scratch-toggle]')
  click(scratchBtn)
  await waitFor(() => Boolean(workbenchHost.querySelector('[data-stet-palette-scratch-shred"]'.replace('"', ''))))
  assert.equal(workbenchHost.querySelector('[data-stet-palette-settle]').disabled, true, 'Commit is disabled while Off-the-Record is active')

  click(workbenchHost.querySelector('[data-stet-palette-scratch-shred]'))
  await waitFor(() => vault.calls.some((c) => c.method === 'shred_scratchpad'))
  assert.equal(vault.state.live_projections.length, 0, 'shredded scratchpad projections wiped')
})

test('v8-palette source guards: editEpochRef preserves dirty on concurrent edit, editor-owned local_meta never clobbers off_the_record, Shred awaits in-flight save and blocks onBlur, and Commit aborts if save fails', async (t) => {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const { createRoot } = require('react-dom/client')

  const state = {
    author_pubkey: 'aa'.repeat(32),
    schema_version: 8,
    nodes: [
      {
        id: 'doc_otr',
        kind: 'motif',
        author_pubkey: 'aa'.repeat(32),
        author_role: 'human',
        parent_id: null,
        content: '# Private Scratch',
        visibility: 'vault_only',
        meta_json: '{}',
        local_meta_json: JSON.stringify({
          essay: true,
          pinned: true,
          title: 'Private Scratch',
          off_the_record: true,
          custom_server_flag: 'keep_me',
        }),
        created_at: 1000,
      },
    ],
    arrows: [],
    live_projections: [
      { doc_id: 'doc_otr', block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Private Scratch', head_hash: 'h0', updated_at: 1000 },
    ],
    margin_cards: [],
  }

  let failNextSave = false
  let holdNextSave = null
  const rpcLog = []
  const fetchImpl = async (_url, init) => {
    const { method, params } = JSON.parse(init.body)
    rpcLog.push({ method, params })
    if (method === 'field_state') {
      return { ok: true, status: 200, json: async () => ({ ok: true, value: JSON.parse(JSON.stringify(state)) }) }
    }
    if (method === 'load_essay_automerge') {
      return { ok: true, status: 200, json: async () => ({ ok: true, value: { automerge_doc_base64: null } }) }
    }
    if (method === 'set_active_composition' || method === 'composition_sync') {
      return { ok: true, status: 200, json: async () => ({ ok: true, value: { active_doc_id: 'doc_otr', agent_revision: 0 } }) }
    }
    if (method === 'save_essay_draft') {
      if (holdNextSave) {
        const gate = holdNextSave
        holdNextSave = null
        await gate.promise
      }
      if (failNextSave) {
        failNextSave = false
        return { ok: true, status: 200, json: async () => ({ ok: false, error: { code: 'io_error', message: 'disk full' } }) }
      }
      return {
        ok: true,
        status: 200,
        json: async () => ({ ok: true, value: { doc_id: params.doc_id, head_hash: 'h1', updated_at: 2000, blocks: params.blocks } }),
      }
    }
    if (method === 'shred_scratchpad') {
      state.live_projections = []
      state.nodes[0].local_meta_json = JSON.stringify({ ui_state: 'pruned', essay: false, pinned: false, shredded: true })
      return { ok: true, status: 200, json: async () => ({ ok: true, value: { doc_id: params.doc_id, shredded: true } }) }
    }
    if (method === 'settle_edition') {
      return { ok: true, status: 200, json: async () => ({ ok: true, value: { edition: 1, minted_blocks: [] } }) }
    }
    return { ok: true, status: 200, json: async () => ({ ok: true, value: {} }) }
  }

  let mockText = '# Private Scratch'
  let triggerDocChange = null
  const mockMountEditor = async ({ onDocChange }) => {
    triggerDocChange = (next) => {
      mockText = next
      onDocChange(next)
    }
    return {
      getText: () => mockText,
      getBlocks: () => [{ block_id: 'b_0', ordinal: 0, kind: 'heading', content: mockText }],
      getAutomergeSnapshot: () => null,
      getBlockMoves: () => ({}),
      getGhostHistory: () => ({ frames: [], deletedPassages: [] }),
      flushPulse: async () => true,
      dispose: () => {},
    }
  }

  const store = createPaletteStore({ storage: null })
  const { EssayWorkbench } = createV8Palette(React, {
    paletteStore: store,
    fetchImpl,
    mountEditor: mockMountEditor,
    autosaveMs: 5000,
    syncPollMs: 0,
  })

  const host = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(host)
  const root = createRoot(host)
  t.after(async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
    globalThis.window = prevWin
    globalThis.document = prevDoc
  })

  await act(async () => {
    root.render(React.createElement(EssayWorkbench))
    await sleep(30)
  })
  assert.ok(triggerDocChange, 'mock editor mounted')

  // 1. Concurrent edit during in-flight save preserves dirty=true (editEpochRef) AND only sends editor-owned local_meta keys
  let releaseSave1
  holdNextSave = { promise: new Promise((r) => { releaseSave1 = r }) }
  const cmHost = host.querySelector('[data-stet-v8-editor-host]')
  await act(async () => {
    triggerDocChange('# Private Scratch v1')
    cmHost.dispatchEvent(new dom.window.FocusEvent('focusout', { bubbles: true }))
    await sleep(10)
  })
  // While save #1 is in-flight, user makes another edit!
  await act(async () => {
    triggerDocChange('# Private Scratch v2')
    releaseSave1()
    await sleep(30)
  })
  const saveCall1 = rpcLog.find((c) => c.method === 'save_essay_draft')
  assert.ok(saveCall1)
  assert.deepEqual(Object.keys(saveCall1.params.local_meta).sort(), ['essay', 'pinned', 'title'])
  assert.equal('off_the_record' in saveCall1.params.local_meta, false, 'stale activeLocalMeta keys are NOT spread')
  assert.equal('custom_server_flag' in saveCall1.params.local_meta, false)
  assert.equal(
    host.querySelector('[data-stet-palette-status]').getAttribute('data-stet-state'),
    'unsaved',
    'dirty stays true when a newer edit happened during an in-flight save',
  )

  // 2. Clicking Shred awaits any in-flight save BEFORE calling shred_scratchpad and suppresses subsequent onBlur saves
  const saveOrder = []
  let releaseSave2
  holdNextSave = {
    promise: new Promise((r) => {
      releaseSave2 = () => {
        saveOrder.push('save_done')
        r()
      }
    }),
  }
  await act(async () => {
    cmHost.dispatchEvent(new dom.window.FocusEvent('focusout', { bubbles: true }))
    await sleep(10)
  })
  const shredBtn = host.querySelector('[data-stet-palette-scratch-shred]')
  assert.ok(shredBtn)
  await act(async () => {
    shredBtn.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
    // Firing another blur while shred is pending must NOT issue another save_essay_draft
    cmHost.dispatchEvent(new dom.window.FocusEvent('focusout', { bubbles: true }))
    await sleep(15)
  })
  assert.equal(rpcLog.some((c) => c.method === 'shred_scratchpad'), false, 'shred_scratchpad waits for in-flight save')
  await act(async () => {
    releaseSave2()
    await sleep(35)
  })
  const saveCountAfterShred = rpcLog.filter((c) => c.method === 'save_essay_draft').length
  assert.equal(saveCountAfterShred, 2, 'blur during shred did not launch a resurrecting save')
  assert.equal(rpcLog.some((c) => c.method === 'shred_scratchpad'), true)

  // 3. settleEditionNow aborts before settle_edition if save_essay_draft fails
  state.nodes.push({
    id: 'doc_pub',
    kind: 'motif',
    author_pubkey: 'aa'.repeat(32),
    author_role: 'human',
    parent_id: null,
    content: '# Public Doc',
    visibility: 'public',
    meta_json: '{}',
    local_meta_json: JSON.stringify({ essay: true, pinned: true, title: 'Public Doc' }),
    created_at: 3000,
  })
  state.live_projections.push({
    doc_id: 'doc_pub', block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Public Doc', head_hash: 'h2', updated_at: 3000,
  })
  await act(async () => {
    store.setFieldState(state)
    store.openEssay('doc_pub')
    await sleep(30)
  })
  failNextSave = true
  await act(async () => {
    triggerDocChange('# Public Doc unsaved')
    host.querySelector('[data-stet-palette-settle]').dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
    await sleep(30)
  })
  assert.equal(rpcLog.some((c) => c.method === 'settle_edition'), false, 'settle_edition must NOT fire when save fails')
})

test('thread-switch reparents the live editor without tearing down CM6 or refetching automerge', async (t) => {
  const { createRoot } = require('react-dom/client')
  const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'http://127.0.0.1:3080/' })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  const hostMock = createMockV8Vault()
  const seeded = hostMock.methods.create_document({
    text: '# Persistent Sketchpad\n\nKeep me alive across threads.',
    kind: 'motif',
    visibility: 'public',
    local_meta: { essay: true, pinned: true, title: 'Persistent Sketchpad' },
  })
  hostMock.methods.save_essay_draft({
    doc_id: seeded.id,
    blocks: [
      { block_id: 'b_0', ordinal: 0, kind: 'heading', content: '# Persistent Sketchpad' },
      { block_id: 'b_1', ordinal: 1, kind: 'paragraph', content: 'Keep me alive across threads.' },
    ],
    local_meta: { essay: true, pinned: true, title: 'Persistent Sketchpad' },
  })
  const store = createPaletteStore({ storage: dom.window.localStorage })
  let mountCount = 0
  let attachCount = 0
  let detachCount = 0
  let disposeCount = 0

  const mockMountEditor = async ({ parent, initialText, onDocChange }) => {
    mountCount += 1
    let text = initialText
    let cbOnDocChange = onDocChange
    const editorEl = dom.window.document.createElement('div')
    editorEl.setAttribute('data-fake-cm-dom', `cm-${mountCount}`)
    editorEl.textContent = text
    parent.appendChild(editorEl)
    return {
      getText: () => text,
      getBlocks: () => [{ block_id: 'b_0', ordinal: 0, kind: 'paragraph', content: text }],
      setCallbacks: ({ onDocChange: nextCb }) => { cbOnDocChange = nextCb },
      attachTo: (nextParent) => {
        attachCount += 1
        nextParent.appendChild(editorEl)
        return true
      },
      detach: () => {
        detachCount += 1
        editorEl.remove()
        return true
      },
      triggerEdit: (next) => {
        text = next
        editorEl.textContent = next
        cbOnDocChange?.(next)
      },
      dispose: () => {
        disposeCount += 1
        editorEl.remove()
      },
    }
  }

  const { EssayWorkbench } = createV8Palette(React, {
    paletteStore: store,
    fetchImpl: hostMock.fetchImpl,
    mountEditor: mockMountEditor,
    autosaveMs: 5000,
    syncPollMs: 0,
    fileSyncPollMs: 0,
  })

  const hostA = dom.window.document.createElement('div')
  const hostB = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(hostA)
  dom.window.document.body.appendChild(hostB)
  const rootA = createRoot(hostA)
  const rootB = createRoot(hostB)
  t.after(async () => {
    await act(async () => {
      rootA.unmount()
      rootB.unmount()
    })
    dom.window.close()
    globalThis.window = prevWin
    globalThis.document = prevDoc
  })

  // Mount in Thread A
  await act(async () => {
    rootA.render(React.createElement(EssayWorkbench))
    await sleep(30)
  })
  assert.equal(mountCount, 1)
  assert.ok(hostA.querySelector('[data-fake-cm-dom="cm-1"]'), 'CM6 DOM mounted in Thread A')
  const automergeLoadsBefore = hostMock.calls.filter((c) => c.method === 'load_essay_automerge').length

  // Simulate switching threads: Thread A unmounts and Thread B mounts immediately
  await act(async () => {
    rootA.unmount()
    rootB.render(React.createElement(EssayWorkbench))
  })

  // Synchronously reparented with ZERO second mountEditor, ZERO dispose, ZERO extra automerge fetch!
  assert.equal(mountCount, 1, 'editor was reparented, not rebuilt')
  assert.equal(detachCount, 1, 'editor detached on Thread A unmount')
  assert.equal(attachCount, 1, 'editor attached synchronously into Thread B')
  assert.equal(disposeCount, 0, 'editor was NOT disposed across thread switch')
  assert.ok(hostB.querySelector('[data-fake-cm-dom="cm-1"]'), 'same live CM6 DOM node is immediately visible in Thread B')
  assert.equal(
    hostMock.calls.filter((c) => c.method === 'load_essay_automerge').length,
    automergeLoadsBefore,
    'no redundant load_essay_automerge round-trip on thread switch',
  )
})

test('file-backed sketchpad opens .txt/.md files, ingests into Stet, auto-syncs two-way, and resolves conflicts cleanly', async (t) => {
  const { createRoot } = require('react-dom/client')
  const dom = new JSDOM('<!doctype html><html><body></body></html>', { url: 'http://127.0.0.1:3080/' })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document

  const hostMock = createMockV8Vault()
  const notePath = '/workspace/scratch-notes.txt'
  hostMock.files.set(notePath, '# Scratchpad\n\n- point one\n- point two')

  const store = createPaletteStore({ storage: dom.window.localStorage })
  let activeHandle = null
  const mockMountEditor = async ({ initialText, onDocChange }) => {
    let text = initialText
    let cb = onDocChange
    const handle = {
      getText: () => text,
      getBlocks: () => text.split(/\n\n+/).map((c, i) => ({ block_id: `b_${i}`, ordinal: i, kind: 'paragraph', content: c })),
      setCallbacks: ({ onDocChange: nextCb }) => { cb = nextCb },
      applyExternalFileDiff: (next) => {
        if (next === text) return false
        text = next
        cb?.(next)
        return true
      },
      simulateTyping: (next) => {
        text = next
        cb?.(next)
      },
      dispose: () => {},
    }
    activeHandle = handle
    return handle
  }

  const { EssayWorkbench } = createV8Palette(React, {
    paletteStore: store,
    fetchImpl: hostMock.fetchImpl,
    mountEditor: mockMountEditor,
    autosaveMs: 25,
    syncPollMs: 0,
    fileSyncPollMs: 40,
  })

  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)
  t.after(async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
    globalThis.window = prevWin
    globalThis.document = prevDoc
  })

  await act(async () => {
    root.render(React.createElement(EssayWorkbench))
    await sleep(30)
  })

  // 1. Open file picker and click scratch-notes.txt from the workspace file browser
  await act(async () => {
    container.querySelector('[data-stet-palette-file-toggle]').click()
    await sleep(25)
  })
  const entryBtn = container.querySelector(`[data-stet-file-entry-path="${notePath}"]`)
  assert.ok(entryBtn, 'file browser lists .txt note file')
  await act(async () => {
    entryBtn.click()
    await sleep(40)
  })

  // File content is ingested as a public Stet note and file sync bar appears
  const syncBar = container.querySelector('[data-stet-file-sync-bar]')
  assert.ok(syncBar, 'linked file sync bar is shown')
  assert.equal(syncBar.getAttribute('data-stet-sync-state'), 'synced')
  const createdDoc = hostMock.state.nodes.find((n) => JSON.parse(n.local_meta_json || '{}').mirror_path === notePath)
  assert.ok(createdDoc, 'file ingested into Stet vault node with mirror_path')
  assert.equal(createdDoc.visibility, 'public')
  assert.equal(activeHandle.getText(), '# Scratchpad\n\n- point one\n- point two')

  // 2. Sketchpad -> Disk auto-sync on debounced autosave
  await act(async () => {
    activeHandle.simulateTyping('# Scratchpad\n\n- point one\n- point two\n- point three')
    await sleep(80)
  })
  assert.equal(hostMock.files.get(notePath), '# Scratchpad\n\n- point one\n- point two\n- point three')

  // 3. Disk -> Sketchpad auto-sync when external editor modifies file on disk
  hostMock.files.set(notePath, '# Scratchpad\n\n- external edit from vim')
  await act(async () => {
    await sleep(100)
  })
  assert.equal(activeHandle.getText(), '# Scratchpad\n\n- external edit from vim')

  // 4. Conflict detection when disk changes while sketchpad has unsaved edits, resolved cleanly via Reload
  await act(async () => {
    activeHandle.simulateTyping('# Scratchpad\n\n- local unsaved edit')
    hostMock.files.set(notePath, '# Scratchpad\n\n- competing disk edit')
    await sleep(90)
  })
  assert.ok(container.querySelector('[data-stet-file-conflict]'), 'conflict banner shown without clobbering disk')
  assert.equal(hostMock.files.get(notePath), '# Scratchpad\n\n- competing disk edit')

  await act(async () => {
    container.querySelector('[data-stet-conflict-reload]').click()
    await sleep(60)
  })
  assert.equal(container.querySelector('[data-stet-file-conflict]'), null)
  assert.equal(activeHandle.getText(), '# Scratchpad\n\n- competing disk edit')

  // 5. Unlink keeps note in Stet vault and hides file sync bar
  await act(async () => {
    container.querySelector('[data-stet-file-unlink]').click()
    await sleep(40)
  })
  assert.equal(container.querySelector('[data-stet-file-sync-bar]'), null)
  assert.equal(JSON.parse(createdDoc.local_meta_json).mirror_path, null)
})

test('native sidebarRight Draft tab: registers keepMounted tab without legacy portals, auto-opens once per thread, supports lazy blank-sheet drafting, Ghost/Map sub-toggles, and shared-doc detach', async (t) => {
  const dom = new JSDOM('<!doctype html><html><body><div id="root"></div></body></html>', {
    url: 'http://127.0.0.1:3080/',
  })
  const prevWin = globalThis.window
  const prevDoc = globalThis.document
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  t.after(() => {
    globalThis.window = prevWin
    globalThis.document = prevDoc
    dom.window.close()
  })

  // 1. Plugin registers native `Draft` tab in sidebarRightTabs and skips legacy portals
  const registeredTabTypes = []
  const registeredSlots = []
  const fakeSidebarRightTabs = {
    register(def) {
      registeredTabTypes.push(def)
      return () => {}
    },
  }
  const tabsBySession = new Map([['sess_1', [{ id: 'tab_guide', kind: 'guide' }]]])
  const openTabCalls = []
  const closeHandlers = new Map()
  const fakeSidebarRight = {
    mounted: { getSnapshot: () => 'sess_1' },
    tabsIn(sid) { return tabsBySession.get(sid) || [] },
    registerCloseHandler(kind, handler) {
      closeHandlers.set(kind, handler)
      return () => { closeHandlers.delete(kind) }
    },
    openTabIn(sid, kind, opts = {}) {
      openTabCalls.push({ sid, kind, opts })
      const next = (tabsBySession.get(sid) || []).filter((tab) => tab.id !== opts.replaceTab)
      const seq = openTabCalls.length
      next.push({ id: `tab_${kind}_${seq}`, contentId: `sidebar://${kind}/${seq}`, kind })
      tabsBySession.set(sid, next)
    },
  }
  const fakeSlots = {
    inject(name, factory) {
      const entry = factory()
      registeredSlots.push({ name, entry })
      return () => {}
    },
    register(spec, component) { return { spec, component } },
  }
  let bundleEntry = null
  const bundleSandbox = {
    window: dom.window,
    document: dom.window.document,
    performance: globalThis.performance,
    crypto: globalThis.crypto,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    Promise,
    URL,
    navigator: dom.window.navigator,
    TextEncoder,
    TextDecoder,
    atob,
    btoa,
    queueMicrotask,
    fetch: () => Promise.reject(new Error('unexpected fetch')),
  }
  bundleSandbox.globalThis = bundleSandbox
  dom.window.__ModuleLoader__ = { load(e) { bundleEntry = e } }
  vm.runInNewContext(bundleSource, bundleSandbox, { filename: clientPath })
  const plugin = bundleEntry.factory((mod) => {
    if (mod === 'react') return React
    if (mod === 'react-dom') return ReactDOM
    throw new Error(`unexpected require(${mod})`)
  })
  plugin.apply({
    slots: fakeSlots,
    sidebarRight: fakeSidebarRight,
    sidebarRightTabs: fakeSidebarRightTabs,
    effect(fn) { return fn() },
    get(k) {
      return ({ slots: fakeSlots, sidebarRight: fakeSidebarRight, sidebarRightTabs: fakeSidebarRightTabs })[k]
    },
  }, { v8Field: true })

  assert.equal(registeredTabTypes.length, 2)
  const draftTabType = registeredTabTypes.find((t) => t.id === STET_DRAFT_TAB_ID)
  const burstMapTabType = registeredTabTypes.find((t) => t.id === STET_BURST_MAP_TAB_ID)
  assert.ok(draftTabType, 'Draft right-sidebar tab type is registered')
  assert.equal(draftTabType.kind, STET_DRAFT_TAB_KIND)
  assert.equal(draftTabType.multiple, true)
  assert.equal(draftTabType.keepMounted, true)
  assert.equal(draftTabType.title('sidebar://stet-draft'), 'Draft')
  assert.equal(draftTabType.guide?.[0]?.order, 5)

  assert.ok(burstMapTabType, 'Meme Graph right-sidebar tab type is registered')
  assert.equal(burstMapTabType.kind, STET_BURST_MAP_TAB_KIND)
  assert.equal(burstMapTabType.multiple, false)
  assert.equal(burstMapTabType.keepMounted, true)
  assert.equal(burstMapTabType.title('sidebar://stet-burst-map'), 'Meme Graph')
  assert.equal(burstMapTabType.guide?.[0]?.order, 6)
  assert.equal(burstMapTabType.guide?.[0]?.title(), 'Meme Graph')

  assert.equal(typeof closeHandlers.get(STET_DRAFT_TAB_KIND), 'function')
  assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab' && s.entry.spec.key === STET_DRAFT_TAB_ID))
  assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab.title' && s.entry.spec.key === STET_DRAFT_TAB_ID))
  assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab' && s.entry.spec.key === STET_BURST_MAP_TAB_ID))
  assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab.title' && s.entry.spec.key === STET_BURST_MAP_TAB_ID))
  assert.ok(registeredSlots.some((s) => s.name === 'conversation.session.header.actions' && s.entry.spec.id === 'stet-draft-coordinator'))
  assert.equal(registeredSlots.some((s) => s.name === 'conversation.chat.aside'), false)
  assert.equal(registeredSlots.some((s) => s.name === 'conversation.input.left'), false)

  // 2. DraftSessionCoordinator auto-opens Draft once (replacing sole guide tab) and respects manual close
  const hostMock = createMockV8Vault()
  const storageMap = new Map()
  const fakeStorage = {
    getItem: (k) => (storageMap.has(k) ? storageMap.get(k) : null),
    setItem: (k, v) => { storageMap.set(k, String(v)) },
  }
  const mountedHandles = new Map()
  const palette = createV8Palette(React, {
    storage: fakeStorage,
    fetchImpl: hostMock.fetchImpl,
    autosaveMs: 25,
    syncPollMs: 0,
    fileSyncPollMs: 0,
    mountEditor: async ({ docId, initialText, onDocChange, onSelectionChange }) => {
      let text = initialText
      let selectionCb = onSelectionChange
      const handle = {
        getText: () => text,
        getBlocks: () => [{ block_id: 'b_0', ordinal: 0, kind: 'paragraph', content: text }],
        getSelectionContext: () => ({ hasSelection: false, selectedText: text, fullText: text, blockId: 'b_0', blockContent: text }),
        applyExternalText(next) { text = next },
        setCallbacks(next = {}) {
          if ('onSelectionChange' in next) selectionCb = next.onSelectionChange
        },
        flushPulse: async () => true,
        dispose() {},
        simulateTyping(next) { text = next; onDocChange?.(next) },
        simulateSelection(hasSel) { selectionCb?.(hasSel) },
      }
      mountedHandles.set(docId, handle)
      return handle
    },
  })
  const headMode = createHeadModeStore({ config: { v8Field: true } })
  assert.equal(headMode.mode, HEAD_MODE_V8)
  const Coordinator = palette.createDraftSessionCoordinator({
    sidebarRight: fakeSidebarRight,
    headMode,
    storage: fakeStorage,
  })

  const { createRoot } = require('react-dom/client')
  const coordContainer = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(coordContainer)
  const coordRoot = createRoot(coordContainer)
  t.after(() => act(() => coordRoot.unmount()))

  await act(async () => {
    coordRoot.render(React.createElement(Coordinator, { sessionId: 'sess_1' }))
  })
  await act(async () => { await sleep(40) })
  assert.equal(openTabCalls.length, 1)
  assert.deepEqual(openTabCalls[0], {
    sid: 'sess_1',
    kind: STET_DRAFT_TAB_KIND,
    opts: { replaceTab: 'tab_guide' },
  })
  assert.ok(JSON.parse(storageMap.get(PALETTE_AUTO_OPENED_KEY)).includes('sess_1'))

  // Simulate user closing the Draft tab and returning to sess_1 — coordinator must NOT fight them
  tabsBySession.set('sess_1', [{ id: 'tab_guide_2', kind: 'guide' }])
  await act(async () => {
    coordRoot.render(React.createElement(Coordinator, { sessionId: 'sess_2' }))
  })
  await act(async () => { await sleep(20) })
  await act(async () => {
    coordRoot.render(React.createElement(Coordinator, { sessionId: 'sess_1' }))
  })
  await act(async () => { await sleep(30) })
  assert.equal(openTabCalls.filter((c) => c.sid === 'sess_1').length, 1)

  // 3. Blank DraftTabBody is chromeless (no redundant "Draft" title bar, no disabled Ghost/Map, only quiet `⋯`)
  const bodyContainer = dom.window.document.createElement('div')
  const titleContainer = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(bodyContainer)
  dom.window.document.body.appendChild(titleContainer)
  const bodyRoot = createRoot(bodyContainer)
  const titleRoot = createRoot(titleContainer)
  t.after(() => act(() => { bodyRoot.unmount(); titleRoot.unmount() }))

  const useTabInfo1 = () => ({
    tab: { visible: true, id: 'tab_draft_1', contentId: 'sidebar://stet-draft/t1', kind: STET_DRAFT_TAB_KIND },
  })
  const useTabInfo2 = () => ({
    tab: { visible: true, id: 'tab_draft_2', contentId: 'sidebar://stet-draft/t2', kind: STET_DRAFT_TAB_KIND },
  })
  await act(async () => {
    bodyRoot.render(React.createElement(palette.DraftTabBody, { sessionId: 'sess_1', useTabInfo: useTabInfo1 }))
    titleRoot.render(React.createElement(palette.DraftTabTitle, { sessionId: 'sess_1', useTabInfo: useTabInfo1 }))
  })
  await act(async () => { await sleep(40) })

  assert.equal(hostMock.state.nodes.length, 0, 'opening an empty thread draft mints zero vault nodes')
  const lazyInput = bodyContainer.querySelector('[data-stet-draft-lazy-input]')
  assert.ok(lazyInput, 'lazy blank textarea renders immediately for unbound thread')
  assert.equal(bodyContainer.querySelector('.stet-wb-header'), null, 'blank scratchpad omits redundant header chrome')
  assert.equal(bodyContainer.querySelector('.stet-wb-title'), null, 'sidebar-tab mode never duplicates the tab title inside the body')
  assert.equal(bodyContainer.querySelector('[data-stet-palette-ghost-toggle]'), null, 'no disabled Ghost button on blank scratchpad')
  assert.equal(bodyContainer.querySelector('[data-stet-palette-burst-map-toggle]'), null, 'no disabled Map button on blank scratchpad')
  assert.ok(bodyContainer.querySelector('[data-stet-palette-more-toggle]'), 'quiet overflow menu button is available on blank scratchpad')
  assert.equal(bodyContainer.querySelector('[data-stet-palette-pin-chat]'), null, 'Pin chat is removed in thread-subordinate mode')
  assert.match(titleContainer.textContent, /Draft/)

  // 4. Typing in the lazy blank sheet + focusout materializes a Stet draft: slim header (still NO redundant title),
  //    enabled Ghost/Map sub-toggles, NO Attach button, and selection-gated Quote selection footer.
  const nativeSetter = Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, 'value').set
  await act(async () => {
    nativeSetter.call(lazyInput, '# Induction Notes\n\nFirst insight.\n\n')
    lazyInput.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
    lazyInput.dispatchEvent(new dom.window.FocusEvent('focusout', { bubbles: true }))
    await sleep(100)
  })
  assert.equal(hostMock.state.nodes.length, 1)
  const mintedDocId = hostMock.state.nodes[0].id
  assert.equal(mountedHandles.get(mintedDocId).getText(), '# Induction Notes\n\nFirst insight.\n\n', 'lazy-textarea -> CM6 handoff preserves trailing newlines')
  assert.equal(palette.paletteStore.getSessionDocId('sess_1'), mintedDocId)
  assert.ok(hostMock.calls.some((c) => c.method === 'set_active_composition' && c.params?.session_id === 'sess_1' && c.params?.doc_id === mintedDocId))
  assert.match(titleContainer.textContent, /Induction Notes/)
  assert.equal(bodyContainer.querySelector('.stet-wb-title'), null, 'populated Draft tab keeps title exclusively in the tab chip')
  assert.equal(bodyContainer.querySelector('[data-stet-palette-ghost-toggle]'), null, 'Ghost viewer button stays absent in Draft tab')
  assert.ok(bodyContainer.querySelector('[data-stet-palette-burst-map-toggle]'), 'Map sub-toggle appears once populated')

  // Clicking ◈ Map when native right-sidebar handler is wired opens the native Burst & Meme Map panel (not overlay drawer)
  const burstMapOpened = []
  const detachBurstHandler = palette.setOpenBurstMapHandler((req) => { burstMapOpened.push(req) })
  await act(async () => {
    bodyContainer.querySelector('[data-stet-palette-burst-map-toggle]').click()
    await sleep(15)
  })
  assert.deepEqual(burstMapOpened, [{ sessionId: 'sess_1', docId: mintedDocId }])
  assert.equal(bodyContainer.querySelector('[data-stet-v8-graph-drawer]'), null, 'native panel mode avoids overlay drawer')
  detachBurstHandler()

  // Native BurstMapTabBody & BurstMapTabTitle render full panel with BurstSemanticMap
  const mapContainer = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(mapContainer)
  const mapRoot = createRoot(mapContainer)
  t.after(() => act(() => mapRoot.unmount()))
  await act(async () => {
    mapRoot.render(React.createElement(React.Fragment, null,
      React.createElement(palette.BurstMapTabTitle),
      React.createElement(palette.BurstMapTabBody, {
        sessionId: 'sess_1',
        useTabInfo: () => ({ tab: { visible: true, id: 'tab_map_1', navigation: { params: { docId: mintedDocId } } } }),
      })))
    await sleep(30)
  })
  assert.ok(mapContainer.querySelector('[data-stet-burst-map-tab-title]'))
  assert.ok(mapContainer.querySelector('[data-stet-burst-map-panel]'))
  assert.ok(mapContainer.querySelector('[data-stet-v8-burst-map]'))
  assert.ok(mapContainer.querySelector('[data-stet-bmap-resize-bar]'), 'BurstMapTabBody renders horizontal resize bar')

  assert.equal(bodyContainer.querySelector('[data-stet-palette-attach]'), null, 'Attach draft button is removed (thread reads Draft live)')
  assert.equal(bodyContainer.querySelector('[data-stet-palette-quote]'), null, 'Quote selection footer stays hidden with no selection')

  // Selecting text reveals Quote selection; collapsing selection hides footer again
  const mountedHandle = mountedHandles.get(mintedDocId)
  assert.ok(mountedHandle)
  await act(async () => {
    mountedHandle.simulateSelection(true)
    await sleep(15)
  })
  assert.ok(bodyContainer.querySelector('[data-stet-palette-quote]'), 'Quote selection appears when text is selected')
  await act(async () => {
    mountedHandle.simulateSelection(false)
    await sleep(15)
  })
  assert.equal(bodyContainer.querySelector('[data-stet-palette-quote]'), null, 'Quote selection hides once selection clears')

  // 5. Opening a second Draft tab in the SAME thread keeps Tab 1's draft intact and gives Tab 2 a fresh blank sheet
  await act(async () => {
    bodyRoot.render(React.createElement(palette.DraftTabBody, { sessionId: 'sess_1', useTabInfo: useTabInfo2 }))
    titleRoot.render(React.createElement(palette.DraftTabTitle, { sessionId: 'sess_1', useTabInfo: useTabInfo2 }))
    await sleep(40)
  })
  assert.equal(palette.paletteStore.getTabDocId(makeDraftTabKey('sess_1', 'sidebar://stet-draft/t1')), mintedDocId, 'Tab 1 preserves its draft')
  assert.equal(palette.paletteStore.getTabDocId(makeDraftTabKey('sess_1', 'sidebar://stet-draft/t2')), null, 'Tab 2 starts completely blank')
  assert.ok(bodyContainer.querySelector('[data-stet-draft-lazy-input]'), 'Tab 2 renders chromeless blank scratchpad')
  assert.match(titleContainer.textContent, /Draft/)

  // 6. Sharing the same doc in sess_2 displays `shared · 2`, and `⋯ -> Clear draft` detaches sess_2's tab back to blank
  const tabKeySess2 = makeDraftTabKey('sess_2', 'sidebar://stet-draft/t2')
  await act(async () => {
    palette.paletteStore.bindTab(tabKeySess2, mintedDocId, { sessionId: 'sess_2' })
    bodyRoot.render(React.createElement(palette.DraftTabBody, { sessionId: 'sess_2', useTabInfo: useTabInfo2 }))
    await sleep(40)
  })
  const sharedPill = bodyContainer.querySelector('[data-stet-draft-shared-count="2"]')
  assert.ok(sharedPill, 'shared count pill appears when 2 tabs mount the same draft')

  await act(async () => {
    bodyContainer.querySelector('[data-stet-palette-more-toggle]').click()
    await sleep(15)
  })
  assert.ok(bodyContainer.querySelector('[data-stet-palette-file-toggle]'), 'Load or save file lives quietly inside ⋯ menu')
  assert.ok(bodyContainer.querySelector('[data-stet-palette-all-toggle]'), 'Mount vault note lives quietly inside ⋯ menu')
  const clearBtn = bodyContainer.querySelector('[data-stet-draft-clear]')
  assert.ok(clearBtn, 'Clear draft option appears inside ⋯ menu')
  await act(async () => {
    clearBtn.click()
    await sleep(30)
  })
  assert.equal(palette.paletteStore.getTabDocId(tabKeySess2), null)
  assert.equal(palette.paletteStore.getTabDocId(makeDraftTabKey('sess_1', 'sidebar://stet-draft/t1')), mintedDocId, 'clearing sess_2 tab leaves sess_1 tab bound')
  assert.ok(bodyContainer.querySelector('[data-stet-draft-lazy-input]'), 'cleared tab returns to clean chromeless blank scratchpad')
  assert.equal(bodyContainer.querySelector('.stet-wb-header'), null)

  // 7. Closing Tab 1 (`×`) deletes the uncommitted draft via `shred_scratchpad` and clears host session binding
  const closeOutcome = palette.handleDraftTabClosed({
    sessionId: 'sess_1',
    tab: { id: 'tab_draft_1', contentId: 'sidebar://stet-draft/t1', kind: STET_DRAFT_TAB_KIND },
    sidebarRight: { tabsIn: () => [] },
  })
  await act(async () => { await sleep(40) })
  assert.equal(closeOutcome.closedDocId, mintedDocId)
  assert.equal(closeOutcome.deleted, true, 'closing an uncommitted Draft tab deletes/shreds the draft')
  assert.ok(hostMock.calls.some((c) => c.method === 'shred_scratchpad' && c.params?.doc_id === mintedDocId))
  assert.ok(hostMock.calls.some((c) => c.method === 'set_active_composition' && c.params?.session_id === 'sess_1' && c.params?.doc_id === null))
  assert.equal(palette.paletteStore.getTabDocId(makeDraftTabKey('sess_1', 'sidebar://stet-draft/t1')), null)

  // Reopening Draft in a fresh tab (t3) after close gives a clean blank scratchpad
  const useTabInfo3 = () => ({
    tab: { visible: true, id: 'tab_draft_3', contentId: 'sidebar://stet-draft/t3', kind: STET_DRAFT_TAB_KIND },
  })
  await act(async () => {
    bodyRoot.render(React.createElement(palette.DraftTabBody, { sessionId: 'sess_1', useTabInfo: useTabInfo3 }))
    titleRoot.render(React.createElement(palette.DraftTabTitle, { sessionId: 'sess_1', useTabInfo: useTabInfo3 }))
    await sleep(40)
  })
  assert.ok(bodyContainer.querySelector('[data-stet-draft-lazy-input]'), 'reopened Draft tab starts fresh & blank')
  assert.match(titleContainer.textContent, /Draft/)

  // 8. Closing a committed Edition draft detaches cleanly WITHOUT shredding it
  const committedDoc = {
    id: 'doc_committed',
    parent_id: null,
    kind: 'motif',
    visibility: 'public',
    content: '# Committed Essay\n\nSettled prose.',
    meta_json: JSON.stringify({ edition: 1 }),
    local_meta_json: JSON.stringify({ essay: true, pinned: true, title: 'Committed Essay' }),
    created_at: Date.now(),
  }
  hostMock.state.nodes.push(committedDoc)
  palette.paletteStore.setFieldState(hostMock.state)
  const committedTabKey = makeDraftTabKey('sess_1', 'sidebar://stet-draft/t4')
  palette.paletteStore.bindTab(committedTabKey, committedDoc.id, { sessionId: 'sess_1' })
  const shredCountBefore = hostMock.calls.filter((c) => c.method === 'shred_scratchpad').length
  const committedClose = palette.handleDraftTabClosed({
    sessionId: 'sess_1',
    tab: { id: 'tab_draft_4', contentId: 'sidebar://stet-draft/t4', kind: STET_DRAFT_TAB_KIND },
    sidebarRight: { tabsIn: () => [] },
  })
  await act(async () => { await sleep(20) })
  assert.equal(committedClose.deleted, false, 'committed Edition is preserved on tab close')
  assert.equal(hostMock.calls.filter((c) => c.method === 'shred_scratchpad').length, shredCountBefore)
  assert.equal(palette.paletteStore.getTabDocId(committedTabKey), null)
})

test('Ghost Replay and Margin Rail strictly scope cuts and echoes to the active draft (zero cross-draft ghost leaks)', () => {
  const state = {
    nodes: [
      {
        id: 'doc_old',
        parent_id: null,
        kind: 'motif',
        visibility: 'public',
        content: '# Old Draft\n\nOld text about local vaults and memory.',
        meta_json: '{}',
        local_meta_json: JSON.stringify({ essay: true, title: 'Old Draft' }),
        created_at: 1000,
      },
      {
        id: 'burst_old_1',
        parent_id: 'doc_old',
        kind: 'snapshot',
        visibility: 'public',
        content: '[cut] − Discarded paragraph about local vaults and memory.',
        meta_json: JSON.stringify({ burst: { burst_ord: 0, deleted_text: 'Discarded paragraph about local vaults and memory.' } }),
        local_meta_json: '{}',
        created_at: 1100,
      },
      {
        id: 'doc_shredded',
        parent_id: null,
        kind: 'motif',
        visibility: 'vault_only',
        content: 'Shredded note about local vaults and memory.',
        meta_json: '{}',
        local_meta_json: JSON.stringify({ ui_state: 'pruned', shredded: true }),
        created_at: 1200,
      },
      {
        id: 'doc_fresh',
        parent_id: null,
        kind: 'motif',
        visibility: 'public',
        content: '# Fresh Draft\n\nNew draft discussing local vaults and memory cleanly.',
        meta_json: '{}',
        local_meta_json: JSON.stringify({ essay: true, title: 'Fresh Draft' }),
        created_at: 2000,
      },
    ],
    arrows: [
      {
        id: 'arr_sup',
        source_id: 'doc_old',
        target_id: 'doc_shredded',
        role: 'associative',
        type: 'supersedes',
        status: 'canon',
      },
    ],
    dpo_pairs: [
      {
        id: 'dpo_from_old',
        meme_or_node_id: 'burst_old_1',
        prompt_context: 'block:b_0 burst:1',
        preferred_text: 'Local vaults preserve memory.',
        rejected_text: 'Cloud servers destroy local vaults and memory.',
        signal_source: 'burst_rewrite',
      },
    ],
    live_projections: [],
  }

  const freshDoc = state.nodes.find((n) => n.id === 'doc_fresh')
  const oldDoc = state.nodes.find((n) => n.id === 'doc_old')

  const freshGhost = buildEssayGhostModel({
    activeDoc: freshDoc,
    liveText: freshDoc.content,
    state,
  })
  assert.equal(freshGhost.cuts.length, 0, 'brand-new draft inherits ZERO ghost cuts from older drafts')

  const oldGhost = buildEssayGhostModel({
    activeDoc: oldDoc,
    liveText: oldDoc.content,
    state,
  })
  assert.equal(oldGhost.cuts.length, 2, 'older draft still sees its own burst & DPO cuts')

  const freshMargin = buildParagraphMarginAttachments({
    docId: freshDoc.id,
    blocks: [{ block_id: 'b_0', ordinal: 0, kind: 'paragraph', content: freshDoc.content }],
    state,
    ghostModel: freshGhost,
  })
  assert.equal(freshMargin.all.length, 0, 'brand-new draft Margin Rail shows ZERO ghosts from old or shredded drafts')
})

test('built @stet/dsh-draft client bundle activates cleanly in real @deepseek-ai/cordis without TypeError: Invalid effect', async (t) => {
  const cordisPath = join(
    dirname(dirname(process.execPath)),
    'lib',
    'node_modules',
    '@deepseek-ai',
    'dsh',
    'node_modules',
    '@deepseek-ai',
    'cordis',
    'lib',
    'index.js',
  )
  if (!existsSync(cordisPath)) {
    t.skip('@deepseek-ai/cordis not installed alongside active Node prefix')
    return
  }

  const clientPath = fileURLToPath(new URL('../client.js', import.meta.url))
  const bundleSource = readFileSync(clientPath, 'utf8')
  let bundleEntry = null
  const sandbox = {
    window: { __ModuleLoader__: { load(entry) { bundleEntry = entry } } },
    self: {},
    globalThis: {},
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    URL,
    TextEncoder,
    TextDecoder,
    atob,
    btoa,
    Uint8Array,
    ArrayBuffer,
    DataView,
    WebAssembly,
  }
  sandbox.self = sandbox.window
  sandbox.globalThis = sandbox
  vm.runInNewContext(bundleSource, sandbox, { filename: clientPath })
  assert.equal(bundleEntry?.id, '@stet/dsh-draft')
  const plugin = bundleEntry.factory((mod) => {
    if (mod === 'react') return React
    if (mod === 'react-dom') return ReactDOM
    throw new Error(`unexpected require(${mod})`)
  })

  const { Context } = await import(pathToFileURL(cordisPath).href)
  for (const deferSidebar of [false, true]) {
    const root = new Context()
    const loggedErrors = []
    root.logger = {
      error: (...args) => loggedErrors.push(args),
      warn() {},
      info() {},
    }
    const registeredTabs = []
    const registeredSlots = []
    root.provide('slots')
    root.set('slots', {
      inject(_name, cb) { return cb() },
      register(spec) { registeredSlots.push(spec); return () => {} },
    })
    root.provide('layout')
    root.set('layout', { selectPanel() {} })

    if (!deferSidebar) {
      root.provide('sidebarRight')
      root.set('sidebarRight', { registerCloseHandler() { return () => {} } })
      root.provide('sidebarRightTabs')
      root.set('sidebarRightTabs', { register(def) { registeredTabs.push(def); return () => {} } })
    }

    const fiber = root.plugin(plugin)
    await fiber.await()
    assert.equal(fiber._error, undefined, `expected clean activation (deferSidebar=${deferSidebar})`)
    assert.equal(loggedErrors.length, 0, `expected zero Cordis errors (deferSidebar=${deferSidebar})`)

    if (deferSidebar) {
      root.provide('sidebarRight')
      root.set('sidebarRight', { registerCloseHandler() { return () => {} } })
      root.provide('sidebarRightTabs')
      root.set('sidebarRightTabs', { register(def) { registeredTabs.push(def); return () => {} } })
      await new Promise((resolve) => setTimeout(resolve, 20))
    }

    assert.ok(registeredTabs.some((d) => d.id === STET_DRAFT_TAB_ID && d.kind === STET_DRAFT_TAB_KIND))
    assert.ok(registeredTabs.some((d) => d.id === STET_BURST_MAP_TAB_ID && d.kind === STET_BURST_MAP_TAB_KIND))
    assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab' && s.key === STET_DRAFT_TAB_ID))
    assert.ok(registeredSlots.some((s) => s.name === 'sidebar.right.pane.tab' && s.key === STET_BURST_MAP_TAB_ID))
    assert.ok(registeredSlots.some((s) => s.name === 'conversation.session.header.actions' && s.id === 'stet-draft-coordinator'))
  }
})
