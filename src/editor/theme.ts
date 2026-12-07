// A prose theme, not a code IDE: a serif measure, generous leading, no line numbers, markdown syntax dimmed so the
// words read first. Colours are CSS variables with warm paper/ink fallbacks, so the host page can restyle them.
import { HighlightStyle, syntaxHighlighting } from "@codemirror/language";
import type { Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { tags as t } from "@lezer/highlight";

const SERIF = '"Iowan Old Style", "Charter", "Palatino Linotype", Georgia, serif';
const MONO = 'ui-monospace, "SF Mono", Menlo, monospace';
const INK = "var(--stet-ink, #26231f)";
const DIM = "var(--stet-ink-dim, #a39c90)";

export const proseTheme = EditorView.theme({
  "&": { height: "100%", color: INK, backgroundColor: "transparent", fontSize: "1.125rem" },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { fontFamily: SERIF, lineHeight: "1.75", overflow: "auto" },
  ".cm-content": { maxWidth: "40rem", margin: "0 auto", padding: "2.5rem 1rem 40vh", caretColor: INK },
  ".cm-line": { padding: "0" },
  ".cm-cursor": { borderLeftColor: INK },
  ".cm-selectionBackground, &.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground": {
    background: "var(--stet-selection, #e8dfc9)",
  },
  ".cm-gutters": { backgroundColor: "transparent", border: "none", color: DIM },
  ".cm-node-gutter": { width: "1.4rem" },
  ".cm-node-gutter .cm-gutterElement": { display: "flex", alignItems: "flex-start", justifyContent: "center", paddingTop: "0.8em" },
  // Anchored only: a small dot. The padding widens the click target (Ghost View opens from any dot) without growing the dot.
  ".cm-node-dot": {
    display: "inline-block",
    boxSizing: "content-box",
    width: "4px",
    height: "4px",
    padding: "5px",
    borderRadius: "50%",
    background: DIM,
    backgroundClip: "content-box",
    opacity: "0.55",
    cursor: "pointer",
  },
  // With lineage: a ring carrying the latest classification's glyph. A different SHAPE, not a different colour.
  ".cm-node-dot--history": {
    width: "0.9rem",
    height: "0.9rem",
    padding: "0",
    background: "transparent",
    border: "1px solid #4a463f",
    color: INK,
    opacity: "1",
    fontSize: "0.62rem",
    lineHeight: "0.9rem",
    textAlign: "center",
    fontFamily: "system-ui, sans-serif",
  },
  ".cm-node-dot:focus-visible": { outline: "2px solid #4a463f", outlineOffset: "1px" },
});

export const proseHighlight = HighlightStyle.define([
  { tag: t.heading1, fontSize: "1.55em", fontWeight: "600", lineHeight: "1.3" },
  { tag: t.heading2, fontSize: "1.3em", fontWeight: "600" },
  { tag: t.heading3, fontSize: "1.15em", fontWeight: "600" },
  { tag: [t.heading4, t.heading5, t.heading6], fontWeight: "600" },
  { tag: t.strong, fontWeight: "700" },
  { tag: t.emphasis, fontStyle: "italic" },
  { tag: t.strikethrough, textDecoration: "line-through" },
  { tag: t.monospace, fontFamily: MONO, fontSize: "0.88em" },
  { tag: t.quote, fontStyle: "italic", color: DIM },
  { tag: [t.link, t.url], color: DIM },
  // `#`, `*`, `_`, `` ` ``, `>`, `-` and `[`/`](`: the markup characters recede.
  { tag: [t.processingInstruction, t.contentSeparator], color: DIM },
]);

export const prose: Extension = [proseTheme, syntaxHighlighting(proseHighlight)];
