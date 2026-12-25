// @vitest-environment jsdom
// WP1 CM6 boundary: a REAL EditorView, the real vendored Sync, real Automerge WASM.
// Anchor persistence through split / merge / undo, doc.body === CM text, live selection node ids, pull/detach.
import * as A from "@automerge/automerge/slim";
import { history, redo, undo } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
import type { Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { attachStetEditor, createStetEditor, ensureReady, initDoc, loadDoc, paraField, selectionRangeFor, stetExtensions } from "../src/codemirror";
import type { StetEditor } from "../src/codemirror";
import type { DocRef } from "../src/automerge/cmBinding";
import type { NodeId, StetDoc } from "../src/automerge/doc";
import { DOC_ID, HUMAN_A, HUMAN_B, docWith, fork } from "../src/automerge/testkit";

beforeAll(ensureReady);

// jsdom has no layout. CodeMirror measures with these; zeros are enough for dispatch-level tests.
beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () =>
    ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

let open: StetEditor[] = [];
afterEach(() => {
  for (const e of open) e.dispose();
  open = [];
  document.body.innerHTML = "";
});

const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;

/** Deterministic, unique-per-editor ids: n_ + one letter + 11 filler chars. */
function mintSeq(letter: string): () => NodeId {
  let i = 0;
  return () => `n_${letter}${String(i++).padStart(11, "a")}` as NodeId;
}

interface MountOpts {
  extensions?: Extension;
  mint?: () => NodeId;
}

function mount(ref: DocRef, opts: MountOpts = {}): StetEditor {
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const ed = createStetEditor(ref, {
    parent,
    config: { mint: opts.mint ?? mintSeq("m"), now: () => 1_000 },
    ...(opts.extensions ? { extensions: opts.extensions } : {}),
  });
  open.push(ed);
  return ed;
}

const type = (ed: StetEditor, at: number, text: string) =>
  ed.view.dispatch({ changes: { from: at, insert: text }, userEvent: "input.type" });

describe("new document + typing round-trip", () => {
  it("doc.body and CM text are byte-identical through typing, save and load", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const ed = mount(ref);
    expect(ed.view.state.doc.toString()).toBe("");
    expect(changeCount(ref.doc)).toBe(1); // initDoc only: an empty doc has no blocks to anchor

    const before = changeCount(ref.doc);
    ed.view.dispatch({ changes: { from: 0, insert: "hello\n\nworld" }, userEvent: "input.type" });
    expect(ed.doc.body).toBe("hello\n\nworld");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);
    expect(changeCount(ref.doc)).toBe(before + 1); // text + BOTH init anchors in ONE change

    const paras = ed.paragraphs();
    expect(paras.map((p) => [p.start, p.end])).toEqual([
      [0, 5],
      [7, 12],
    ]);
    for (const p of paras) {
      expect(ref.doc.anchors[p.id]!.born.toString()).toBe("init");
      expect(A.isImmutableString(ref.doc.anchors[p.id]!.id)).toBe(true);
    }

    type(ed, 5, " there");
    expect(ed.doc.body).toBe("hello there\n\nworld");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);
    expect(changeCount(ref.doc)).toBe(before + 2);

    // save -> load -> attach: same text, same node ids, no anchor repair change.
    const loaded = loadDoc(A.save(ref.doc));
    const ref2: DocRef = { doc: loaded };
    const countBefore = changeCount(loaded);
    const ed2 = mount(ref2);
    expect(ed2.view.state.doc.toString()).toBe("hello there\n\nworld");
    expect(ed2.doc.body).toBe(ed2.view.state.doc.toString());
    expect(ed2.paragraphs().map((p) => p.id)).toEqual(ed.paragraphs().map((p) => p.id));
    expect(changeCount(ref2.doc)).toBe(countBefore);
  });

  it("multi-byte and astral text round-trips byte-identically and multi-range edits land right", () => {
    const ref: DocRef = { doc: docWith("hello brave new world") };
    const ed = mount(ref);
    ed.view.dispatch({
      changes: [
        { from: 0, to: 5, insert: "HEY" },
        { from: 12, to: 15, insert: "OLD" },
        { from: 21, insert: "!" },
      ],
    });
    expect(ed.doc.body).toBe("HEY brave OLD world!");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);

    const SAMPLE = "# Title\n\nFirst para with é, 日本語 and an astral 𝒳 char.\n\n\nSecond para.\n";
    const ref2: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const ed2 = mount(ref2);
    ed2.view.dispatch({ changes: { from: 0, insert: SAMPLE } });
    expect(ed2.doc.body).toBe(SAMPLE);
    expect(ed2.view.state.doc.toString()).toBe(SAMPLE);
    expect(Array.from(new TextEncoder().encode(ed2.doc.body))).toEqual(Array.from(new TextEncoder().encode(SAMPLE)));
    // ATX heading is its own node, not folded into the following paragraph.
    const blocks = ed2.paragraphs();
    expect(blocks).toHaveLength(3);
    expect(blocks[0]!.end).toBe("# Title".length);
  });
});

