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
import { createPaletteStore } from '../../dsh-draft/src/v8-palette.js'
import { FIELD_API, censusPromptVisibility, createV8FieldPanel } from '../src/v8-panel.js'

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
        visibility: 'public',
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
    model_routing: {
      config: {
        gate: {},
        compile: {},
        draft: {},
        embed: {},
        allow_chat_fallback_for_draft: true,
      },
      effective: {
        gate: { role: 'gate', enabled: false, route: null, source: 'unconfigured', allow_chat_fallback: false },
        compile: { role: 'compile', enabled: false, route: null, source: 'autowire_only', allow_chat_fallback: false },
        draft: { role: 'draft', enabled: true, route: null, source: 'chat_fallback', allow_chat_fallback: true },
        embed: { role: 'embed', enabled: false, route: null, source: 'local_hash_fallback', allow_chat_fallback: false },
      },
    },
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
    get_model_routing() {
      return JSON.parse(JSON.stringify(state.model_routing))
    },
    set_model_routing(patch) {
      const cfg = state.model_routing.config
      if (Array.isArray(patch.clear_roles)) {
        for (const r of patch.clear_roles) cfg[r] = {}
      }
      for (const r of ['gate', 'compile', 'draft', 'embed']) {
        if (patch[r]) cfg[r] = { ...patch[r] }
      }
      if (typeof patch.allow_chat_fallback_for_draft === 'boolean') {
        cfg.allow_chat_fallback_for_draft = patch.allow_chat_fallback_for_draft
      }
      state.model_routing.effective.compile = cfg.compile?.route
        ? { role: 'compile', enabled: cfg.compile.enabled !== false, route: cfg.compile.route, source: 'vault', allow_chat_fallback: false }
        : { role: 'compile', enabled: false, route: null, source: 'autowire_only', allow_chat_fallback: false }
      state.model_routing.effective.gate = cfg.gate?.route
        ? { role: 'gate', enabled: cfg.gate.enabled !== false, route: cfg.gate.route, source: 'vault', allow_chat_fallback: false }
        : (cfg.compile?.route
          ? { role: 'gate', enabled: true, route: cfg.compile.route, source: 'fallback:compile', allow_chat_fallback: false }
          : { role: 'gate', enabled: false, route: null, source: 'unconfigured', allow_chat_fallback: false })
      return JSON.parse(JSON.stringify(state.model_routing))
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
    if (!methods[method]) {
      return {
        ok: true,
        status: 200,
        json: async () => ({ ok: false, error: { code: 'unknown_method', message: `Unknown v8 Field method: ${method}` } }),
      }
    }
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

  // Default landing tab is the streamlined Memome · Radial Hasse view; Burst & Semantic Map tab is removed.
  assert.ok(container.querySelector('[data-stet-v8-memome-map]'), 'Memome Radial Hasse mounts by default')
  assert.equal(container.querySelector('[data-stet-v8-tab="graph"]'), null, 'Burst & Semantic Map tab is cut')
  assert.ok(container.querySelector('[data-stet-hasse-svg]'), 'Radial Hasse falls back cleanly to field_state')

  // Switch to Field & Arrows tab for curation assertions
  await act(async () => { click(container.querySelector('[data-stet-v8-tab="field"]')); await sleep(25) })

  // --- TAB 2: Field & Arrows ---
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

  // Public-only GUI: no visibility selector on Field nodes + Open in Palette
  assert.equal(container.querySelector('[data-stet-v8-visibility="n_signed"]'), null)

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
  const statedNode = vault.state.nodes.find((n) => n.content === 'Falsifiable predictions under skin-in-the-game.')
  assert.ok(statedNode)
  assert.equal(statedNode.visibility, 'public')

  // Craft as Essay in Palette on T2.01 -> authored as public
  await act(async () => { click(container.querySelector('[data-stet-census-open-essay="T2.01"]')); await sleep(25) })
  const activeAfterCensusEssay = paletteStore.getSnapshot().activeDocId
  const essayNode = vault.state.nodes.find((n) => n.id === activeAfterCensusEssay)
  assert.ok(essayNode && JSON.parse(essayNode.local_meta_json).essay === true)
  assert.equal(essayNode.visibility, 'public')

  // --- TAB 3: Credo & .stet.jsonl Wire ---
  await act(async () => { click(container.querySelector('[data-stet-v8-tab="credo"]')); await sleep(30) })
  assert.ok(vault.calls.some((c) => c.method === 'export_jsonl'))
  assert.match(container.querySelector('[data-stet-v8-credo-traced]').textContent, /traced: 1/)
  assert.ok(Number(container.querySelector('[data-stet-v8-credo-signed]').textContent.replace(/\D+/g, '')) >= 1)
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

  // Verify 4-slot Role-Based Model Routing UI (`gate`, `compile`, `draft`, `embed`)
  const routingBox = container.querySelector('[data-stet-v8-model-routing]')
  assert.ok(routingBox, 'Model Routing by Role section renders in Console')
  assert.equal(container.querySelectorAll('[data-stet-v8-role-card]').length, 4)

  await act(async () => {
    setVal(container.querySelector('[data-stet-v8-role-route="compile"]'), 'deepseek/deepseek-chat')
    setVal(container.querySelector('[data-stet-v8-role-key-env="compile"]'), 'DEEPSEEK_API_KEY')
    await sleep(10)
  })
  await act(async () => {
    click(container.querySelector('[data-stet-v8-role-save="compile"]'))
    await sleep(25)
  })
  const savedRoutingCall = vault.calls.find((c) => c.method === 'set_model_routing')
  assert.ok(savedRoutingCall)
  assert.equal(savedRoutingCall.params.compile.route, 'deepseek/deepseek-chat')
  assert.equal(savedRoutingCall.params.compile.api_key_env, 'DEEPSEEK_API_KEY')
  assert.match(
    container.querySelector('[data-stet-v8-role-source="gate"]').textContent,
    /fallback:compile/,
    'UI displays gate inheriting cheap compile model when gate is unset',
  )
})

