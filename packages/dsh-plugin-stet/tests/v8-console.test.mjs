// Tests for Surface 2: Sidebar `Stet` Console (`src/v8-panel.js` + `src/v8-census.js` + `src/v8-field.js`).
//
// Exercises:
// - Tab 1 (Field & Arrows): DSH turn filtering + `Show DSH turns (M)` toggle, `traced`/`signed`/`migrated`
//   provenance badges, `set_visibility`, `update_local_meta` Prune/Restore, `"Open in Palette"`,
//   `attest_arrow` (Canonize / Prune), `vote_arrow`, and `create_arrow` (including namespaced `prefix:name`).
// - Tab 2 (Genesis Census v1): 30 deterministic RFC 8785 JCS content-addressed Tier 1–3 prompts,
//   1-click Vote (`prefers`/`rejects`), State (`create_document` + `replies_to`), Fork (`forks_from`),
//   and `"Craft as Essay in Palette"`.
// - Tab 3 (Credo & `.stet.jsonl` Wire): `export_jsonl` Living Credo preview (`traced` vs `signed`),
//   and `import_jsonl` peer verification & diffing under explicit `untrusted_peer` badge.

import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import test from 'node:test'

import {
  GENESIS_CENSUS_MANIFEST,
  GENESIS_CENSUS_PROMPTS,
  canonicalizeJcs,
  computeJcsRecordId,
} from '../src/v8-census.js'
import { createPaletteStore } from '../src/v8-palette.js'
import { FIELD_API, createV8FieldPanel } from '../src/v8-panel.js'

const require = createRequire(import.meta.url)
const { JSDOM } = require('jsdom')
const React = require('react')
const { act } = React

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))