describe("paragraph split, merge and undo: persistent anchors", () => {
  it("Enter mid-paragraph mints a split tail in the SAME change; undo merges it and redo mints a NEW id", () => {
    const ref: DocRef = { doc: docWith("alpha beta") };
    const ed = mount(ref, { extensions: history() });
    expect(ed.paragraphs()).toHaveLength(1);
    const a = ed.paragraphs()[0]!.id;
    expect(ref.doc.anchors[a]!.born.toString()).toBe("repair"); // loaded doc with no anchors is repaired once

    const beforeDoc = ref.doc;
    const beforeCount = changeCount(ref.doc);
    ed.view.dispatch({ changes: { from: 5, insert: "\n\n" }, userEvent: "input.type" });
    expect(ed.doc.body).toBe("alpha\n\n beta");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);
    expect(changeCount(ref.doc)).toBe(beforeCount + 1); // text AND anchor are one atomic change

    const tail = ed.paragraphs()[1]!.id;
    expect(tail).not.toBe(a);
    expect(ref.doc.anchors[tail]!.born.toString()).toBe("split");
    expect(ref.doc.anchors[tail]!.parent!.toString()).toBe(a);
    expect(ref.doc.anchors[a]!.end).toBeUndefined();
    expect(ed.session.anomalies).toEqual([]);

    // The one change replays onto the pre-split doc with BOTH the text and the new anchor.
    const last = A.getLastLocalChange(ref.doc)!;
    const replayed = A.applyChanges(A.clone(beforeDoc), [last])[0]!;
    expect(replayed.body).toBe("alpha\n\n beta");
    expect(replayed.anchors[tail]!.born.toString()).toBe("split");
    expect(replayed.anchors[tail]!.parent!.toString()).toBe(a);

    // Undo the split: CM history dispatches the inverse; the planner ends the tail as merged into a.
    expect(undo(ed.view)).toBe(true);
    expect(ed.view.state.doc.toString()).toBe("alpha beta");
    expect(ed.doc.body).toBe("alpha beta");
    expect(ref.doc.anchors[tail]!.end!.kind.toString()).toBe("merged");
    expect(ref.doc.anchors[tail]!.end!.into!.toString()).toBe(a);
    expect(ed.paragraphs().map((p) => p.id)).toEqual([a]);
    expect(A.isImmutableString(ref.doc.anchors[tail]!.end!.kind)).toBe(true);
    expect(A.isImmutableString(ref.doc.anchors[tail]!.end!.into)).toBe(true);

    // Redo re-inserts the separator: a fresh id is minted. The dead tail id is never recycled.
    expect(redo(ed.view)).toBe(true);
    expect(ed.view.state.doc.toString()).toBe("alpha\n\n beta");
    expect(ed.doc.body).toBe("alpha\n\n beta");
    const ids = ed.paragraphs().map((p) => p.id);
    expect(ids).toHaveLength(2);
    expect(ids[0]).toBe(a);
    expect(ids[1]).not.toBe(tail);
    expect(ref.doc.anchors[tail]!.end!.kind.toString()).toBe("merged"); // tombstone stays
    expect(ref.doc.anchors[ids[1]!]!.born.toString()).toBe("split");
    expect(ref.doc.anchors[ids[1]!]!.parent!.toString()).toBe(a);

    // Anchor records survive save/load with the same tombstone and live tail.
    const loaded = loadDoc(A.save(ref.doc));
    expect(loaded.body).toBe(ed.doc.body);
    expect(loaded.anchors[tail]!.end!.kind.toString()).toBe("merged");
    expect(loaded.anchors[tail]!.end!.into!.toString()).toBe(a);
    expect(A.isImmutableString(loaded.anchors[tail]!.end!.kind)).toBe(true);
    expect(A.isImmutableString(loaded.anchors[ids[1]!]!.parent)).toBe(true);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("deleting the blank-line separator ends the loser as `merged` into the head in the edit's own change", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    expect(ed.paragraphs()).toHaveLength(2);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];
    const base = changeCount(ref.doc);

    ed.view.dispatch({ changes: { from: 5, to: 7 }, userEvent: "delete.cut" });
    expect(changeCount(ref.doc)).toBe(base + 1);
    expect(ref.doc.body).toBe("alphabeta");
    expect(ed.view.state.doc.toString()).toBe("alphabeta");
    const end = ref.doc.anchors[b]!.end!;
    expect(end.kind.toString()).toBe("merged");
    expect(end.into!.toString()).toBe(a);
    expect(ref.doc.anchors[a]!.end).toBeUndefined();
    expect(ed.paragraphs().map((p) => p.id)).toEqual([a]);
    expect(ed.session.anomalies).toEqual([]);
  });

  it("Backspace at a paragraph start is a merge, not a delete", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];
    ed.view.dispatch({ changes: { from: 6, to: 7 }, userEvent: "delete.backward" });
    expect(ed.doc.body).toBe("alpha\nbeta");
    expect(ref.doc.anchors[b]!.end!.kind.toString()).toBe("merged");
    expect(ref.doc.anchors[b]!.end!.into!.toString()).toBe(a);
  });

  it("deleting a whole paragraph writes `deleted`; re-typing it mints a new id (never revives the tombstone)", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];

    ed.view.dispatch({ changes: { from: 7, to: 11 }, userEvent: "delete.selection" });
    expect(ed.doc.body).toBe("alpha\n\n");
    expect(ed.view.state.doc.toString()).toBe("alpha\n\n");
    expect(ref.doc.anchors[b]!.end!.kind.toString()).toBe("deleted");
    expect(ref.doc.anchors[b]!.end!.into).toBeUndefined();
    expect(ref.doc.anchors[a]!.end).toBeUndefined();

    type(ed, 7, "beta");
    expect(ed.doc.body).toBe("alpha\n\nbeta");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);
    const ids = ed.paragraphs().map((p) => p.id);
    expect(ids).toHaveLength(2);
    expect(ids[0]).toBe(a);
    expect(ids[1]).not.toBe(b);
    expect(ref.doc.anchors[b]!.end!.kind.toString()).toBe("deleted");
    expect(ref.doc.anchors[ids[1]!]!.born.toString()).toBe("init");
    expect(ed.session.anomalies).toEqual([]);
  });

  it("an ATX heading is its own persistent node in the live editor", () => {
    const ref: DocRef = { doc: docWith("# Title") };
    const ed = mount(ref);
    expect(ed.paragraphs()).toHaveLength(1);
    type(ed, 7, "\n\nBody");
    expect(ed.doc.body).toBe("# Title\n\nBody");
    expect(ed.paragraphs()).toHaveLength(2);
    expect(ed.paragraphs()[0]!.id).not.toBe(ed.paragraphs()[1]!.id);
    // heading block ends at the heading text; paragraph starts after the blank line
    expect(ed.doc.body.slice(ed.paragraphs()[0]!.start, ed.paragraphs()[0]!.end)).toBe("# Title");
    expect(ed.doc.body.slice(ed.paragraphs()[1]!.start, ed.paragraphs()[1]!.end)).toBe("Body");
  });
});

