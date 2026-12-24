// @vitest-environment jsdom
import { history } from '@codemirror/commands'
import { afterEach, beforeAll, expect, it } from 'vitest'
import { createStetEditor, ensureReady, initDoc } from '../src/codemirror.ts'
import type { StetEditor } from '../src/codemirror.ts'
import { attachTraceToStetEditor } from '../src/stet-codemirror-trace.ts'
import type { TraceBatch } from '../src/types.ts'

beforeAll(ensureReady)

let editor: StetEditor | null = null
afterEach(() => {
  editor?.dispose()
  editor = null
  document.body.innerHTML = ''
})

it('captures the live Automerge node id and includes it on trace key records', () => {
  editor = createStetEditor({ doc: initDoc('p_trace_integration') }, {
    parent: document.body,
    extensions: history(),
  })
  const batches: TraceBatch[] = []
  const attachment = attachTraceToStetEditor(editor, {
    docId: 'p_trace_integration',
    sink: (batch) => {
      batches.push(batch)
      return true
    },
    flushIntervalUs: 10_000_000,
  })

  editor.view.dispatch({ changes: { from: 0, insert: 'hello' }, userEvent: 'input.type' })
  const selection = editor.selectionAnchors()
  expect(selection).not.toBeNull()

  attachment.session.captureKeyDown({ key: 'a', code: 'KeyA', timeStamp: 1000 })
  attachment.session.captureKeyUp({ key: 'a', code: 'KeyA', timeStamp: 1060 })
  attachment.session.flush()

  expect(batches).toHaveLength(1)
  expect(batches[0]!.events[0]!.node_id).toBe(selection?.head.node_id)
  expect(batches[0]!.events[1]!.node_id).toBe(selection?.anchor.node_id)
  attachment.detach()
})