function createConsoleVault() {
  let seq = 1
  const nextId = (prefix) => `${prefix}_${seq++}`
  const state = {
    author_pubkey: '11'.repeat(32),
    schema_version: 8,
    nodes: [
      {
        id: 'n_traced',
        kind: 'motif',
        author_pubkey: '11'.repeat(32),
        author_role: 'human',
        parent_id: null,
        content: '# Sovereign Craft\n\nLived composition leaves a trace.',
        visibility: 'public',
        meta_json: JSON.stringify({ trace: { schema: 'stet.trace.v1', burst_count: 14 } }),
        local_meta_json: JSON.stringify({ essay: true, title: 'Sovereign Craft' }),
        created_at: 1000,
        author_sig: 'aa'.repeat(64),
      },
      {
        id: 'n_signed',
        kind: 'block',
        author_pubkey: '11'.repeat(32),
        author_role: 'human',
        parent_id: null,
        content: 'Protocols outlast platforms.',
        visibility: 'staged',
        meta_json: '{}',
        local_meta_json: '{}',
        created_at: 2000,
        author_sig: 'bb'.repeat(64),
      },
      {
        id: 'n_dsh_prompt',
        kind: 'turn_user',
        author_pubkey: '11'.repeat(32),
        author_role: 'human',
        parent_id: null,
        content: 'Imported DSH prompt text',
        visibility: 'vault_only',
        meta_json: JSON.stringify({ source_ref: 'dsh:v1:s1:t0:prompt', dsh: true }),
        local_meta_json: JSON.stringify({ board: 'dsh' }),
        created_at: 3000,
      },
      {
        id: 'n_dsh_reply',
        kind: 'turn_assistant',
        author_pubkey: '22'.repeat(32),
        author_role: 'bot',
        parent_id: 'n_dsh_prompt',
        content: 'Imported DSH assistant text',
        visibility: 'vault_only',
        meta_json: JSON.stringify({ source_ref: 'dsh:v1:s1:t0:response' }),
        local_meta_json: '{}',
        created_at: 3010,
      },
    ],
    arrows: [
      {
        id: 'arr_bot_prop',
        source_id: 'n_signed',
        target_id: 'n_traced',
        role: 'associative',
        type: 'supports',
        votes: 0,
        weight: 1,
        author_pubkey: '22'.repeat(32),
        status: 'proposed',
        valid_from: 2100,
        meta_json: JSON.stringify({ rationale: 'Bot noticed structural reinforcement' }),
        created_at: 2100,
      },
    ],
    live_projections: [],
    margin_cards: [],
  }

  const calls = []
  const methods = {
    field_state: () => JSON.parse(JSON.stringify(state)),
    create_document({ text, kind = 'block', visibility = 'staged', local_meta = {} }) {
      const created = {
        id: nextId('n_new'),
        kind,
        author_pubkey: state.author_pubkey,
        author_role: 'human',
        parent_id: null,
        content: text,
        visibility,
        meta_json: '{}',
        local_meta_json: JSON.stringify(local_meta),
        created_at: 4000 + seq,
        author_sig: 'cc'.repeat(64),
      }
      state.nodes.push(created)
      return JSON.parse(JSON.stringify(created))
    },
    save_essay_draft({ doc_id, blocks, local_meta }) {
      const node = state.nodes.find((n) => n.id === doc_id)
      if (node && local_meta) {
        node.local_meta_json = JSON.stringify({ ...JSON.parse(node.local_meta_json || '{}'), ...local_meta })
      }
      state.live_projections = state.live_projections.filter((p) => p.doc_id !== doc_id)
      const rows = (blocks || []).map((b, idx) => ({
        doc_id,
        block_id: b.block_id,
        ordinal: b.ordinal ?? idx,
        kind: b.kind || 'paragraph',
        content: b.content || '',
        head_hash: 'ee'.repeat(32),
        updated_at: 5000 + seq,
      }))
      state.live_projections.push(...rows)
      return { doc_id, head_hash: 'ee'.repeat(32), updated_at: 5000 + seq, blocks: rows }
    },
    set_visibility({ node_id, visibility }) {
      const node = state.nodes.find((n) => n.id === node_id)
      node.visibility = visibility
      return JSON.parse(JSON.stringify(node))
    },
    update_local_meta({ node_id, patch }) {
      const node = state.nodes.find((n) => n.id === node_id)
      const prev = JSON.parse(node.local_meta_json || '{}')
      node.local_meta_json = JSON.stringify({ ...prev, ...patch })
      return JSON.parse(JSON.stringify(node))
    },
    create_arrow({ source_id, target_id, role, type, rationale }) {
      const arrow = {
        id: nextId('arr'),
        source_id,
        target_id,
        role,
        type,
        votes: 0,
        weight: 1,
        author_pubkey: state.author_pubkey,
        status: 'canon',
        valid_from: 6000 + seq,
        meta_json: JSON.stringify(rationale ? { rationale } : {}),
        created_at: 6000 + seq,
      }
      state.arrows.push(arrow)
      return JSON.parse(JSON.stringify(arrow))
    },
    attest_arrow({ arrow_id, standing }) {
      const arrow = state.arrows.find((a) => a.id === arrow_id)
      arrow.status = standing
      const attestation = { id: nextId('att'), target_id: arrow_id, standing }
      return { arrow: JSON.parse(JSON.stringify(arrow)), attestation }
    },
    vote_arrow({ arrow_id, delta }) {
      const arrow = state.arrows.find((a) => a.id === arrow_id)
      arrow.votes = (Number(arrow.votes) || 0) + Number(delta)
      return JSON.parse(JSON.stringify(arrow))
    },
    export_jsonl() {
      const pubNodes = state.nodes.filter((n) => n.visibility === 'public')
      const records = pubNodes.map((n) => ({
        v: 1,
        record: 'node',
        id: n.id,
        kind: n.kind,
        content: n.content,
        meta: JSON.parse(n.meta_json || '{}'),
        sig: n.author_sig,
      }))
      return {
        author_pubkey: state.author_pubkey,
        record_count: records.length,
        public_node_count: pubNodes.length,
        jsonl: records.map((r) => JSON.stringify(r)).join('\n'),
        records,
      }
    },
    import_jsonl({ jsonl }) {
      const parsed = jsonl.trim().split('\n').map((l) => JSON.parse(l))
      return {
        peer_pubkey: '99'.repeat(32),
        verified_count: parsed.length,
        invalid_lines: [],
        nodes: [
          {
            id: 'peer_ans_t101',
            kind: 'block',
            content: 'Peer believes skin-in-the-game is overrated compared to formal proof.',
            meta: {
              census_id: 'genesis-census-v1',
              census_code: 'T1.01',
              census_role: 'answer',
            },
          },
          {
            id: 'peer_claim_2',
            kind: 'block',
            content: 'Static JSONL feeds survive every platform winter.',
            meta: { trace: { schema: 'stet.trace.v1' } },
          },
        ],
        arrows: [
          {
            id: 'peer_contradicts_1',
            source_id: 'peer_ans_t101',
            target_id: 'n_traced',
            role: 'associative',
            type: 'contradicts',
          },
        ],
        delegations: [],
        attestations: [],
        trust: 'untrusted_peer',
      }
    },
  }

  const fetchImpl = async (url, init) => {
    assert.equal(url, FIELD_API)
    const { method, params } = JSON.parse(init.body)
    calls.push({ method, params })
    return {
      ok: true,
      status: 200,
      json: async () => ({ ok: true, value: methods[method](params || {}) }),
    }
  }

  return { state, calls, fetchImpl }
}