describe("live node ids for a selection", () => {
  it("anchorPointAt / selectionAnchors return node_id + UTF-16 offset (and null in a gap)", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];

    expect(ed.anchorPointAt(0)).toEqual({ node_id: a, offset: 0 });
    expect(ed.anchorPointAt(2)).toEqual({ node_id: a, offset: 2 });
    expect(ed.anchorPointAt(5)).toEqual({ node_id: a, offset: 5 }); // end inclusive, like the legacy cursor map
    expect(ed.anchorPointAt(6)).toBeNull(); // inside the blank-line separator: no live anchor
    expect(ed.anchorPointAt(7)).toEqual({ node_id: b, offset: 0 });
    expect(ed.anchorPointAt(11)).toEqual({ node_id: b, offset: 4 });

    ed.view.dispatch({ selection: { anchor: 2, head: 9 } });
    expect(ed.selectionAnchors()).toEqual({
      anchor: { node_id: a, offset: 2 },
      head: { node_id: b, offset: 2 },
      collapsed: false,
    });

    ed.view.dispatch({ selection: { anchor: 3, head: 3 } });
    expect(ed.selectionAnchors()).toEqual({
      anchor: { node_id: a, offset: 3 },
      head: { node_id: a, offset: 3 },
      collapsed: true,
    });

    // An endpoint in the gap has no node id; no id is fabricated.
    ed.view.dispatch({ selection: { anchor: 2, head: 6 } });
    expect(ed.selectionAnchors()).toBeNull();
    expect(selectionRangeFor(ed.paragraphs(), { anchor: 2, head: 9 })).toEqual({
      anchor: { node_id: a, offset: 2 },
      head: { node_id: b, offset: 2 },
      collapsed: false,
    });
  });
});

