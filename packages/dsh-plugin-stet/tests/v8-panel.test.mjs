import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import test from 'node:test'

import { createV8FieldPanel } from '../src/v8-panel.js'

const require = createRequire(import.meta.url)
const { JSDOM } = require('jsdom')
const React = require('react')
const { act } = React

const sleep = (ms = 0) => new Promise((resolve) => setTimeout(resolve, ms))

async function mountV8Panel() {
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

  const calls = []
  const authorPubkey = 'aa'.repeat(32)
  const mockDb = {
    nodes: [
      {
        id: 'n_traced',
        kind: 'block',
        author_pubkey: authorPubkey,
        author_role: 'human',
        parent_id: null,
        content: 'Traced essay opening',
        visibility: 'staged',
        meta_json: JSON.stringify({
          ui_state: 'canon',
          trace: {
            schema: 'stet.trace.v1',
            edit_span_ms: 120000,
            burst_count: 14,
            revision_count: 3,
            paste_ratio: 0.02,
            trace_root_hash: 'bb'.repeat(32),
          },
        }),
        created_at: 1000,
      },
      {
        id: 'n_signed',
        kind: 'block',
        author_pubkey: 'cc'.repeat(32),
        author_role: 'human',
        parent_id: null,
        content: 'Peer signed note',
        visibility: 'public',
        meta_json: '{}',
        created_at: 2000,
      },
    ],
    arrows: [
      {
        id: 'a_prop',
        source_id: 'n_traced',
        target_id: 'n_signed',
        role: 'associative',
        type: 'supports',
        weight: 1,
        status: 'proposed',
        rationale: 'Bot noticed structural alignment',
        meta_json: '{}',
        created_at: 2500,
      },
    ],
    live_projections: [],
    census: {
      seeded: false,
      prompts: [],
    },
  }

  const callHost = async (method, params = {}) => {
    calls.push({ method, params })
    switch (method) {
      case 'field_state':
        return {
          author_pubkey: authorPubkey,
          schema_version: 8,
          nodes: JSON.parse(JSON.stringify(mockDb.nodes)),
          arrows: JSON.parse(JSON.stringify(mockDb.arrows)),
          live_projections: JSON.parse(JSON.stringify(mockDb.live_projections)),
        }
      case 'set_node_visibility': {
        const target = mockDb.nodes.find((n) => n.id === params.node_id)
        if (target) target.visibility = params.visibility
        return target
      }
      case 'attest_standing': {
        const arr = mockDb.arrows.find((a) => a.id === params.target_id)
        if (arr) arr.status = params.standing
        const nd = mockDb.nodes.find((n) => n.id === params.target_id)
        if (nd) nd.standing = params.standing
        return { target_id: params.target_id, standing: params.standing }
      }
      case 'create_document': {
        const id = `n_doc_${mockDb.nodes.length + 1}`
        const created = {
          id,
          kind: 'block',
          author_pubkey: authorPubkey,
          author_role: 'human',
          parent_id: null,
          content: params.text,
          visibility: 'staged',
          meta_json: '{"ui_state":"canon"}',
          created_at: 3000 + mockDb.nodes.length,
        }
        mockDb.nodes.push(created)
        return created
      }
      case 'upsert_live_projection': {
        const row = {
          doc_id: params.doc_id,
          block_id: params.block_id,
          kind: 'paragraph',
          content: params.content,
          head_hash: 'hh'.repeat(32),
          updated_at: 4000,
        }
        mockDb.live_projections.push(row)
        return row
      }
      case 'settle_live_projections': {
        const matching = mockDb.live_projections.filter((r) => r.doc_id === params.doc_id)
        mockDb.live_projections = mockDb.live_projections.filter((r) => r.doc_id !== params.doc_id)
        const settled = matching.map((row, idx) => {
          const id = `n_settled_${mockDb.nodes.length + idx + 1}`
          mockDb.nodes.push({
            id,
            kind: 'block',
            author_pubkey: authorPubkey,
            author_role: 'human',
            parent_id: params.doc_id,
            content: row.content,
            visibility: 'staged',
            meta_json: '{}',
            created_at: 5000 + idx,
          })
          return { block_id: row.block_id, node_id: id }
        })
        return { doc_id: params.doc_id, settled, remaining: 0 }
      }
      case 'census_state':
        return JSON.parse(JSON.stringify(mockDb.census))
      case 'seed_census': {
        mockDb.census = {
          seeded: true,
          manifest_id: 'm_genesis',
          prompts: [
            {
              id: 'p_t1',
              tier: 1,
              content: 'What earns your intellectual trust?',
              options: [
                { id: 'opt_a', content: 'Skin in the game' },
                { id: 'opt_b', content: 'Credentials' },
              ],
              answers: [],
              votes: [],
            },
            {
              id: 'p_t3',
              tier: 3,
              content: 'What would you build with zero applause?',
              options: [],
              answers: [],
              votes: [],
            },
          ],
        }
        return { seeded: true, prompt_count: 2 }
      }
      case 'answer_census': {
        const prompt = mockDb.census.prompts.find((p) => p.id === params.prompt_id)
        if (prompt) {
          if (params.mode === 'vote') {
            const opt = prompt.options.find((o) => o.id === params.target_option_id)
            if (opt) opt.preference = params.preference
            prompt.votes.push(params)
          } else {
            prompt.answers.push({
              id: `ans_${prompt.answers.length + 1}`,
              mode: params.mode,
              content: params.content,
              visibility: params.visibility,
            })
          }
        }
        return { ok: true }
      }
      case 'render_credo':
        return { content: `# Living Credo (${params.format}, staged=${params.include_staged})\n- Skin in the game` }
      case 'diff_census':
        return {
          peer_pubkey: 'ee'.repeat(32),
          shared_prompts: 2,
          agreements: [{ prompt_title: 'Intellectual trust', summary: 'Both prefer skin in the game' }],
          productive_divergences: [{ prompt_title: 'Aesthetics', local: 'Austere', peer: 'Maximalist' }],
          synthesis_opportunities: [{ prompt_title: 'Agency', rationale: 'Bridge individual & institutional' }],
        }
      case 'import_peer_jsonl':
        return { nodes_imported: 4, arrows_imported: 3 }
      default:
        throw new Error(`Unexpected RPC in test: ${method}`)
    }
  }

  const Panel = createV8FieldPanel(React, { callHost })
  const container = dom.window.document.createElement('div')
  dom.window.document.body.appendChild(container)
  const root = createRoot(container)

  await act(async () => {
    root.render(React.createElement(Panel))
    await sleep(20)
  })

  const click = async (el) => {
    assert.ok(el, 'expected element to click')
    await act(async () => {
      el.dispatchEvent(new dom.window.MouseEvent('click', { bubbles: true, cancelable: true }))
      await sleep(15)
    })
  }

  const changeValue = async (el, value) => {
    assert.ok(el, 'expected input/select/textarea element')
    await act(async () => {
      const proto = el.tagName === 'SELECT'
        ? dom.window.HTMLSelectElement.prototype
        : (el.tagName === 'TEXTAREA'
          ? dom.window.HTMLTextAreaElement.prototype
          : dom.window.HTMLInputElement.prototype)
      Object.getOwnPropertyDescriptor(proto, 'value').set.call(el, value)
      el.dispatchEvent(new dom.window.Event('input', { bubbles: true }))
      el.dispatchEvent(new dom.window.Event('change', { bubbles: true }))
      await sleep(15)
    })
  }

  const cleanup = async () => {
    await act(async () => { root.unmount() })
    dom.window.close()
  }

  return { container, calls, click, changeValue, cleanup }
}