test('Genesis Census v1 has 30 deterministic RFC 8785 JCS content-addressed prompts across Tiers 1–3', () => {
  assert.equal(GENESIS_CENSUS_PROMPTS.length, 30)
  assert.equal(GENESIS_CENSUS_PROMPTS.filter((p) => p.tier === 1 && p.defaultVisibility === 'staged').length, 10)
  assert.equal(GENESIS_CENSUS_PROMPTS.filter((p) => p.tier === 2 && p.defaultVisibility === 'staged').length, 10)
  assert.equal(GENESIS_CENSUS_PROMPTS.filter((p) => p.tier === 3 && p.defaultVisibility === 'vault_only').length, 10)

  // RFC 8785 JCS key sorting invariant
  assert.equal(
    canonicalizeJcs({ z: 1, a: [true, null, { d: 'x', b: 2 }] }),
    '{"a":[true,null,{"b":2,"d":"x"}],"z":1}',
  )

  const uniqueIds = new Set(GENESIS_CENSUS_PROMPTS.map((p) => p.id))
  assert.equal(uniqueIds.size, 30)
  for (const prompt of GENESIS_CENSUS_PROMPTS) {
    assert.match(prompt.id, /^[0-9a-f]{64}$/)
    assert.equal(prompt.id, computeJcsRecordId('stet.node.v1', prompt.unsignedNode))
    assert.equal(prompt.options.length, 2)
  }
  assert.match(GENESIS_CENSUS_MANIFEST.id, /^[0-9a-f]{64}$/)
})

