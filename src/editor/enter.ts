// Enter in a prose editor starts a new PARAGRAPH, which in this source model is a blank line ("\n\n").
//
// A node is a blank-line-separated block (decision #3), so a bare "\n" would only be a soft line break inside the same
// node. Enter therefore inserts the paragraph break, except where a blank line would be wrong markdown: inside a fenced
// code block, and on a list line (the default Enter continues the list). Shift-Enter is the soft break.
import { EditorSelection } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import { splitParagraphs } from "../core/nodes";

const LIST_LINE = /^\s*([-*+]|\d+[.)])\s/;

export function paragraphEnter(view: EditorView): boolean {
  const { state } = view;
  if (state.readOnly) return false;
  const blocks = splitParagraphs(state.doc.toString());
  for (const r of state.selection.ranges) {
    if (blocks.some((b) => b.kind === "fence" && r.from >= b.start && r.from <= b.end)) return false;
    if (LIST_LINE.test(state.doc.lineAt(r.from).text)) return false;
  }
  view.dispatch(
    state.update(
      state.changeByRange((r) => ({ changes: { from: r.from, to: r.to, insert: "\n\n" }, range: EditorSelection.cursor(r.from + 2) })),
      { scrollIntoView: true, userEvent: "input" },
    ),
  );
  return true;
}
