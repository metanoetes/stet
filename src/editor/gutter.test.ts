// @vitest-environment jsdom
// The gutter (Phase 3 slice C): one dot per paragraph, and a paragraph with lineage is a visibly different dot that
// opens Ghost View. Setting the marks is an effect-only transaction: it can never become a document change.
import * as A from "@automerge/automerge/slim";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { DocRef } from "../automerge/cmBinding";
import { ensureReady } from "../automerge/init";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { createEditor } from "./createEditor";
import type { EditorHandle } from "./createEditor";
import { marksFromDto, nodeDotLines, nodeDots } from "./gutter";
import { seededMint } from "./testkit";

beforeAll(ensureReady);
beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;

let open: EditorHandle[] = [];
afterEach(() => {
  open.forEach((e) => e.dispose());
  open = [];
});

function mount(onOpenGhost?: (id: string) => void) {
  const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const ed = createEditor({ parent, doc: ref, config: { mint: seededMint(7), now: () => 1_000 }, ...(onOpenGhost ? { onOpenGhost } : {}) });
  open.push(ed);
  ed.view.dispatch({ changes: { from: 0, insert: "First paragraph.\n\nSecond paragraph.\n\nThird." }, userEvent: "input.type" });
  const ids = nodeDotLines(ed.view.state).map((d) => d.id);
  return { ed, ref, parent, ids };
}

const dotFor = (parent: HTMLElement, id: string) => parent.querySelector<HTMLElement>(`.cm-node-dot[data-node="${id}"]`);

describe("the node gutter with lineage marks", () => {
  it("draws a plain dot per anchored paragraph, and no history mark until marks are set", () => {
    const { ed, ids, parent } = mount();
    expect(ids).toHaveLength(3);
    expect(nodeDots(ed.view.state).map((d) => d.history)).toEqual([false, false, false]);
    for (const id of ids) {
      const dot = dotFor(parent, id)!;
      expect(dot, `dot for ${id}`).not.toBeNull();
      expect(dot.classList.contains("cm-node-dot--history")).toBe(false);
    }
  });

  it("a paragraph with lineage is a different dot: another class, a glyph for its latest classification, a count and a label (not colour alone)", () => {
    const { ed, ids, parent } = mount();
    ed.setLineageMarks(
      marksFromDto([
        { nodeId: ids[1]!, lineageCount: 3, lastClassification: "structural_cut" },
        { nodeId: ids[2]!, lineageCount: 1, lastClassification: "tone_shift" },
      ]),
    );
    expect(nodeDots(ed.view.state).map((d) => [d.history, d.count])).toEqual([[false, 0], [true, 3], [true, 1]]);

    const plain = dotFor(parent, ids[0]!)!;
    const cut = dotFor(parent, ids[1]!)!;
    const tone = dotFor(parent, ids[2]!)!;
    expect(plain.classList.contains("cm-node-dot--history")).toBe(false);
    expect(plain.textContent).toBe("");
    expect(cut.classList.contains("cm-node-dot--history")).toBe(true);
    expect(cut.dataset["lineageCount"]).toBe("3");
    expect(cut.dataset["classification"]).toBe("structural_cut");
    expect(cut.textContent).toBe("✂");
    expect(tone.textContent).toBe("≈");
    expect(cut.textContent).not.toBe(tone.textContent);
    expect(cut.getAttribute("aria-label")).toMatch(/History: 3 entries, latest structural cut/);
    expect(tone.getAttribute("aria-label")).toMatch(/History: 1 entry, latest tone shift/);
    expect(plain.getAttribute("aria-label")).toMatch(/No recorded history/);
  });

  it("marks are replaced wholesale and can be cleared", () => {
    const { ed, ids, parent } = mount();
    ed.setLineageMarks(marksFromDto([{ nodeId: ids[0]!, lineageCount: 2, lastClassification: "refinement" }]));
    expect(dotFor(parent, ids[0]!)!.classList.contains("cm-node-dot--history")).toBe(true);
    ed.setLineageMarks(marksFromDto([]));
    expect(dotFor(parent, ids[0]!)!.classList.contains("cm-node-dot--history")).toBe(false);
  });

  it("clicking either kind of dot, or pressing Enter / Space on one, opens Ghost View for that paragraph", () => {
    const opened: string[] = [];
    const { ed, ids, parent } = mount((id) => opened.push(id));
    ed.setLineageMarks(marksFromDto([{ nodeId: ids[1]!, lineageCount: 1, lastClassification: "refinement" }]));
    dotFor(parent, ids[1]!)!.click();
    dotFor(parent, ids[0]!)!.click(); // a paragraph with no history opens too: the panel is where that is explained
    dotFor(parent, ids[1]!)!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    dotFor(parent, ids[2]!)!.dispatchEvent(new KeyboardEvent("keydown", { key: " ", bubbles: true }));
    dotFor(parent, ids[2]!)!.dispatchEvent(new KeyboardEvent("keydown", { key: "a", bubbles: true })); // not an activation
    expect(opened).toEqual([ids[1], ids[0], ids[1], ids[2]]);
    // a history dot is a keyboard stop; a plain one is reachable by pointer only
    expect(dotFor(parent, ids[1]!)!.tabIndex).toBe(0);
    expect(dotFor(parent, ids[0]!)!.tabIndex).toBe(-1);
  });

  it("without a Ghost View host the dots are inert rather than throwing", () => {
    const { ids, parent } = mount();
    expect(() => dotFor(parent, ids[0]!)!.click()).not.toThrow();
  });

  it("setting marks and clicking dots never changes the document: no Automerge change, same text, same doc object", () => {
    const { ed, ref, ids, parent } = mount(() => undefined);
    const before = ref.doc;
    const changes = changeCount(ref.doc);
    const text = ed.view.state.doc.toString();
    ed.setLineageMarks(marksFromDto([{ nodeId: ids[0]!, lineageCount: 4, lastClassification: "ai_rejection" }]));
    dotFor(parent, ids[0]!)!.click();
    ed.setLineageMarks(marksFromDto([]));
    expect(changeCount(ref.doc)).toBe(changes);
    expect(ref.doc).toBe(before);
    expect(ed.view.state.doc.toString()).toBe(text);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("marks can be set during read-only replay (an effect, not a document change) and survive leaving it", () => {
    const { ed, ref, ids, parent } = mount();
    const frontier = ref.doc;
    ed.enterReplay(A.clone(frontier));
    expect(() => ed.setLineageMarks(marksFromDto([{ nodeId: ids[2]!, lineageCount: 1, lastClassification: "refinement" }]))).not.toThrow();
    expect(dotFor(parent, ids[2]!)!.classList.contains("cm-node-dot--history")).toBe(true);
    ed.exitReplay();
    expect(dotFor(parent, ids[2]!)!.classList.contains("cm-node-dot--history")).toBe(true);
    expect(ref.doc).toBe(frontier);
  });
});