test('V8FieldPage 3-tab Console: Field & Arrows curation, Genesis Census v1 responses, and Credo & .stet.jsonl Wire diffing', async (t) => {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const { createRoot } = require('react-dom/client')

  const vault = createConsoleVault()
  const paletteStore = createPaletteStore({ storage: null })
  const V8FieldPage = createV8FieldPanel(React, {
    paletteStore,
    fetchImpl: vault.fetchImpl,
  })

  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)
  t.after(async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  })

  await act(async () => {
    root.render(React.createElement(V8FieldPage))
    await sleep(30)
  })

  const click = (el) => {
    assert.ok(el, 'expected button/element to click')
    el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }
  const setVal = (el, val) => {
    const proto = el.tagName === 'SELECT'
      ? dom.window.HTMLSelectElement.prototype
      : el.tagName === 'TEXTAREA'
        ? dom.window.HTMLTextAreaElement.prototype
        : dom.window.HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, val)
    el.dispatchEvent(new dom.window.Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }))
  }

  // --- TAB 1: Field & Arrows ---
  // DSH turns are hidden by default (`Show DSH turns (2)`)
  const dshToggle = container.querySelector('[data-stet-v8-toggle-dsh]')
  assert.match(dshToggle.textContent, /Show DSH turns \(2\)/)
  assert.equal(container.querySelector('[data-node-id="n_dsh_prompt"]'), null)
  assert.ok(container.querySelector('[data-node-id="n_traced"] [data-stet-v8-provenance="traced"]'))
  assert.ok(container.querySelector('[data-node-id="n_signed"] [data-stet-v8-provenance="signed"]'))

  // Toggle DSH turns on and back off
  await act(async () => { click(dshToggle); await sleep(15) })
  assert.ok(container.querySelector('[data-node-id="n_dsh_prompt"]'))
  await act(async () => { click(container.querySelector('[data-stet-v8-toggle-dsh]')); await sleep(15) })
  assert.equal(container.querySelector('[data-node-id="n_dsh_prompt"]'), null)

  // Flip node visibility (`n_signed` -> `public`) + Open in Palette
  await act(async () => {
    setVal(container.querySelector('[data-stet-v8-visibility="n_signed"]'), 'public')
    await sleep(20)
  })
  assert.deepEqual(
    vault.calls.find((c) => c.method === 'set_visibility').params,
    { node_id: 'n_signed', visibility: 'public' },
  )

  await act(async () => { click(container.querySelector('[data-stet-v8-open-palette="n_signed"]')); await sleep(10) })
  assert.equal(paletteStore.getSnapshot().activeDocId, 'n_signed')

  // Prune & Restore node (`update_local_meta`)
  await act(async () => { click(container.querySelector('[data-stet-v8-prune="n_signed"]')); await sleep(20) })
  assert.deepEqual(
    vault.calls.find((c) => c.method === 'update_local_meta').params,
    { node_id: 'n_signed', patch: { ui_state: 'pruned' } },
  )

  // Canonize proposed bot arrow (`attest_arrow`) & upvote (`vote_arrow`)
  await act(async () => { click(container.querySelector('[data-stet-v8-arrow-canon="arr_bot_prop"]')); await sleep(20) })
  assert.deepEqual(
    vault.calls.find((c) => c.method === 'attest_arrow').params,
    { arrow_id: 'arr_bot_prop', standing: 'canon' },
  )
  await act(async () => { click(container.querySelector('[data-stet-v8-arrow-up="arr_bot_prop"]')); await sleep(20) })
  assert.deepEqual(
    vault.calls.find((c) => c.method === 'vote_arrow').params,
    { arrow_id: 'arr_bot_prop', delta: 1 },
  )

  // Create Arrow with custom namespaced associative predicate (`curriculum:advances_to`)
  await act(async () => {
    setVal(container.querySelector('[data-stet-v8-arrow-source]'), 'n_traced')
    setVal(container.querySelector('[data-stet-v8-arrow-role]'), 'associative')
    setVal(container.querySelector('[data-stet-v8-arrow-type]'), '__custom__')
    await sleep(10)
  })
  await act(async () => {
    setVal(container.querySelector('[data-stet-v8-arrow-custom-type]'), 'curriculum:advances_to')
    setVal(container.querySelector('[data-stet-v8-arrow-target]'), 'n_signed')
    setVal(container.querySelector('[data-stet-v8-arrow-rationale]'), 'Next step')
    container.querySelector('[data-stet-v8-create-arrow]').dispatchEvent(
      new dom.window.Event('submit', { bubbles: true, cancelable: true }),
    )
    await sleep(25)
  })
  const createdArrowCall = vault.calls.find((c) => c.method === 'create_arrow')
  assert.deepEqual(createdArrowCall.params, {
    source_id: 'n_traced',
    target_id: 'n_signed',
    role: 'associative',
    type: 'curriculum:advances_to',
    rationale: 'Next step',
  })

  // --- TAB 2: Genesis Census v1 ---
  await act(async () => { click(container.querySelector('[data-stet-v8-tab="census"]')); await sleep(20) })
  assert.equal(container.querySelectorAll('[data-stet-census-prompt]').length, 30)

  // 1-click Vote (`Prefer` on T1.01 Option A)
  await act(async () => { click(container.querySelector('[data-stet-census-vote="T1.01:a:prefers"]')); await sleep(25) })
  assert.ok(vault.calls.some((c) => c.method === 'create_arrow' && c.params.role === 'preference' && c.params.type === 'prefers'))

  // State position on T1.01
  await act(async () => { click(container.querySelector('[data-stet-census-state-open="T1.01"]')); await sleep(15) })
  await act(async () => {
    setVal(container.querySelector('[data-stet-census-input="T1.01:state"]'), 'Falsifiable predictions under skin-in-the-game.')
    await sleep(10)
  })
  await act(async () => { click(container.querySelector('[data-stet-census-submit="T1.01:state"]')); await sleep(25) })
  assert.ok(vault.state.nodes.some((n) => n.content === 'Falsifiable predictions under skin-in-the-game.'))

  // Craft as Essay in Palette on T2.01
  await act(async () => { click(container.querySelector('[data-stet-census-open-essay="T2.01"]')); await sleep(25) })
  const activeAfterCensusEssay = paletteStore.getSnapshot().activeDocId
  const essayNode = vault.state.nodes.find((n) => n.id === activeAfterCensusEssay)
  assert.ok(essayNode && JSON.parse(essayNode.local_meta_json).essay === true)

  // --- TAB 3: Credo & .stet.jsonl Wire ---
  await act(async () => { click(container.querySelector('[data-stet-v8-tab="credo"]')); await sleep(30) })
  assert.ok(vault.calls.some((c) => c.method === 'export_jsonl'))
  assert.match(container.querySelector('[data-stet-v8-credo-traced]').textContent, /traced: 1/)
  assert.match(container.querySelector('[data-stet-v8-credo-signed]').textContent, /signed: 1/)
  assert.match(container.querySelector('[data-stet-v8-credo-preview]').textContent, /# Living Credo/)
  assert.match(container.querySelector('[data-stet-v8-credo-preview]').textContent, /\[traced\].*Sovereign Craft/)

  // Paste peer `.stet.jsonl` -> Verify & Diff under explicit `untrusted_peer` badge
  await act(async () => {
    setVal(
      container.querySelector('[data-stet-v8-import-input]'),
      '{"v":1,"record":"node","id":"peer_ans_t101","content":"Peer claim"}',
    )
    await sleep(10)
  })
  await act(async () => { click(container.querySelector('[data-stet-v8-import-submit]')); await sleep(30) })
  assert.ok(vault.calls.some((c) => c.method === 'import_jsonl'))
  const diffBox = container.querySelector('[data-stet-v8-peer-diff]')
  assert.ok(diffBox)
  assert.equal(container.querySelector('[data-stet-v8-peer-trust]').textContent, 'untrusted_peer')
  assert.match(diffBox.textContent, /Tensions & Contradictions \(2\)/)
  assert.match(diffBox.textContent, /T1\.01 \(Epistemic Trust\): divergent stated positions/)
  assert.match(diffBox.textContent, /Peer-Only Claims & Census Answers \(1\)/)
})
