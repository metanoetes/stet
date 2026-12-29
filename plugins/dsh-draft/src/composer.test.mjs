// @vitest-environment jsdom
// Unit tests for src/composer.js security & correctness invariants:
// - UTF-16 surrogate-pair-safe diffing (`computeSurrogateSafeRange` + `applyExternalText` / `applyExternalFileDiff`)
// - `replaceBlock` sets `applyingExternal` and omits `input.type` so AI INLINE_EDIT never fabricates human trace proofs
// - `createV8TraceBridge.drain()` and `mountV8EssayEditor().dispose()` flush and drain `'detach'` batches on unmount

import { beforeAll, describe, expect, it } from 'vitest'
import { ensureReady } from '@stet/trace/codemirror'
import {
  computeSurrogateSafeRange,
  createV8TraceBridge,
  mountV8EssayEditor,
} from './composer.js'

beforeAll(ensureReady)

beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} }
  Range.prototype.getBoundingClientRect = () => rect
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} })
})

describe('computeSurrogateSafeRange', () => {
  it('never splits UTF-16 surrogate pairs across prefix or suffix boundaries', () => {
    const pairs = [
      ['😀a', '😁a'],
      ['a😀', 'a😃'],
      ['a\uD83D\uDE00', 'a\uD83E\uDE00'],
      ['a😀b', 'a😁😀b'],
      ['prefix 🚀✨ suffix', 'prefix 🚀🔥 suffix'],
      ['😀', '😀😀'],
      ['😀😀', '😀'],
    ]
    const isLoneHigh = (s, i) => {
      const c = s.charCodeAt(i)
      return c >= 0xd800 && c <= 0xdbff
    }
    const isLoneLow = (s, i) => {
      const c = s.charCodeAt(i)
      return c >= 0xdc00 && c <= 0xdfff
    }

    for (const [before, after] of pairs) {
      const diff = computeSurrogateSafeRange(before, after)
      expect(before.slice(0, diff.from) + diff.insert + before.slice(diff.to)).toBe(after)
      expect(diff.deleted).toBe(before.slice(diff.from, diff.to))
      if (diff.from > 0) expect(isLoneHigh(before, diff.from - 1)).toBe(false)
      if (diff.to < before.length) expect(isLoneLow(before, diff.to)).toBe(false)
      if (diff.insert.length > 0) {
        expect(isLoneLow(diff.insert, 0)).toBe(false)
        expect(isLoneHigh(diff.insert, diff.insert.length - 1)).toBe(false)
      }
    }
  })
})

describe('createV8TraceBridge & mountV8EssayEditor', () => {
  it('replaceBlock suppresses human typing telemetry and onDocChange while updating block text', async () => {
    const parent = document.createElement('div')
    document.body.appendChild(parent)
    const sent = []
    const docChanges = []

    const handle = await mountV8EssayEditor({
      parent,
      docId: 'doc_ai_edit',
      initialText: 'First paragraph.\n\nDraft paragraph to tighten.',
      anchorIds: ['b_0', 'b_1'],
      callFieldHost: async (method, params) => {
        sent.push({ method, params })
        return { accepted_events: params?.batch?.events?.length || 0, burst_count: 1 }
      },
      onDocChange: (txt) => docChanges.push(txt),
    })

    const blocksBefore = handle.getBlocks()
    expect(blocksBefore).toHaveLength(2)
    expect(handle.replaceBlock(blocksBefore[1].block_id, 'AI-tightened paragraph.')).toBe(true)
    expect(handle.getText()).toBe('First paragraph.\n\nAI-tightened paragraph.')
    expect(docChanges).toEqual([])
    expect(handle.bridge.snapshot().events).toBe(0)

    handle.dispose()
    parent.remove()
  })

  it('dispose flushes pending edits and drains queued detach batches even after bridge.dispose()', async () => {
    const parent = document.createElement('div')
    document.body.appendChild(parent)
    const sent = []
    let releaseFirstSend
    const firstSendGate = new Promise((resolve) => { releaseFirstSend = resolve })

    const handle = await mountV8EssayEditor({
      parent,
      docId: 'doc_detach_flush',
      initialText: 'Start',
      anchorIds: ['b_0'],
      callFieldHost: async (method, params) => {
        await firstSendGate
        sent.push({ method, params })
        return { accepted_events: params?.batch?.events?.length || 0, burst_count: 1 }
      },
    })

    // Type an edit without waiting for the debounce timer
    handle.editor.view.dispatch({
      changes: { from: 5, insert: ' typed prose' },
      userEvent: 'input.type',
    })

    // Immediately dispose (tab switch / unmount)
    handle.dispose()
    // Further enqueues after dispose must be rejected
    expect(handle.bridge.recordEdit({ blockId: 'b_0', inserted: 'late' })).toBe(false)

    releaseFirstSend()
    await new Promise((resolve) => setTimeout(resolve, 25))

    expect(sent.length).toBeGreaterThanOrEqual(1)
    expect(sent.some((s) => s.method === 'ingest_trace' && s.params.seal_open_burst === true)).toBe(true)
    const allEvents = sent.flatMap((s) => s.params?.batch?.events || [])
    expect(allEvents.some((e) => e.edit?.inserted === ' typed prose')).toBe(true)
    parent.remove()
  })

  it('createV8TraceBridge.drain finishes already-queued detach batches after dispose()', async () => {
    const delivered = []
    let releaseSend
    const gate = new Promise((resolve) => { releaseSend = resolve })
    const bridge = createV8TraceBridge(
      async (_method, params) => {
        await gate
        delivered.push(params)
        return { accepted_events: 1 }
      },
      'doc_b',
    )
    bridge.recordEdit({ blockId: 'b_0', inserted: 'hello' })
    expect(bridge.flushPendingEdits('detach', true)).toBe(true)
    const drainPromise = bridge.drain()
    bridge.dispose()
    expect(bridge.accept({ events: [{ seq: 1 }] })).toBe(false)
    releaseSend()
    const ok = await drainPromise
    expect(ok).toBe(true)
    expect(delivered).toHaveLength(1)
    expect(delivered[0].batch.close_reason).toBe('detach')
    expect(delivered[0].seal_open_burst).toBe(true)
  })
})
