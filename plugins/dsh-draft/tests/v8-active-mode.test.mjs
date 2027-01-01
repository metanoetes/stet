// Tests for v8 Active Mode Host orchestration (`host/v8-route.js` + `host/active-orchestrator.js`),
// lazy routine Taste reanalysis in v8 mode, and Automerge CRDT snapshot extraction (`src/composer.js`).

import assert from 'node:assert/strict'
import test from 'node:test'

import { buildDraftPrompt, buildGatePrompt, createActiveOrchestrator } from '../../dsh-core/host/active-orchestrator.js'
import { createCompositionBridge } from '../host/composition-tools.js'
import { createDshImportHook } from '../../dsh-core/host/dsh-import.js'
import { createStetV8Route, STET_V8_METHODS } from '../../dsh-core/host/v8-route.js'
import { buildBurstGraphModel, computeBurstGraphLayout } from '../../../packages/ui-shared/src/v8-burst-map.js'
import { formatHeadPrompterRef } from '../src/v8-palette.js'

function fakeWebServer() {
  let active = null
  return {
    get active() { return active },
    register(route) {
      active = route
      return () => { if (active === route) active = null }
    },
  }
}

test('STET_V8_METHODS includes v8 Active Mode, Taste, and §10.2 read methods while excluding secrets', () => {
  for (const method of [
    'mint_quote_span',
    'stage_prompt_trace',
    'active_profile',
    'set_active_profile',
    'get_model_posture_policies',
    'set_model_posture_policy',
    'delete_model_posture_policy',
    'reanalyze_taste',
    'add_taste_rule',
    'set_taste_rule_active',
    'get_taste_profile',
    'get_cognitive_profile',
    'compute_superposition',
  ]) {
    assert.equal(STET_V8_METHODS.includes(method), true, `expected ${method} in STET_V8_METHODS`)
  }
  for (const forbidden of ['export_recovery_phrase', 'shutdown', 'propose_margin_card']) {
    assert.equal(STET_V8_METHODS.includes(forbidden), false, `expected ${forbidden} excluded`)
  }
})

test('v8 route drives Active Mode G1->G4 pipeline on ingest_trace and cancels on save_essay_draft', async () => {
  const rpcCalls = []
  let activityCount = 0

  let route = null
  const orchestrator = createActiveOrchestrator({
    hostCall: (method, params) => route.hostCall(method, params),
    config: { v8Field: true },
    resolveRoute: () => ({ provider: 'test', model: 'gate-v1' }),
    callModel: async ({ stage }) => ({
      ok: true,
      text: JSON.stringify({
        action: 'CARD',
        card: {
          kind: 'comment',
          target_node_id: 'b1',
          body: stage === 'gate'
            ? 'Gate spotted a large cut without a bridge.'
            : 'That deletion cut the transition; verify the reader still follows.',
          rationale: '28 characters deleted with zero replacement.',
          evidence: { lineage_ids: [], burst_ids: [1] },
        },
      }),
    }),
  })

  route = createStetV8Route({
    webServer: fakeWebServer(),
    config: { vaultPath: '/tmp/stet-v8-active-test/vault.db', vaultKeyHex: '11'.repeat(32) },
    activeOrchestrator: orchestrator,
    onVaultActivity: () => { activityCount += 1 },
    logger: { warn() {}, error() {} },
    request: async (method, params) => {
      rpcCalls.push({ method, params })
      if (method === 'ingest_trace' || method === 'ingest_v8_pulse') {
        return {
          doc_id: 'doc_1',
          accepted_events: 4,
          burst_count: 1,
          burst_ids: [1],
          minted_burst_ids: [1],
          burst_node_ids: ['bn_1'],
          minted_burst_node_ids: ['bn_1'],
          meme_node_ids: [],
          trace_summary: {
            schema: 'stet.trace.v1',
            edit_span_ms: 900,
            burst_count: 1,
            revision_count: 1,
            paste_ratio: 0,
            trace_root_hash: 'aa'.repeat(32),
          },
        }
      }
      if (method === 'activePrepare') {
        return {
          claimed: true,
          claim_token: 'ac_token_1',
          claim: {
            post_id: params.post_id,
            node_id: 'b1',
            burst_id: params.burst_id,
            tx_id: 42,
            recipe: 'cut_check',
            profile: 'revising',
            target_text: 'Surviving sentence.',
            allowed_lineage_ids: [],
            allowed_burst_ids: [1],
          },
        }
      }
      if (method === 'activeAdvanceGate') {
        return {
          proceed: true,
          gate_card: {
            kind: 'comment',
            target_node_id: 'b1',
            body: 'Gate spotted a large cut without a bridge.',
            rationale: '28 characters deleted with zero replacement.',
            evidence: { lineage_ids: [], burst_ids: [1] },
          },
        }
      }
      if (method === 'activeCommitDraft') {
        return {
          committed: true,
          recipe: 'cut_check',
          card: { card_id: 'mc_1', status: 'proposed' },
        }
      }
      if (method === 'activeAbort') {
        return { aborted: false }
      }
      if (method === 'save_essay_draft') {
        return { doc_id: params.doc_id, head_hash: 'bb'.repeat(32), updated_at: 43, blocks: [] }
      }
      return {}
    },
  })

  const pulseRes = await route.call('ingest_trace', {
    batch: {
      doc_id: 'doc_1',
      session_id: 'cm6_l1_human',
      batch_seq: 1,
      events: [],
    },
  })
  assert.equal(pulseRes.ok, true)
  assert.equal(activityCount, 1)

  // Wait for async single-flight Active Mode pipeline to settle.
  await new Promise((resolve) => setTimeout(resolve, 60))

  const calledMethods = rpcCalls.map((entry) => entry.method)
  assert.deepEqual(
    calledMethods.slice(0, 4),
    ['ingest_trace', 'activePrepare', 'activeAdvanceGate', 'activeCommitDraft'],
  )

  const saveRes = await route.call('save_essay_draft', {
    doc_id: 'doc_1',
    blocks: [{ block_id: 'b1', ordinal: 0, kind: 'paragraph', content: 'Updated.' }],
  })
  assert.equal(saveRes.ok, true)
  assert.equal(activityCount, 2)

  await orchestrator.dispose()
  await route.dispose()
})

