// @vitest-environment jsdom
// The reason S4 exists (DECISIONS: "Split/merge lineage is Phase 1, not Phase 4"). The lineage contract driven through a
// REAL EditorView and a REAL Automerge doc. This file is jsdom (the editor needs a DOM) and therefore imports NOTHING from
// Node: Vite's client environment cannot bundle `node:*` built-ins. It asserts the node rows in memory (nodeRows /
// origin / carriers, via the shared NodeLedger). The other half, "the real nodes table accepts these rows", lives in
// src/core/nodes/lineage-db.test.ts, which runs in the node environment and is driven by the pure planner.
//
// What only THIS file can prove: the editor's one-change-per-edit property and the Enter/Backspace/cut wiring.
// What only the other file can prove: SQLite FKs and CHECKs. The three contract properties are asserted in both.
import * as A from "@automerge/automerge/slim";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { DocRef } from "../automerge/cmBinding";
import { ensureReady } from "../automerge/init";
import { HUMAN_A, docWith } from "../automerge/testkit";
import { carriers, nodeRows, origin } from "../core/nodes";
import { NodeLedger } from "../core/nodes/testutil";
import type { NodeId, StetDoc } from "../core/schema/doc";
import { plainAnchors } from "./anchors";
import { createEditor } from "./createEditor";
import type { EditorHandle } from "./createEditor";
import { paragraphEnter } from "./enter";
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

/** An editor over `text`, plus a stand-in for the L1 deriver that mirrors `doc.anchors` into an in-memory ledger after each step. */
async function rig(text: string) {
  const ref: DocRef = { doc: docWith(text, HUMAN_A) };
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const ed = createEditor({ parent, doc: ref, config: { mint: seededMint(7), now: () => 1_000 } });
  open.push(ed);

  const ledger = new NodeLedger();
  let tx = 0;
  /** What the deriver does for one change: INSERT new nodes at their birth, UPDATE the ones that ended. */
  const derive = () => void ledger.step(nodeRows(plainAnchors(ref.doc)), ++tx);
  const rows = () => ledger.rows();
  const row = (id: string) => ledger.row(id);
  derive(); // the load (repair anchors)
  return { ref, ed, derive, rows, row, ids: () => ed.session.paragraphs().map((p) => p.id) };
}

