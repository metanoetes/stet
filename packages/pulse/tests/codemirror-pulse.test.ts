// @vitest-environment jsdom
import { history, redo, undo } from '@codemirror/commands'
import { EditorState } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { afterEach, describe, expect, it } from 'vitest'
import { attachCodemirrorPulse } from '../src/codemirror-pulse.ts'
import type { PulseBatch } from '../src/types.ts'

const views: EditorView[] = []

afterEach(() => {
  for (const view of views.splice(0)) view.destroy()
  document.body.replaceChildren()
})

describe('attachCodemirrorPulse', () => {
  it('records undo and redo once through CodeMirror history transactions', () => {
    const batches: PulseBatch[] = []
    const view = new EditorView({
      state: EditorState.create({ doc: '', extensions: [history()] }),
      parent: document.body,
    })
    views.push(view)
    view.dispatch({ changes: { from: 0, insert: 'abc' }, userEvent: 'input.type' })
    const attachment = attachCodemirrorPulse(view, {
      docId: 'p_pulse_test',
      sink: (batch) => {
        batches.push(batch)
        return true
      },
      getRange: () => ({
        anchor: { node_id: 'n_one', offset: 0 },
        head: { node_id: 'n_one', offset: 0 },
        collapsed: true,
      }),
      flushIntervalUs: 10_000_000,
    })

    undo({ state: view.state, dispatch: view.dispatch })
    expect(view.state.doc.toString()).toBe('')
    redo({ state: view.state, dispatch: view.dispatch })
    expect(view.state.doc.toString()).toBe('abc')
    attachment.session.flush()

    expect(batches).toHaveLength(1)
    expect(batches[0]!.adapter).toBe('codemirror6')
    expect(batches[0]!.events.map(event => event.kind)).toEqual(['undo', 'redo'])
    expect(batches[0]!.events[0]!.payload).toMatchObject({ cause: 'command' })
  })

  it('ignores history-kind beforeinput so the command annotation is the one signal', () => {
    const batches: PulseBatch[] = []
    const view = new EditorView({
      state: EditorState.create({ doc: '' }),
      parent: document.body,
    })
    views.push(view)
    const attachment = attachCodemirrorPulse(view, {
      docId: 'p_pulse_test',
      sink: (batch) => {
        batches.push(batch)
        return true
      },
      getRange: () => null,
      flushIntervalUs: 10_000_000,
    })
    const event = new Event('beforeinput') as InputEvent
    Object.defineProperty(event, 'inputType', { value: 'historyUndo' })
    view.contentDOM.dispatchEvent(event)
    attachment.session.flush()
    expect(batches.flatMap(batch => batch.events).map(item => item.kind)).toEqual([])
  })

  it('detaches its DOM and transaction listeners', () => {
    const view = new EditorView({
      state: EditorState.create({ doc: '', extensions: [history()] }),
      parent: document.body,
    })
    views.push(view)
    view.dispatch({ changes: { from: 0, insert: 'abc' }, userEvent: 'input.type' })
    const batches: PulseBatch[] = []
    const attachment = attachCodemirrorPulse(view, {
      docId: 'p_pulse_test',
      sink: (batch) => {
        batches.push(batch)
        return true
      },
      getRange: () => null,
      flushIntervalUs: 10_000_000,
    })
    attachment.session.captureSelectionChange()
    attachment.detach()
    expect(batches[0]!.close_reason).toBe('detach')
    undo({ state: view.state, dispatch: view.dispatch })
    expect(batches).toHaveLength(1)
    expect(attachment.session.pendingCount).toBe(0)
  })
})
