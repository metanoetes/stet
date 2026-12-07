// A gutter that marks paragraphs which carry a node_id. Driven by the paragraph field, so what you see is what the
// editor believes; the fuzz test checks that belief against the document's anchors.
//
// Phase 3 slice C: the same gutter also says which paragraphs have lineage ("history"). Two kinds of dot:
//   * anchored only : a small plain dot (the paragraph has an identity and nothing has been recorded about it);
//   * with history  : a larger ring carrying the glyph of its LATEST classification, with the row count in its label.
// The difference is a shape, not a colour. Either dot opens Ghost View for that paragraph (click, or Enter/Space on a
// focused one): the panel is where "no history yet" is explained, so a paragraph without history must be openable too.
//
// This is one extra StateField (`lineageField`, set by `setLineageMarks`) and one facet (`ghostOpener`); there is no
// second editor and no document change: setting marks is an effect-only transaction.
import { RangeSetBuilder, Facet, StateEffect, StateField } from "@codemirror/state";
import type { EditorState, Extension } from "@codemirror/state";
import { GutterMarker, gutter } from "@codemirror/view";
import type { EditorView } from "@codemirror/view";
import { classificationGlyph, classificationLabel } from "../core/lineage/ghost";
import type { ParagraphMarkDto } from "../core/lineage/ghost";
import { paraField } from "./paraField";

/** What the gutter needs to know about a paragraph that has history. */
export interface LineageMark {
  count: number;
  last: string;
}

export type LineageMarks = ReadonlyMap<string, LineageMark>;

const NO_MARKS: LineageMarks = new Map();

/** Replace the lineage marks wholesale (they are a read of `lineage_paragraph_map`). Never touches the document. */
export const setLineageMarks = StateEffect.define<LineageMarks>();

export const lineageField = StateField.define<LineageMarks>({
  create: () => NO_MARKS,
  update(v, tr) {
    for (const e of tr.effects) if (e.is(setLineageMarks)) return e.value;
    return v;
  },
});

/** The marks as the gutter wants them, from the wire shape. */
export function marksFromDto(rows: readonly ParagraphMarkDto[]): LineageMarks {
  return new Map(rows.map((r) => [r.nodeId, { count: r.lineageCount, last: r.lastClassification }] as const));
}

/** Called with a paragraph's `node_id` when its dot is activated. Absent: the dots are inert (e.g. a bare editor test). */
export const ghostOpener = Facet.define<(nodeId: string) => void, ((nodeId: string) => void) | null>({
  combine: (v) => v[0] ?? null,
});

class NodeDot extends GutterMarker {
  constructor(
    readonly id: string,
    readonly mark: LineageMark | null,
  ) {
    super();
  }
  eq(other: GutterMarker): boolean {
    return (
      other instanceof NodeDot &&
      other.id === this.id &&
      other.mark?.count === this.mark?.count &&
      other.mark?.last === this.mark?.last
    );
  }
  toDOM(view: EditorView): Node {
    const dot = document.createElement("span");
    dot.dataset["node"] = this.id;
    if (this.id === "") {
      // The initial spacer: reserves the wider (history) marker's width so the gutter does not shift when marks arrive.
      dot.className = "cm-node-dot cm-node-dot--history";
      dot.setAttribute("aria-hidden", "true");
      return dot;
    }
    const open = () => view.state.facet(ghostOpener)?.(this.id);
    if (this.mark) {
      dot.className = "cm-node-dot cm-node-dot--history";
      dot.dataset["lineageCount"] = String(this.mark.count);
      dot.dataset["classification"] = this.mark.last;
      dot.textContent = classificationGlyph(this.mark.last);
      dot.tabIndex = 0;
      const n = this.mark.count;
      dot.setAttribute("aria-label", `History: ${n} ${n === 1 ? "entry" : "entries"}, latest ${classificationLabel(this.mark.last).toLowerCase()}. Open Ghost View`);
    } else {
      dot.className = "cm-node-dot";
      dot.tabIndex = -1;
      dot.setAttribute("aria-label", "No recorded history. Open Ghost View");
    }
    dot.setAttribute("role", "button");
    dot.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      open();
    });
    dot.addEventListener("keydown", (e) => {
      if (e.key !== "Enter" && e.key !== " ") return;
      e.preventDefault();
      e.stopPropagation();
      open();
    });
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

/** The dots with their kind, still without layout: `history` is true when the paragraph has lineage. */
export function nodeDots(state: EditorState): { from: number; id: string; history: boolean; count: number }[] {
  const marks = state.field(lineageField);
  return nodeDotLines(state).map((d) => ({ ...d, history: marks.has(d.id), count: marks.get(d.id)?.count ?? 0 }));
}

export function nodeGutter(): Extension {
  return [
    lineageField,
    gutter({
      class: "cm-node-gutter",
      markers(view) {
        const marks = view.state.field(lineageField);
        const b = new RangeSetBuilder<GutterMarker>();
        for (const m of nodeDotLines(view.state)) b.add(m.from, m.from, new NodeDot(m.id, marks.get(m.id) ?? null));
        return b.finish();
      },
      lineMarkerChange: (u) =>
        u.docChanged ||
        u.startState.field(paraField) !== u.state.field(paraField) ||
        u.startState.field(lineageField) !== u.state.field(lineageField),
      initialSpacer: () => new NodeDot("", null),
    }),
  ];
}