describe("lineage", () => {
  it("lineage::split_writes_parent_in_the_same_change", async () => {
    const r = await rig("alpha beta\n\nomega");
    const [p] = r.ids();
    const before = A.clone(r.ref.doc);
    const base = changeCount(r.ref.doc);

    r.ed.view.dispatch({ selection: { anchor: 5 } });
    expect(paragraphEnter(r.ed.view)).toBe(true); // Enter in the middle of "alpha beta"

    // exactly ONE change carries both the text and the lineage
    expect(changeCount(r.ref.doc)).toBe(base + 1);
    const [pa, tail, om] = r.ids();
    expect(pa).toBe(p);
    expect(r.ref.doc.body).toBe("alpha\n\n beta\n\nomega");

    const a = r.ref.doc.anchors[tail!]!;
    expect(a.born.toString()).toBe("split");
    expect(a.parent!.toString()).toBe(p);
    // ... with a witness cursor that resolves to the tail's first character
    const at = A.getCursorPosition(r.ref.doc, ["body"], a.at.toString());
    expect(r.ref.doc.body[at]).toBe("b");

    // that one change, applied alone to the pre-split document, yields the split AND its parent: they cannot be separated
    const only = A.getAllChanges(r.ref.doc).at(-1)!;
    const replay = A.applyChanges(before, [only])[0];
    expect(replay.body).toBe("alpha\n\n beta\n\nomega");
    expect(replay.anchors[tail!]!.parent!.toString()).toBe(p);

    // and the node row the deriver would write carries parent_id (that SQLite accepts it: lineage-db.test.ts)
    r.derive();
    expect(r.row(tail!)).toMatchObject({ node_id: tail, born_kind: "split", parent_id: p, end_kind: null, merged_into: null });
    expect(r.row(p!)).toMatchObject({ parent_id: null, end_kind: null });
    expect(r.row(om!)).toMatchObject({ born_kind: "repair" });
    expect(r.ed.session.anomalies).toEqual([]);
  });

  it("lineage::merge_writes_merged_into", async () => {
    const r = await rig("alpha\n\nbeta\n\ngamma");
    const [a, b, c] = r.ids();

    // Backspace at the start of "beta"
    r.ed.view.dispatch({ changes: { from: 6, to: 7 }, userEvent: "delete.backward" });
    r.derive();
    expect(r.row(b!)).toMatchObject({ end_kind: "merged", merged_into: a });
    expect(typeof r.row(b!)?.end_tx).toBe("number");
    expect(r.row(a!)).toMatchObject({ end_kind: null, merged_into: null });

    // select all of "gamma" and delete: deleted, and NEVER merged
    r.ed.view.dispatch({ changes: { from: 12, to: 17 }, userEvent: "delete.selection" });
    r.derive();
    expect(r.row(c!)).toMatchObject({ end_kind: "deleted", merged_into: null });
    expect(typeof r.row(c!)?.end_tx).toBe("number");
    expect(r.rows().filter((x) => x.end_kind === "merged").map((x) => x.node_id)).toEqual([b]);
    expect(r.ed.session.anomalies).toEqual([]);
  });

  it("lineage::walk_resolves_for_both_halves_of_a_split", async () => {
    const r = await rig("alpha beta\n\nomega");
    const [P, O] = r.ids() as [NodeId, NodeId];
    const text = () => r.ref.doc.body;
    const live = () => new Set(r.rows().filter((x) => x.end_kind === null).map((x) => x.node_id));
    /** The text each live node carries now, by block. */
    const textOf = (id: string) => {
      const p = r.ed.session.paragraphs().find((q) => q.id === id)!;
      return text().slice(p.start, p.end);
    };
    const walk = (id: NodeId) => ({ origin: origin(r.rows(), id), carriers: carriers(r.rows(), id) });

    // --- step 1: split "alpha beta" into "alpha" and " beta"
    r.ed.view.dispatch({ selection: { anchor: 5 } });
    paragraphEnter(r.ed.view);
    r.derive();
    const [, T] = r.ids() as [NodeId, NodeId, NodeId];
    // head: its text is on the head, and (it is the source) on the tail too
    expect(walk(P).carriers).toEqual([P, T].sort());
    expect(walk(P).origin).toEqual([P]);
    // tail: its text is on the tail, and its history before the split is reachable through the parent
    expect(walk(T).carriers).toEqual([T]);
    expect(walk(T).origin).toEqual([T, P]);
    expect(walk(P).carriers.map(textOf).sort()).toEqual([" beta", "alpha"]); // both halves of the original text are found

    // --- step 2: Backspace at the tail's start joins the halves again
    r.ed.view.dispatch({ changes: { from: 6, to: 7 }, userEvent: "delete.backward" });
    r.derive();
    expect(text()).toBe("alpha\n beta\n\nomega");
    expect(walk(T).carriers).toEqual([P]); // the tail's text now lives in the head's block
    expect(walk(P).carriers).toEqual([P]);
    expect(walk(T).origin).toEqual([T, P]);
    expect(textOf(P)).toBe("alpha\n beta"); // both halves of the original text, in the one carrier

    // --- step 3: delete the unrelated last paragraph
    r.ed.view.dispatch({ changes: { from: 13, to: 18 }, userEvent: "delete.selection" });
    r.derive();
    expect(text()).toBe("alpha\n beta\n\n");
    expect(walk(O).carriers).toEqual([]); // honest: that text is gone
    expect(walk(P).carriers).toEqual([P]); // non-empty for BOTH halves of the split
    expect(walk(T).carriers).toEqual([P]);
    expect([...live()]).toEqual([P]);

    // every node, every step: the walk is non-empty and ends on rows that exist
    for (const row of r.rows()) {
      const o = origin(r.rows(), row.node_id);
      expect(o[0]).toBe(row.node_id);
      for (const id of o) expect(r.row(id)).toBeDefined();
    }
  });

  it("lineage::walk_is_empty_for_the_tail_if_parent_id_is_not_written (the control: this is what the contract test would catch)", async () => {
    const r = await rig("alpha beta");
    const [P] = r.ids() as [NodeId];
    r.ed.view.dispatch({ selection: { anchor: 5 } });
    paragraphEnter(r.ed.view);
    r.derive();
    const [, T] = r.ids() as [NodeId, NodeId];
    const stripped = r.rows().map((x) => ({ ...x, parent_id: null }));
    expect(origin(stripped, T)).toEqual([T]); // no way back to the pre-split history: Ghost View blank on this half
    expect(carriers(stripped, P)).toEqual([P]); // and the head no longer knows where half of its text went
    expect(origin(r.rows(), T)).toEqual([T, P]); // with the real rows both halves resolve
  });

  it("a deleted tail: the head still resolves, the tail's text is honestly gone; a cut-and-paste is a move with a parent", async () => {
    const r = await rig("alpha\n\nbeta\n\ngamma");
    const [a, b, c] = r.ids() as [NodeId, NodeId, NodeId];
    // cut "beta" (a whole paragraph): deleted, and the register remembers it
    r.ed.view.dispatch({ changes: { from: 7, to: 11 }, userEvent: "delete.cut" });
    r.derive();
    // paste it at the end of the document, as its own paragraph
    const end = r.ref.doc.body.length;
    r.ed.view.dispatch({ changes: { from: end, insert: "\n\nbeta" }, userEvent: "input.paste" });
    r.derive();
    const moved = r.ids().find((id) => ![a, b, c].includes(id as NodeId)) as NodeId;
    expect(r.row(moved)).toMatchObject({ born_kind: "move", parent_id: b });
    expect(r.row(b)).toMatchObject({ end_kind: "deleted" });
    expect(origin(r.rows(), moved)).toEqual([moved, b]);
    expect(carriers(r.rows(), b)).toEqual([moved]); // the cut node's text lives on in the moved node
  });
});