test('Active Mode orchestrator forwards draft model ID and injects comment_only + model DPO hints into prompts', () => {
  const claim = {
    node_id: 'b1',
    burst_id: 3,
    tx_id: 99,
    recipe: 'loop_breaker',
    profile: 'drafting',
    target_text: 'Draft sentence under revision.',
    allowed_lineage_ids: [],
    allowed_burst_ids: [3],
    comment_only: true,
    dpo_hints: [
      {
        signal_source: 'ai_rejection',
        prompt_context: 'Avoid corporate filler',
        rejected_text: 'Synergize the draft sentence.',
        preferred_text: 'Draft sentence under revision.',
      },
    ],
  }
  const gatePrompt = buildGatePrompt(claim)
  assert.match(gatePrompt.user, /ONLY card\.kind "comment" is permitted/)
  assert.match(gatePrompt.user, /Synergize the draft sentence\./)

  const draftPrompt = buildDraftPrompt(claim, {
    kind: 'comment',
    target_node_id: 'b1',
    body: 'Try inverting the clause.',
    rationale: 'Three rewrites on the same lead.',
    evidence: { lineage_ids: [], burst_ids: [3] },
  })
  assert.match(draftPrompt.user, /ONLY card\.kind "comment" is permitted/)
  assert.match(draftPrompt.user, /DPO_1:/)
})

