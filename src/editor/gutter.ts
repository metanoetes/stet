// A gutter that marks paragraphs which carry a node_id: a small dot, not a number. Driven by the paragraph field,
// so what you see is what the editor believes; the fuzz test checks that belief against the document's anchors.
import { RangeSetBuilder } from "@codemirror/state";
import type { EditorState, Extension } from "@codemirror/state";
import { GutterMarker, gutter } from "@codemirror/view";
import { paraField } from "./paraField";

class NodeDot extends GutterMarker {
  constructor(readonly id: string) {
    super();
  }
  eq(other: GutterMarker): boolean {
    return other instanceof NodeDot && other.id === this.id;
  }
  toDOM(): Node {
    const dot = document.createElement("span");
    dot.className = "cm-node-dot";
    dot.dataset["node"] = this.id;
    dot.setAttribute("aria-hidden", "true");
    return dot;
  }
}

/** Document positions (line starts) that carry a dot, with the id: exported so a test can read the markers without layout. */
export function nodeDotLines(state: EditorState): { from: number; id: string }[] {
  const out: { from: number; id: string }[] = [];
  for (const p of state.field(paraField).paras) {
    const from = state.doc.lineAt(Math.min(p.start, state.doc.length)).from;
    if (out[out.length - 1]?.from !== from) out.push({ from, id: p.id });
  }
  return out;
}

export function nodeGutter(): Extension {
  return gutter({
    class: "cm-node-gutter",
    markers(view) {
      const b = new RangeSetBuilder<GutterMarker>();
      for (const m of nodeDotLines(view.state)) b.add(m.from, m.from, new NodeDot(m.id));
      return b.finish();
    },
    lineMarkerChange: (u) => u.docChanged || u.startState.field(paraField) !== u.state.field(paraField),
    initialSpacer: () => new NodeDot(""),
  });
}
