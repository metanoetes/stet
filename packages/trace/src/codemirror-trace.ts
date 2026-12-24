import { Compartment, StateEffect } from '@codemirror/state'
import { EditorView } from '@codemirror/view'
import { TraceSession } from './trace.ts'
import type { TraceOptions } from './trace.ts'
import type { SelectionRange } from './types.ts'

export interface CodemirrorTraceOptions extends Omit<
  TraceOptions,
  'adapter' | 'getRange' | 'historyFromBeforeInput'
> {
  /** Reads the live Automerge anchors for the current CodeMirror selection. */
  getRange: (view: EditorView) => SelectionRange | null
}
export type CodemirrorPulseOptions = CodemirrorTraceOptions

export interface CodemirrorTraceAttachment {
  session: TraceSession
  view: EditorView
  detach(): void
}
export type CodemirrorPulseAttachment = CodemirrorTraceAttachment

/**
 * The CM6 L0 trace adapter. DOM key/text events attach to the opted-in contentDOM;
 * explicit undo/redo comes from the transaction annotations, never from a
 * duplicate beforeinput record. The host supplies getRange from live anchors.
 */
export function attachCodemirrorTrace(
  view: EditorView,
  options: CodemirrorTraceOptions,
): CodemirrorTraceAttachment {
  const session = new TraceSession({
    ...options,
    adapter: 'codemirror6',
    historyFromBeforeInput: false,
    getRange: () => options.getRange(view),
  })
  session.attach(view.contentDOM)

  const compartment = new Compartment()
  const listener = EditorView.updateListener.of((update) => {
    let undo = false
    let redo = false
    for (const transaction of update.transactions) {
      if (transaction.isUserEvent('undo')) undo = true
      else if (transaction.isUserEvent('redo')) redo = true
    }
    if (undo) session.recordUndo('command')
    if (redo) session.recordRedo('command')
  })
  view.dispatch({
    effects: StateEffect.appendConfig.of(compartment.of(listener)),
  })

  let active = true
  return {
    session,
    view,
    detach() {
      if (!active) return
      active = false
      session.detach()
      try {
        view.dispatch({ effects: compartment.reconfigure([]) })
      } catch {
        // A destroyed view has already removed its update listeners.
      }
    },
  }
}

export const attachCodemirrorPulse = attachCodemirrorTrace