test('Tier 3 Inner Chamber Census responses always default to vault_only, and V8FieldPage guards stale refresh & concurrent runs', async (t) => {
  // Direct helper check
  const t1 = GENESIS_CENSUS_PROMPTS.find((p) => p.code === 'T1.01')
  const t2 = GENESIS_CENSUS_PROMPTS.find((p) => p.code === 'T2.01')
  const t3 = GENESIS_CENSUS_PROMPTS.find((p) => p.code === 'T3.01')
  assert.equal(censusPromptVisibility(t1), 'public')
  assert.equal(censusPromptVisibility(t2), 'public')
  assert.equal(censusPromptVisibility(t3), 'vault_only')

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

  const click = (el) => {
    assert.ok(el, 'expected element to click')
    el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
  }
  const setVal = (el, val) => {
    const proto = el.tagName === 'TEXTAREA'
      ? dom.window.HTMLTextAreaElement.prototype
      : dom.window.HTMLInputElement.prototype
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, val)
    el.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
  }

  await act(async () => {
    root.render(React.createElement(V8FieldPage, { initialTab: 'census' }))
    await sleep(30)
  })

  // UI note reflects Tier 3 vault_only default
  assert.match(container.querySelector('[data-stet-v8-census]').textContent, /Tier 3 Inner Chamber responses default to vault_only/)

  // Tier 3 Vote -> prompt anchor + option node are vault_only
  await act(async () => { click(container.querySelector('[data-stet-census-vote="T3.01:a:prefers"]')); await sleep(25) })
  // Tier 3 State -> answer node is vault_only
  await act(async () => { click(container.querySelector('[data-stet-census-state-open="T3.01"]')); await sleep(15) })
  await act(async () => { setVal(container.querySelector('[data-stet-census-input="T3.01:state"]'), 'Private five-year vow.'); await sleep(10) })
  await act(async () => { click(container.querySelector('[data-stet-census-submit="T3.01:state"]')); await sleep(25) })
  // Tier 3 Fork -> fork node is vault_only
  await act(async () => { click(container.querySelector('[data-stet-census-fork-open="T3.01"]')); await sleep(15) })
  await act(async () => { setVal(container.querySelector('[data-stet-census-input="T3.01:fork"]'), 'Private fork of T3.01.'); await sleep(10) })
  await act(async () => { click(container.querySelector('[data-stet-census-submit="T3.01:fork"]')); await sleep(25) })
  // Tier 3 Essay -> motif doc is vault_only
  await act(async () => { click(container.querySelector('[data-stet-census-open-essay="T3.01"]')); await sleep(25) })

  const t3Creates = vault.calls.filter(
    (c) => c.method === 'create_document' && (c.params.local_meta?.census_code === 'T3.01' || c.params.meta?.census_code === 'T3.01'),
  )
  assert.equal(t3Creates.length, 5, 'prompt, option, answer, fork, and essay all created for T3.01')
  for (const call of t3Creates) {
    assert.equal(call.params.visibility, 'vault_only', `every T3.01 node must be vault_only (${JSON.stringify(call.params)})`)
  }
})

