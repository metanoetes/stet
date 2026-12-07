// Two effect-only decorations for the margin (Phase 4 slice A). Neither changes the document; both are view state.
//
//   marginFocus  while a margin card is hovered or focused, its paragraph is tinted: the card is visibly tied to it.
//   provenance   a span the author accepted from the AI is underlined; one they then rewrote is underlined differently.
//                These are DERIVED from the document's `ai` / `ai_modified` marks (the pane re-reads them after every
//                change), never stored in the view as truth. A human edit that leaves the span is not marked.
import { StateEffect, StateField } from "@codemirror/state";
import type { Extension } from "@codemirror/state";
import { Decoration, EditorView } from "@codemirror/view";
import type { DecorationSet } from "@codemirror/view";

export interface Range {
  start: number;
  end: number;
}

export interface ProvenanceSpan extends Range {
  proposal: string;
  /** The author rewrote the proposal before applying it (`ai_modified`). */
  modified: boolean;
}

export const setMarginFocus = StateEffect.define<Range | null>();
export const setProvenance = StateEffect.define<readonly ProvenanceSpan[]>();

const clamp = (n: number, len: number) => Math.max(0, Math.min(n, len));

const focusField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    for (const e of tr.effects) {
      if (e.is(setMarginFocus)) {
        if (!e.value) return Decoration.none;
        const len = tr.state.doc.length;
        const from = tr.state.doc.lineAt(clamp(e.value.start, len)).from;
        const to = clamp(e.value.end, len);
        const out = [];
        for (let pos = from; pos <= to; ) {
          const line = tr.state.doc.lineAt(pos);
          out.push(Decoration.line({ class: "cm-margin-focus" }).range(line.from));
          if (line.to >= to) break;
          pos = line.to + 1;
        }
        return Decoration.set(out, true);
      }
    }
    return tr.docChanged ? deco.map(tr.changes) : deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const provenanceField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    for (const e of tr.effects) {
      if (e.is(setProvenance)) {
        const len = tr.state.doc.length;
        const ranges = e.value
          .map((s) => ({ ...s, start: clamp(s.start, len), end: clamp(s.end, len) }))
          .filter((s) => s.end > s.start)
          .sort((a, b) => a.start - b.start)
          .map((s) =>
            Decoration.mark({
              class: s.modified ? "cm-ai-span cm-ai-span--modified" : "cm-ai-span",
              attributes: { title: s.modified ? "AI text you rewrote before accepting" : "AI text you accepted" },
            }).range(s.start, s.end),
          );
        return Decoration.set(ranges, true);
      }
    }
    return tr.docChanged ? deco.map(tr.changes) : deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});

const INK = "var(--stet-ink, #26231f)";

const theme = EditorView.theme({
  ".cm-line.cm-margin-focus": { background: "var(--stet-margin-focus, rgba(196, 170, 110, 0.18))" },
  // Underline, not colour alone: dotted = accepted as proposed, double = rewritten first.
  ".cm-ai-span": { textDecoration: "underline dotted", textDecorationColor: INK, textUnderlineOffset: "0.2em" },
  ".cm-ai-span--modified": { textDecoration: "underline double", textDecorationColor: INK, textUnderlineOffset: "0.2em" },
});

export const marginDecor: Extension = [focusField, provenanceField, theme];
