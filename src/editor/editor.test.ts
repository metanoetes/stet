// @vitest-environment jsdom
// S4 integration: a REAL EditorView (jsdom), the real `attach`, real Automerge. Unskips S3's `attach(ref, view)` test.
import * as A from "@automerge/automerge/slim";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { attach } from "../automerge/cmBinding";
import type { DocRef } from "../automerge/cmBinding";
import { ensureReady } from "../automerge/init";
import { HUMAN_A, HUMAN_B, DOC_ID, docWith, fork } from "../automerge/testkit";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import { initDoc } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { createEditor } from "./createEditor";
import type { EditorHandle } from "./createEditor";
import { nodeDotLines } from "./gutter";
import { paragraphEnter } from "./enter";
import { seededMint } from "./testkit";

beforeAll(ensureReady);

// jsdom has no layout. CodeMirror measures with these; zeros are enough for dispatch-level tests.
beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;
const anchorCount = (d: A.Doc<StetDoc>) => Object.keys(d.anchors).length;
const live = (d: A.Doc<StetDoc>) => Object.entries(d.anchors).filter(([, a]) => !a.end);

let open: EditorHandle[] = [];
afterEach(() => {
  open.forEach((e) => e.dispose());
  open = [];
});

function mount(ref: DocRef, seed = 1) {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const ed = createEditor({ parent, doc: ref, config: { mint: seededMint(seed), now: () => 1_000 } });
  open.push(ed);
  return ed;
}

const type = (ed: EditorHandle, at: number, text: string) => ed.view.dispatch({ changes: { from: at, insert: text }, userEvent: "input.type" });

describe("attach(ref, view) with a real EditorView (S3's skipped test, now run)", () => {
  it("wires the updateListener, returns pull/detach, and a typed edit reaches the doc", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const parent = document.createElement("div");
    const view = new EditorView({ parent });
    const att = attach(ref, view);
    expect(att.pull).toBeTypeOf("function");
    expect(att.detach).toBeTypeOf("function");

    view.dispatch({ changes: { from: 0, insert: "hello" } });
    expect(ref.doc.body).toBe("hello");

    ref.doc = A.merge(ref.doc, A.clone(A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 5, 0, "!"))));
    expect(att.pull()).toBe(true);
    expect(view.state.doc.toString()).toBe("hello!");

    att.detach();
    view.dispatch({ changes: { from: 0, insert: "X" } });
    expect(ref.doc.body).toBe("hello!"); // detached: the edit no longer reaches Automerge
    view.destroy();
  });
});