test('V8FieldPage drives Field (provenance, visibility, attestations, composer), Genesis Census, and Credo & Sync', async (t) => {
  const { container, calls, click, changeValue, cleanup } = await mountV8Panel()
  t.after(() => cleanup())

  // 1. Field tab: provenance badges, visibility switcher, standing attestations, Quick v8 Composer.
  assert.ok(container.querySelector('.stet-v8-shell'))
  const tracedCard = container.querySelector('[data-node-id="n_traced"]')
  const signedCard = container.querySelector('[data-node-id="n_signed"]')
  assert.match(tracedCard.textContent, /traced · 14 bursts/)
  assert.match(signedCard.textContent, /signed/)

  // Switch local node visibility -> set_node_visibility.
  const visSelect = container.querySelector('[data-v8-visibility="n_traced"]')
  assert.equal(visSelect.value, 'staged')
  await changeValue(visSelect, 'public')
  assert.deepEqual(
    calls.find((c) => c.method === 'set_node_visibility')?.params,
    { node_id: 'n_traced', visibility: 'public' },
  )

  // Canonize proposed arrow -> attest_standing.
  assert.ok(container.querySelector('[data-v8-review-queue]'))
  await click(container.querySelector('[data-v8-attest-canon="a_prop"]'))
  assert.deepEqual(
    calls.find((c) => c.method === 'attest_standing')?.params,
    { target_id: 'a_prop', standing: 'canon' },
  )
  assert.equal(container.querySelector('[data-v8-review-queue]'), null)

  // Quick v8 Composer -> create_document -> upsert_live_projection -> settle_live_projections.
  await changeValue(container.querySelector('[data-v8-compose-title]'), 'Protocol Thesis')
  await changeValue(container.querySelector('[data-v8-compose-body]'), 'Verify objects, never relays.')
  await click(container.querySelector('[data-v8-compose-settle]'))
  assert.equal(calls.some((c) => c.method === 'create_document' && c.params.text === 'Protocol Thesis'), true)
  assert.equal(calls.some((c) => c.method === 'upsert_live_projection' && c.params.content === 'Verify objects, never relays.'), true)
  assert.equal(calls.some((c) => c.method === 'settle_live_projections'), true)
  assert.match(container.textContent, /Verify objects, never relays\./)

  // 2. Genesis Census tab: seed_census + Vote + State + Fork.
  await click(container.querySelector('[data-v8-tab="census"]'))
  assert.ok(container.querySelector('[data-v8-seed-census]'))
  await click(container.querySelector('[data-v8-seed-census]'))
  assert.equal(calls.some((c) => c.method === 'seed_census'), true)
  assert.match(container.querySelector('[data-v8-census-progress]').textContent, /0 \/ 2 answered/)

  // Vote speed
  await click(container.querySelector('[data-census-vote-prefer="opt_a"]'))
  assert.deepEqual(
    calls.filter((c) => c.method === 'answer_census').at(-1)?.params,
    { prompt_id: 'p_t1', mode: 'vote', target_option_id: 'opt_a', preference: 'prefers' },
  )

  // State speed (Tier 3 defaults to vault_only!)
  assert.equal(container.querySelector('[data-census-visibility="p_t3"]').value, 'vault_only')
  await changeValue(container.querySelector('[data-census-input="p_t3"]'), 'A century-scale archive.')
  await click(container.querySelector('[data-census-submit="p_t3"]'))
  assert.deepEqual(
    calls.filter((c) => c.method === 'answer_census').at(-1)?.params,
    { prompt_id: 'p_t3', mode: 'state', content: 'A century-scale archive.', visibility: 'vault_only' },
  )

  // Fork speed
  await click(container.querySelector('[data-census-mode-fork="p_t1"]'))
  await changeValue(container.querySelector('[data-census-input="p_t1"]'), 'Trust depends on domain risk.')
  await click(container.querySelector('[data-census-submit="p_t1"]'))
  assert.deepEqual(
    calls.filter((c) => c.method === 'answer_census').at(-1)?.params,
    { prompt_id: 'p_t1', mode: 'fork', content: 'Trust depends on domain risk.', visibility: 'staged' },
  )
  assert.match(container.querySelector('[data-v8-census-progress]').textContent, /2 \/ 2 answered \(100%\)/)

  // 3. Credo & Sync tab: render_credo, diff_census, import_peer_jsonl.
  await click(container.querySelector('[data-v8-tab="credo"]'))
  assert.match(container.textContent, /Tier 3 Inner Chamber answers/)
  await click(container.querySelector('[data-v8-render-credo]'))
  assert.deepEqual(
    calls.find((c) => c.method === 'render_credo')?.params,
    { format: 'markdown', include_staged: true },
  )
  assert.match(container.querySelector('[data-v8-credo-output]').value, /Living Credo/)

  await changeValue(container.querySelector('[data-v8-peer-jsonl]'), '{"v":1,"record":"node","id":"peer1"}')
  await click(container.querySelector('[data-v8-diff-census]'))
  const diffBox = container.querySelector('[data-v8-diff-result]')
  assert.ok(diffBox)
  assert.match(diffBox.textContent, /Both prefer skin in the game/)
  assert.match(diffBox.textContent, /Austere/)
  assert.match(diffBox.textContent, /Bridge individual & institutional/)

  await click(container.querySelector('[data-v8-import-jsonl]'))
  assert.match(container.querySelector('[data-v8-import-result]').textContent, /4 nodes, 3 arrows/)
})