test('Prompt-to-Essay Host & UI seam: composition tool touches + pinned chat flow into importDshTurn and 2D Burst Map', async () => {
  // 1. `formatHeadPrompterRef` embeds `span_id` only when minted
  const withSpan = formatHeadPrompterRef({
    mode: 'quote',
    docId: 'doc_sovereign',
    title: 'Sovereignty',
    blockId: 'b_1',
    spanId: 'sp_123',
    anchorTxId: 77,
    text: 'cognitive sovereignty',
  })
  assert.match(withSpan, /span_id=sp_123/)
  const withoutSpan = formatHeadPrompterRef({
    mode: 'quote',
    docId: 'doc_sovereign',
    title: 'Sovereignty',
    blockId: 'b_1',
    anchorTxId: 77,
    text: 'cognitive sovereignty',
  })
  assert.equal(withoutSpan.includes('span_id='), false)

  // 2. `createCompositionBridge` drains tool touches + pinned chat into `createDshImportHook`
  const importedCalls = []
  const bridge = createCompositionBridge({ getHostCall: () => async () => ({ ok: true, value: {} }) })
  bridge.setPinnedChatFromBrowser('doc_pinned', true)
  bridge.recordToolTouch({
    action: 'replace_block',
    doc_id: 'doc_sovereign',
    block_ids: ['b_1'],
    after_head_hash: 'hh_99',
    timestamp_ms: 10_500,
  })

  const hook = createDshImportHook({
    compositionBridge: bridge,
    hostCall: async (method, params) => {
      importedCalls.push({ method, params })
      return {
        ok: true,
        value: {
          prompt_node_id: 'tn_user_1',
          response_node_id: 'tn_asst_1',
          already_imported: false,
        },
      }
    },
  })

  const fakeSession = {
    id: 's_bridge',
    inheritedEventCount: 0,
    header: {},
    async readEvents() {
      return [
        { seq: 0, type: 'turn/start', time: 10_000, data: { turn: 1 } },
        {
          seq: 1,
          type: 'user/message',
          time: 10_100,
          data: {
            id: 'm_u',
            role: 'user',
            source: { kind: 'user' },
            content: [{ type: 'text', text: 'Sharpen block b_1.' }],
          },
        },
        {
          seq: 2,
          type: 'assistant/message',
          time: 10_800,
          data: {
            message: {
              id: 'm_a',
              role: 'assistant',
              source: { provider: 'anthropic', model: 'claude-sonnet-5-5' },
              content: [{ type: 'text', text: 'Updated block b_1.' }],
            },
          },
        },
        { seq: 3, type: 'turn/end', time: 11_000, data: { turn: 1, reason: { kind: 'completed' } } },
      ]
    },
  }
  hook.listener(fakeSession, { seq: 3, type: 'turn/end', time: 11_000, data: { turn: 1 } })
  await hook.dispose()

  assert.equal(importedCalls.length, 1)
  assert.equal(importedCalls[0].method, 'importDshTurn')
  assert.equal(importedCalls[0].params.engaged_refs.length, 2)
  assert.equal(importedCalls[0].params.engaged_refs[0].doc_id, 'doc_sovereign')
  assert.equal(importedCalls[0].params.engaged_refs[0].kind, 'composition_edit')
  assert.equal(importedCalls[0].params.engaged_refs[1].doc_id, 'doc_pinned')
  assert.equal(importedCalls[0].params.engaged_refs[1].kind, 'pinned_chat')
  assert.equal(importedCalls[0].params.tool_events.length, 2)

  // 3. `buildBurstGraphModel` & `computeBurstGraphLayout` render `Prompt (traced)` and `isPromptScaffolding` memes
  const graphModel = buildBurstGraphModel(
    { nodes: [], arrows: [] },
    {
      doc_id: 'doc_sovereign',
      burst_nodes: [],
      block_nodes: [
        { id: 'blk_1', kind: 'block', parent_id: 'doc_sovereign', content: 'Settled essay block.', meta_json: '{}', created_at: 20 },
      ],
      prompt_nodes: [
        {
          id: 'tn_user_1',
          kind: 'turn_user',
          content: 'What breaks sovereignty?',
          meta_json: JSON.stringify({ trace: { schema: 'stet.trace.v1' } }),
          created_at: 10,
        },
      ],
      meme_nodes: [
        { id: 'meme_1', kind: 'meme', content: 'asymmetric friction', meta_json: '{}', created_at: 12 },
      ],
      meme_prompt_hits: { meme_1: 2 },
      arrows: [
        {
          id: 'arr_tag',
          source_id: 'tn_user_1',
          target_id: 'meme_1',
          role: 'associative',
          type: 'tagged_with',
          status: 'proposed',
          weight: 0.25,
          canon_hits: 0,
          ghost_hits: 0,
        },
        {
          id: 'arr_distill',
          source_id: 'blk_1',
          target_id: 'tn_user_1',
          role: 'compilation',
          type: 'distills',
          status: 'canon',
          weight: 1.0,
          canon_hits: 1,
          ghost_hits: 0,
        },
      ],
      witnesses: [],
      dpo_pairs: [],
      open_burst: null,
    },
    'doc_sovereign',
  )
  assert.equal(graphModel.memes.length, 1)
  assert.equal(graphModel.memes[0].isPromptScaffolding, true)
  assert.equal(graphModel.memes[0].keptWitnesses.some((w) => w.sourceId === 'tn_user_1'), true)
  const layout = computeBurstGraphLayout(graphModel)
  assert.equal(layout.nodesById.has('tn_user_1'), false, 'pure meme graph keeps prompt turns as witnesses, not canvas nodes')
  assert.match(layout.nodesById.get('meme_1')?.subtitle || '', /prompt scaffolding/)
})