describe("the editor shell", () => {
  it("mounts a view whose text is the document, with prose chrome and no line numbers", () => {
    const ref: DocRef = { doc: docWith("# Title\n\nOne paragraph.") };
    const ed = mount(ref);
    expect(ed.view.state.doc.toString()).toBe("# Title\n\nOne paragraph.");
    expect(ed.view.dom.querySelector(".cm-lineNumbers")).toBeNull();
    expect(ed.view.dom.querySelector(".cm-node-gutter")).not.toBeNull();
    expect(ed.session.paragraphs()).toHaveLength(2); // the heading and the paragraph are separate nodes
  });

  it("a loaded document with no anchors gets a 'repair' anchor per paragraph, in ONE change", () => {
    const ref: DocRef = { doc: docWith("one\n\ntwo\n\nthree") };
    const before = changeCount(ref.doc);
    mount(ref);
    expect(anchorCount(ref.doc)).toBe(3);
    expect(Object.values(ref.doc.anchors).map((a) => a.born.toString())).toEqual(["repair", "repair", "repair"]);
    expect(changeCount(ref.doc)).toBe(before + 1);
  });

  it("the gutter carries one dot per paragraph", () => {
    const ref: DocRef = { doc: docWith("one\n\ntwo\n\nthree") };
    const ed = mount(ref);
    const dots = nodeDotLines(ed.view.state);
    expect(dots.map((d) => d.from)).toEqual([0, 5, 10]);
    expect(dots.map((d) => d.id)).toEqual(ed.session.paragraphs().map((p) => p.id));
  });

  it("a keystroke batch is ONE change: typing a character adds exactly one Automerge change and no anchors", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const ed = mount(ref);
    type(ed, 0, "hello");
    expect(anchorCount(ref.doc)).toBe(1); // the first paragraph is born 'init' in the SAME change as its text
    const base = changeCount(ref.doc);
    type(ed, 5, " world");
    expect(changeCount(ref.doc)).toBe(base + 1);
    expect(anchorCount(ref.doc)).toBe(1);
    // a multi-range transaction is still one change
    ed.view.dispatch({ changes: [{ from: 0, insert: "<" }, { from: 11, insert: ">" }] });
    expect(changeCount(ref.doc)).toBe(base + 2);
    expect(ref.doc.body).toBe("<hello world>");
  });

  it("Enter mid-paragraph is a paragraph break: the anchor set grows by one, in the same change as the text", () => {
    const ref: DocRef = { doc: docWith("alpha beta") };
    const ed = mount(ref);
    const a = ed.session.paragraphs()[0]!.id;
    expect(anchorCount(ref.doc)).toBe(1);
    const base = changeCount(ref.doc);
    ed.view.dispatch({ selection: { anchor: 5 } });
    expect(paragraphEnter(ed.view)).toBe(true);
    expect(ed.view.state.doc.toString()).toBe("alpha\n\n beta");
    expect(changeCount(ref.doc)).toBe(base + 1);
    expect(ref.doc.body).toBe("alpha\n\n beta");
    expect(anchorCount(ref.doc)).toBe(2);
    const tail = ed.session.paragraphs()[1]!.id;
    expect(ref.doc.anchors[tail]!.born.toString()).toBe("split");
    expect(ref.doc.anchors[tail]!.parent!.toString()).toBe(a);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("Enter inside a fenced block and on a list line is left to the default (a soft newline)", () => {
    const fenced = mount({ doc: docWith("```\ncode\n```") });
    fenced.view.dispatch({ selection: { anchor: 8 } });
    expect(paragraphEnter(fenced.view)).toBe(false);
    const listy = mount({ doc: docWith("- item") });
    listy.view.dispatch({ selection: { anchor: 6 } });
    expect(paragraphEnter(listy.view)).toBe(false);
  });

  it("a join (Backspace at a paragraph start) writes `end = merged` and a delete writes `end = deleted`, each in the edit's own change", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta\n\ngamma") };
    const ed = mount(ref);
    const [a, b, c] = ed.session.paragraphs().map((p) => p.id);
    const base = changeCount(ref.doc);

    ed.view.dispatch({ changes: { from: 6, to: 7 }, userEvent: "delete.backward" }); // Backspace at the start of "beta"
    expect(changeCount(ref.doc)).toBe(base + 1);
    expect(ref.doc.anchors[b!]!.end!.kind.toString()).toBe("merged");
    expect(ref.doc.anchors[b!]!.end!.into!.toString()).toBe(a);
    expect(ref.doc.anchors[a!]!.end).toBeUndefined();

    ed.view.dispatch({ changes: { from: 12, to: 17 }, userEvent: "delete.selection" }); // select "gamma" and delete it
    expect(changeCount(ref.doc)).toBe(base + 2);
    expect(ref.doc.body).toBe("alpha\nbeta\n\n");
    expect(ref.doc.anchors[c!]!.end!.kind.toString()).toBe("deleted");
    expect(ref.doc.anchors[c!]!.end!.into).toBeUndefined();
    expect(live(ref.doc).map(([id]) => id)).toEqual([a]);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("a concurrent edit from a second peer does not reassign any node_id", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta\n\ngamma") };
    const ed = mount(ref);
    const ids = ed.session.paragraphs().map((p) => p.id);

    // peer B (a fork that has seen the anchors) edits inside "beta" and appends a paragraph, concurrently with the local user
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => {
      A.splice(d, ["body"], 8, 0, "-B-");
      A.splice(d, ["body"], d.body.length, 0, "\n\ndelta");
    });
    type(ed, 0, "A: "); // local edit BEFORE pulling
    ref.doc = A.merge(ref.doc, A.clone(peer));
    expect(ed.session.pull()).toBe(true);

    expect(ed.view.state.doc.toString()).toBe(ref.doc.body);
    expect(ref.doc.body).toBe("A: alpha\n\nb-B-eta\n\ngamma\n\ndelta");
    const after = ed.session.paragraphs().map((p) => p.id);
    expect(after.slice(0, 3)).toEqual(ids); // the three original paragraphs keep their ids
    expect(after).toHaveLength(4); // "delta" got a repair anchor
    expect(new Set(after).size).toBe(4);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("the editing session never introduces an agent author", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const ed = mount(ref);
    type(ed, 0, "alpha beta");
    ed.view.dispatch({ selection: { anchor: 5 } });
    paragraphEnter(ed.view);
    ed.view.dispatch({ changes: { from: 6, to: 7 } });
    ed.view.dispatch({ changes: { from: 0, to: ed.view.state.doc.length } });
    ref.doc = A.merge(ref.doc, A.clone(A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 0, 0, "peer"))));
    ed.session.pull();
    expect(() => assertNoAgentAuthors(ref.doc, [HUMAN_A, HUMAN_B])).not.toThrow();
    // and it still bites: a doc whose only human is somebody else fails
    expect(() => assertNoAgentAuthors(ref.doc, [HUMAN_B])).toThrow(/not a human key/);
  });
});