describe("remote changes: pull() and reconcile", () => {
  it("pull applies a peer's edit, repairs a new block's anchor, keeps existing ids, and is idempotent", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];

    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => {
      A.splice(d, ["body"], 11, 0, "\n\ngamma");
    });
    ref.doc = A.merge(ref.doc, A.clone(peer));
    expect(ed.pull()).toBe(true);
    expect(ed.view.state.doc.toString()).toBe("alpha\n\nbeta\n\ngamma");
    expect(ed.view.state.doc.toString()).toBe(ed.doc.body);
    const paras = ed.paragraphs();
    expect(paras).toHaveLength(3);
    expect(paras[0]!.id).toBe(a);
    expect(paras[1]!.id).toBe(b);
    expect(paras[2]!.id).not.toBe(a);
    expect(paras[2]!.id).not.toBe(b);
    expect(ref.doc.anchors[paras[2]!.id]!.born.toString()).toBe("repair");
    expect(ed.session.anomalies).toEqual([]);

    const count = changeCount(ref.doc);
    expect(ed.pull()).toBe(false);
    expect(changeCount(ref.doc)).toBe(count); // idempotent: no extra repair change
  });

  it("a local edit made before a merged-but-unpulled remote change lands at the right place (changeAt)", () => {
    const ref: DocRef = { doc: docWith("one two three") };
    const ed = mount(ref);
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => {
      A.splice(d, ["body"], 0, 0, "0123456789");
    });
    ref.doc = A.merge(ref.doc, A.clone(peer));
    ed.view.dispatch({ changes: { from: 4, insert: "[typed]" }, userEvent: "input.type" });
    expect(ed.pull()).toBe(true);
    expect(ed.view.state.doc.toString()).toBe("0123456789one [typed]two three");
    expect(ed.doc.body).toBe(ed.view.state.doc.toString());
    expect(A.getAuthors(ref.doc).sort()).toEqual([HUMAN_A, HUMAN_B].sort());
  });

  it("a peer merge that combines two paragraph witnesses ends the loser as merged and writes the head live", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const ed = mount(ref);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];
    // The peer (which has the same anchors) deletes the separator. After merge this is the same text;
    // pull/reconcile sees two witnesses in one block and settles it in an anchor-only change.
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 5, 2));
    ref.doc = A.merge(ref.doc, A.clone(peer));
    ed.pull();
    expect(ed.doc.body).toBe("alphabeta");
    expect(ed.view.state.doc.toString()).toBe("alphabeta");
    expect(ed.paragraphs()).toHaveLength(1);
    expect(ed.paragraphs()[0]!.id).toBe(a); // earliest witness keeps the block
    expect(ref.doc.anchors[b]!.end!.kind.toString()).toBe("merged");
    expect(ref.doc.anchors[b]!.end!.into!.toString()).toBe(a);
    expect(ed.session.anomalies).toEqual([]);
  });
});

describe("detach", () => {
  it("stops CM -> Automerge writes and makes pull() a no-op, without destroying the view text", () => {
    const ref: DocRef = { doc: docWith("hello") };
    const ed = mount(ref);
    type(ed, 5, " world");
    expect(ed.doc.body).toBe("hello world");
    expect(ed.view.state.doc.toString()).toBe("hello world");

    ed.detach();
    ed.view.dispatch({ changes: { from: 11, insert: "!" } });
    expect(ed.view.state.doc.toString()).toBe("hello world!");
    expect(ed.doc.body).toBe("hello world"); // detached: CM ahead of the doc

    ref.doc = A.merge(ref.doc, A.clone(A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 0, 0, ">> "))));
    expect(ed.pull()).toBe(false);
    expect(ed.view.state.doc.toString()).toBe("hello world!");
    ed.detach(); // idempotent
  });
});