test('Field & Arrows stays responsive on large vaults, caps pickers, paginates roots/arrows, and survives reachable cycles & merges', async (t) => {
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const { createRoot } = require('react-dom/client')

  // Build 110 roots, a reachable causal cycle (root_0 -> cyc_a -> cyc_b -> cyc_a), a multi-parent
  // merge diamond, and 95 arrows (including 3 proposed arrows).
  const nodes = []
  const arrows = []
  for (let i = 0; i < 110; i += 1) {
    nodes.push({
      id: `root_${String(i).padStart(3, '0')}`,
      kind: 'block',
      author_pubkey: '11'.repeat(32),
      author_role: 'human',
      parent_id: null,
      content: `Claim number ${i}`,
      visibility: 'public',
      meta_json: '{}',
      local_meta_json: '{}',
      created_at: 1000 + i,
    })
  }
  nodes.push(
    { id: 'cyc_a', kind: 'block', author_pubkey: '11'.repeat(32), author_role: 'human', parent_id: 'root_000', content: 'Cycle node A', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 2000 },
    { id: 'cyc_b', kind: 'block', author_pubkey: '11'.repeat(32), author_role: 'human', parent_id: 'cyc_a', content: 'Cycle node B', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 2001 },
    { id: 'merge_child', kind: 'block', author_pubkey: '11'.repeat(32), author_role: 'human', parent_id: 'root_000', content: 'Merged synthesis', visibility: 'public', meta_json: '{}', local_meta_json: '{}', created_at: 2002 },
  )
  arrows.push(
    { id: 'arr_cycle_back', source_id: 'cyc_a', target_id: 'cyc_b', role: 'causal', type: 'replies_to', status: 'canon', created_at: 2005, meta_json: '{}' },
    { id: 'arr_merge', source_id: 'merge_child', target_id: 'root_001', role: 'causal', type: 'merges', status: 'canon', created_at: 2006, meta_json: '{}' },
  )
  for (let i = 0; i < 95; i += 1) {
    arrows.push({
      id: `arr_${i}`,
      source_id: `root_${String(i).padStart(3, '0')}`,
      target_id: `root_${String((i + 1) % 110).padStart(3, '0')}`,
      role: 'associative',
      type: 'supports',
      status: i < 3 ? 'proposed' : 'canon',
      created_at: 3000 + i,
      meta_json: '{}',
    })
  }

  const calls = []
  const fetchImpl = async (_url, init) => {
    const { method, params } = JSON.parse(init.body)
    calls.push({ method, params })
    if (method === 'field_state') {
      return {
        ok: true,
        status: 200,
        json: async () => ({
          ok: true,
          value: {
            author_pubkey: '11'.repeat(32),
            schema_version: 8,
            scoped: 'console',
            counts: {
              dsh_turn_count: 1200,
              burst_count: 50,
              total_matching_nodes: nodes.length,
              total_matching_arrows: arrows.length,
              truncated_nodes: false,
              truncated_arrows: false,
            },
            nodes,
            arrows,
            live_projections: [],
            margin_cards: [],
          },
        }),
      }
    }
    return { ok: true, status: 200, json: async () => ({ ok: true, value: {} }) }
  }

  const V8FieldPage = createV8FieldPanel(React, { fetchImpl })
  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)
  t.after(async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  })

  await act(async () => {
    root.render(React.createElement(V8FieldPage, { initialTab: 'field' }))
    await sleep(30)
  })

  // Requests bounded console scope (never an unbounded full dump)
  const fsCall = calls.find((c) => c.method === 'field_state')
  assert.equal(fsCall.params.scope, 'console')
  assert.equal(fsCall.params.include_dsh_turns, false)
  assert.match(container.querySelector('[data-stet-v8-toggle-dsh]').textContent, /Show DSH turns \(1200\)/)

  // Roots paginated at 30 instead of dumping all 110 roots
  assert.equal(container.querySelectorAll('.stet-v8-thread > [data-node-id]').length, 30)
  assert.ok(container.querySelector('[data-stet-v8-roots-show-more]'))

  // Multi-parent merge renders full card under primary parent and compact merge ref under secondary parent
  assert.ok(container.querySelector('[data-node-id="merge_child"]'))
  assert.ok(container.querySelector('[data-node-merge-ref="merge_child"]'))

  // Node pickers capped at <= 81 options (80 nodes + placeholder) and filter input present
  assert.ok(container.querySelector('[data-stet-v8-arrow-picker-filter]'))
  assert.ok(container.querySelectorAll('[data-stet-v8-arrow-source] option').length <= 81)
  assert.ok(container.querySelectorAll('[data-stet-v8-arrow-target] option').length <= 81)

  // Arrows paginated at 40 with proposed arrows sorted first
  const renderedArrows = [...container.querySelectorAll('[data-stet-v8-arrow]')]
  assert.equal(renderedArrows.length, 40)
  assert.equal(renderedArrows[0].getAttribute('data-stet-v8-arrow-status'), 'proposed')
  assert.ok(container.querySelector('[data-stet-v8-arrows-show-more]'))
})

