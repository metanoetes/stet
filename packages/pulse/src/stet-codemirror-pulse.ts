import { attachCodemirrorPulse } from './codemirror-pulse.ts'
import type { CodemirrorPulseAttachment, CodemirrorPulseOptions } from './codemirror-pulse.ts'
import type { StetEditor } from './codemirror.ts'

export type StetEditorPulseOptions = Omit<CodemirrorPulseOptions, 'getRange'>

/** Attach the L0 sensor to a live Stet editor and read anchors from its Automerge-backed map. */
export function attachPulseToStetEditor(
  editor: StetEditor,
  options: StetEditorPulseOptions,
): CodemirrorPulseAttachment {
  return attachCodemirrorPulse(editor.view, {
    ...options,
    getRange: view => editor.selectionAnchors(view.state.selection.main),
  })
}