describe("attachStetEditor on an existing EditorView", () => {
  it("adds the paragraph field when absent, loads the body and keeps anchors atomic with later edits", () => {
    const ref: DocRef = { doc: docWith("alpha\n\nbeta") };
    const parent = document.createElement("div");
    document.body.appendChild(parent);
    const view = new EditorView({ state: EditorState.create({ doc: "stale" }), parent });
    const ed = attachStetEditor(ref, view, { config: { mint: mintSeq("x"), now: () => 1_000 } });
    open.push(ed);

    expect(view.state.field(paraField, false)).toBeTruthy();
    expect(view.state.doc.toString()).toBe("alpha\n\nbeta");
    expect(ed.paragraphs()).toHaveLength(2);
    const [a, b] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId];
    expect(ref.doc.anchors[a]!.born.toString()).toBe("repair");
    expect(ref.doc.anchors[b]!.born.toString()).toBe("repair");

    const count = changeCount(ref.doc);
    view.dispatch({ changes: { from: 5, to: 7 }, userEvent: "delete.cut" });
    expect(view.state.doc.toString()).toBe("alphabeta");
    expect(ref.doc.body).toBe("alphabeta");
    expect(changeCount(ref.doc)).toBe(count + 1);
    expect(ref.doc.anchors[b]!.end!.kind.toString()).toBe("merged");
    expect(ref.doc.anchors[b]!.end!.into!.toString()).toBe(a);
  });

  it("honours a caller-supplied stetExtensions config (mint/now) when the field is already present", () => {
    const ref: DocRef = { doc: docWith("one\n\ntwo") };
    const view = new EditorView({
      state: EditorState.create({ doc: "stale", extensions: [stetExtensions({ mint: mintSeq("y"), now: () => 2_000 })] }),
      parent: document.body,
    });
    const ed = attachStetEditor(ref, view);
    open.push(ed);
    const ids = ed.paragraphs().map((p) => p.id);
    expect(ids).toHaveLength(2);
    for (const id of ids) expect(id.startsWith("n_y")).toBe(true);
  });

  it("multi-paragraph cut followed by separate pastes consumes only each matched parent id", () => {
    const ref: DocRef = { doc: docWith("First para\n\nSecond para\n\nKeep") };
    const ed = mount(ref);
    const [a, b, c] = ed.paragraphs().map((p) => p.id) as [NodeId, NodeId, NodeId];

    // Cut "First para\n\nSecond para\n\n"
    ed.view.dispatch({ changes: { from: 0, to: 25, insert: "" }, userEvent: "delete.cut" });
    expect(ed.paragraphs().map((p) => p.id)).toEqual([c]);

    // Paste only "First para" first -> born=move with parent=a; b must remain in the cut register
    ed.view.dispatch({ changes: { from: 4, insert: "\n\nFirst para" }, userEvent: "input.paste" });
    const movedA = ed.paragraphs()[1]!.id;
    expect(ref.doc.anchors[movedA]!.born.toString()).toBe("move");
    expect(ref.doc.anchors[movedA]!.parent!.toString()).toBe(a);

    // Paste "Second para" next -> born=move with parent=b (not cleared by the first paste!)
    const endPos = ed.view.state.doc.length;
    ed.view.dispatch({ changes: { from: endPos, insert: "\n\nSecond para" }, userEvent: "input.paste" });
    const movedB = ed.paragraphs()[2]!.id;
    expect(ref.doc.anchors[movedB]!.born.toString()).toBe("move");
    expect(ref.doc.anchors[movedB]!.parent!.toString()).toBe(b);

    // Pasting "First para" a second time is now a copy (born=paste), never a second move
    const endPos2 = ed.view.state.doc.length;
    ed.view.dispatch({ changes: { from: endPos2, insert: "\n\nFirst para" }, userEvent: "input.paste" });
    const copiedA = ed.paragraphs()[3]!.id;
    expect(ref.doc.anchors[copiedA]!.born.toString()).toBe("paste");
  });
});
