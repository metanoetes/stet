import { attachCodemirrorTrace } from './codemirror-trace.ts'
import type { CodemirrorTraceAttachment, CodemirrorTraceOptions } from './codemirror-trace.ts'
import type { StetEditor } from './codemirror.ts'

export type StetEditorTraceOptions = Omit<CodemirrorTraceOptions, 'getRange'>
export type StetEditorPulseOptions = StetEditorTraceOptions

/** Attach the L0 trace sensor to a live Stet editor and read anchors from its Automerge-backed map. */
export function attachTraceToStetEditor(
  editor: StetEditor,
  options: StetEditorTraceOptions,
): CodemirrorTraceAttachment {
  return attachCodemirrorTrace(editor.view, {
    ...options,
    getRange: view => editor.selectionAnchors(view.state.selection.main),
  })
}

export const attachPulseToStetEditor = attachTraceToStetEditor