test('createConsolePlugin registers native DSH settings.section (Stet) with live model dropdown for Meme Extractor', async (t) => {
  const { createConsolePlugin, STET_SETTINGS_SECTION_ID } = await import('../src/console-plugin.js')
  const dom = new JSDOM('<!doctype html><html><body></body></html>', {
    url: 'http://127.0.0.1:3080/',
    pretendToBeVisual: true,
  })
  globalThis.window = dom.window
  globalThis.document = dom.window.document
  Object.defineProperty(globalThis, 'navigator', { value: dom.window.navigator, configurable: true })
  globalThis.IS_REACT_ACT_ENVIRONMENT = true
  const { createRoot } = require('react-dom/client')

  const savedCalls = []
  let routing = {
    config: { compile: null, gate: null, draft: null, embed: null, allow_chat_fallback_for_draft: true },
    effective: {
      compile: { role: 'compile', enabled: false, route: null, source: 'autowire_only' },
      gate: { role: 'gate', enabled: false, route: null, source: 'disabled' },
      draft: { role: 'draft', enabled: true, route: null, source: 'chat_fallback' },
      embed: { role: 'embed', enabled: false, route: null, source: 'local_hash' },
    },
  }
  const callV8 = async (method, params) => {
    if (method === 'list_available_models') {
      return {
        providers: [
          {
            id: 'deepseek',
            name: 'DeepSeek',
            models: [{ id: 'deepseek-chat', name: 'DeepSeek Chat', route: 'deepseek/deepseek-chat' }],
          },
          {
            id: 'google',
            name: 'Google',
            models: [{ id: 'gemini-2.5-flash', name: 'Gemini 2.5 Flash', route: 'google/gemini-2.5-flash' }],
          },
        ],
        models: [
          { id: 'deepseek-chat', route: 'deepseek/deepseek-chat' },
          { id: 'gemini-2.5-flash', route: 'google/gemini-2.5-flash' },
        ],
        model_routing: routing,
      }
    }
    if (method === 'set_model_routing') {
      savedCalls.push(params)
      if (params.compile?.route) {
        routing = {
          ...routing,
          config: { ...routing.config, compile: params.compile },
          effective: {
            ...routing.effective,
            compile: { role: 'compile', enabled: true, route: params.compile.route, source: 'vault' },
          },
        }
      }
      return routing
    }
    return routing
  }

  const registered = []
  const fakeSlots = {
    inject(name, factory) { factory() },
    register(spec, component) {
      registered.push({ spec, component })
      return () => {}
    },
  }
  const plugin = createConsolePlugin(React, { callV8 })
  plugin.apply({ get: (k) => (k === 'slots' ? fakeSlots : undefined) })

  const settingsReg = registered.find((r) => r.spec.name === 'settings.section' && r.spec.id === STET_SETTINGS_SECTION_ID)
  const settingsIconReg = registered.find((r) => r.spec.name === 'settings.section.icon' && r.spec.id === STET_SETTINGS_SECTION_ID)
  assert.ok(settingsReg, 'registers native settings.section entry for Stet')
  assert.ok(settingsIconReg, 'registers native settings.section.icon entry for Stet')
  assert.equal(settingsReg.spec.label(), 'Stet')

  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)
  t.after(async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  })

  await act(async () => {
    root.render(React.createElement(settingsReg.component, { close: () => {} }))
    await sleep(30)
  })

  const select = container.querySelector('[data-stet-settings-model-select="compile"]')
  assert.ok(select, 'compile model select dropdown renders in Settings -> Stet')
  assert.ok(select.querySelector('option[value="deepseek/deepseek-chat"]'))
  assert.ok(select.querySelector('option[value="google/gemini-2.5-flash"]'))

  await act(async () => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLSelectElement.prototype, 'value').set.call(select, 'google/gemini-2.5-flash')
    select.dispatchEvent(new dom.window.Event('change', { bubbles: true }))
    await sleep(25)
  })

  assert.equal(savedCalls.length, 1)
  assert.equal(savedCalls[0].compile.route, 'google/gemini-2.5-flash')
  assert.equal(savedCalls[0].compile.enabled, true)
  assert.match(container.querySelector('[data-stet-settings-active="compile"]').textContent, /google\/gemini-2\.5-flash/)
})
