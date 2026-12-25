// Pure anchor planning (no DOM, no CodeMirror, no Automerge WASM needed for the planner itself).
// Covers split/merge/delete/undo identity, ATX headings, the cut register, and the anchor records a
// real Automerge doc ends up with after the planner's ops are written in the edit's own change.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { ensureReady } from "../src/automerge/init";
import { initDoc, readDeletedAnchorPassages, readDocHistoryFrames } from "../src/automerge/doc";
import type { NodeId } from "../src/automerge/doc";
import { classifyTransition } from "../src/anchors/classify";
import type { Edit, PreState } from "../src/anchors/classify";
import { LastCutRegister, CUT_TTL_MS } from "../src/anchors/lastCut";
import { planTransition } from "../src/anchors/plan";
import type { PlanContext } from "../src/anchors/plan";
import { resolveAnchors } from "../src/anchors/resolve";
import { firstInk, splitParagraphs } from "../src/anchors/split";
import { writeOps } from "../src/anchors/write";
import { DOC_ID, HUMAN_A } from "../src/automerge/testkit";

const BODY: A.Prop[] = ["body"];
const nid = (s: string) => `n_${s.padEnd(12, "a")}` as NodeId;
const A0 = nid("a");
const B0 = nid("b");
const T0 = nid("t");
const U0 = nid("u");

beforeAll(ensureReady);

/** A paragraph map for `text` with the given ids, witnesses at each block's first ink. */
function preOf(text: string, ids: readonly NodeId[]): PreState {
  const blocks = splitParagraphs(text);
  return {
    text,
    paras: blocks.map((b, i) => ({ id: ids[i]!, start: b.start, end: b.end, witness: firstInk(text, b.start, b.end) })),
  };
}

const ctx = (over: Partial<PlanContext> = {}): PlanContext => ({
  mint: () => T0,
  paste: false,
  cut: false,
  register: new LastCutRegister(),
  now: 0,
  ...over,
});

describe("splitParagraphs: blocks, ATX headings and fences", () => {
  it("blank-line blocks and ATX headings are separate nodes", () => {
    const text = "alpha beta\n\n# Heading\nafter heading\n\nlast";
    expect(splitParagraphs(text).map((b) => [b.text, b.kind])).toEqual([
      ["alpha beta", "paragraph"],
      ["# Heading", "heading"],
      ["after heading", "paragraph"],
      ["last", "paragraph"],
    ]);
  });

  it("a heading with no blank line around it is still its own block", () => {
    expect(splitParagraphs("before\n## H\nafter").map((b) => b.text)).toEqual(["before", "## H", "after"]);
    expect(splitParagraphs("before\n## H\nafter")[1]!.kind).toBe("heading");
  });

  it("a closed fence, including blank lines, is one block; an unclosed fence is ordinary text", () => {
    const fence = "```js\nconst a = 1;\n\n# not a heading\n```";
    expect(splitParagraphs(`intro\n\n${fence}\n\noutro`).map((b) => b.text)).toEqual(["intro", fence, "outro"]);
    expect(splitParagraphs("```\nstill typing\n\nnext para").map((b) => b.text)).toEqual(["```\nstill typing", "next para"]);
  });

  it("an empty or whitespace-only document has no blocks", () => {
    for (const s of ["", "  ", "\n\n\n", " \t\n  \n"]) expect(splitParagraphs(s)).toEqual([]);
  });
});

describe("split: one Enter mints a tail id whose parent is the head", () => {
  const pre = preOf("alpha beta", [A0]);
  const edit: Edit = { fromA: 5, toA: 5, fromB: 5, toB: 7 };
  const post = "alpha\n\n beta";

  it("verdicts/plan say split, and the ops are born(t, split, parent a) with no end for a", () => {
    const plan = planTransition(pre, { text: post }, [edit], ctx());
    expect(plan.paras.map((p) => [p.id, p.start, p.end])).toEqual([
      [A0, 0, 5],
      [T0, 7, 12],
    ]);
    expect(plan.ops).toEqual([{ op: "born", id: T0, born: "split", parent: A0, at: 8 }]);
    const splitVerdict = plan.transition.verdicts.find((v) => v.kind === "split");
    expect(splitVerdict).toMatchObject({ kind: "split", id: A0, block: 0, tails: [1] });
    expect(plan.transition.fresh).toEqual([{ block: 1, parent: A0 }]);
  });

  it("applying the same change to a real doc leaves anchors[t] = {born: split, parent: a} and a live head", () => {
    let d = initDoc(DOC_ID, { author: HUMAN_A });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 0, 0, "alpha beta");
      writeOps(x, [{ op: "born", id: A0, born: "init", parent: null, at: 0 }]);
    });
    const beforeCount = A.getChangesMetaSince(d, []).length;
    const before = d;
    d = A.change(d, (x) => {
      A.splice(x, BODY, 5, 0, "\n\n");
      writeOps(x, planTransition(pre, { text: post }, [edit], ctx()).ops);
    });
    expect(A.getChangesMetaSince(d, []).length).toBe(beforeCount + 1); // text + anchor = ONE change
    expect(d.body).toBe(post);
    const t = d.anchors[T0]!;
    expect(t.id.toString()).toBe(T0);
    expect(t.born.toString()).toBe("split");
    expect(t.parent!.toString()).toBe(A0);
    expect(d.anchors[A0]!.end).toBeUndefined();
    expect(A.isImmutableString(t.id)).toBe(true);
    expect(A.isImmutableString(t.parent)).toBe(true);
    expect(A.isImmutableString(t.at)).toBe(true);
    expect(A.isImmutableString(t.born)).toBe(true);

    // The one split change applied alone to the pre-split doc carries both the text AND the anchor.
    const last = A.getLastLocalChange(d)!;
    const replayed = A.applyChanges(A.clone(before), [last])[0]!;
    expect(replayed.body).toBe(post);
    expect(replayed.anchors[T0]!.parent!.toString()).toBe(A0);
  });

  it("a fresh block typed from an empty document is born init with no parent", () => {
    const plan = planTransition({ text: "", paras: [] }, { text: "hello" }, [{ fromA: 0, toA: 0, fromB: 0, toB: 5 }], ctx());
    expect(plan.ops).toEqual([{ op: "born", id: T0, born: "init", parent: null, at: 0 }]);
  });
});

describe("merge via deleting the separator ends the loser as merged", () => {
  const pre = preOf("alpha\n\nbeta", [A0, B0]);

  it("deleting the whole blank-line separator merges b into a", () => {
    const plan = planTransition(pre, { text: "alphabeta" }, [{ fromA: 5, toA: 7, fromB: 5, toB: 5 }], ctx());
    expect(plan.paras.map((p) => [p.id, p.start, p.end])).toEqual([[A0, 0, 9]]);
    expect(plan.ops).toEqual([{ op: "end", id: B0, kind: "merged", into: A0 }]);
    expect(plan.transition.verdicts).toContainEqual({ kind: "merged", id: B0, into: A0 });
  });

  it("Backspace at the start of beta (deleting either single newline) is also a merge, never a delete", () => {
    for (const edit of [
      { fromA: 5, toA: 6, fromB: 5, toB: 5 },
      { fromA: 6, toA: 7, fromB: 6, toB: 6 },
    ]) {
      const plan = planTransition(pre, { text: "alpha\nbeta" }, [edit], ctx());
      expect(plan.ops).toEqual([{ op: "end", id: B0, kind: "merged", into: A0 }]);
    }
  });

  it("merge writes end.kind=merged with into as ImmutableString values on a real doc", () => {
    let d = A.change(initDoc(DOC_ID, { author: HUMAN_A }), (x) => {
      A.splice(x, BODY, 0, 0, "alpha\n\nbeta");
      writeOps(x, [
        { op: "born", id: A0, born: "init", parent: null, at: 0 },
        { op: "born", id: B0, born: "init", parent: null, at: 7 },
      ]);
    });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 5, 2);
      writeOps(x, [{ op: "end", id: B0, kind: "merged", into: A0 }]);
    });
    expect(d.body).toBe("alphabeta");
    const b = d.anchors[B0]!;
    expect(b.end!.kind.toString()).toBe("merged");
    expect(b.end!.into!.toString()).toBe(A0);
    expect(A.isImmutableString(b.end!.kind)).toBe(true);
    expect(A.isImmutableString(b.end!.into)).toBe(true);
    expect(d.anchors[A0]!.end).toBeUndefined();
    expect(Object.entries(d.anchors).filter(([, a]) => !a.end).map(([id]) => id)).toEqual([A0]);
  });
});

describe("delete: removed ink is `deleted`, not `merged`", () => {
  const pre = preOf("alpha\n\nbeta", [A0, B0]);

  it("selecting all of beta and deleting writes end.kind=deleted with no into", () => {
    const plan = planTransition(pre, { text: "alpha\n\n" }, [{ fromA: 7, toA: 11, fromB: 7, toB: 7 }], ctx());
    expect(plan.paras.map((p) => p.id)).toEqual([A0]);
    expect(plan.ops).toEqual([{ op: "end", id: B0, kind: "deleted" }]);
    expect(plan.transition.verdicts).toContainEqual({ kind: "deleted", id: B0 });
  });

  it("removing a whole document paragraph ending at EOF is deleted", () => {
    const p2 = preOf("alpha\n\nbeta", [A0, B0]);
    const t = classifyTransition(p2, { text: "alpha" }, [{ fromA: 5, toA: 11, fromB: 5, toB: 5 }]);
    expect(t.verdicts.find((v) => v.id === B0)).toEqual({ kind: "deleted", id: B0 });
    expect(t.verdicts.find((v) => v.id === A0)).toEqual({ kind: "kept", id: A0, block: 0, rewrite: false });
  });
});

describe("undo / redo never recycles an id", () => {
  it("undo of a split merges the tail back into the head; redo mints a new id instead of reviving the dead one", () => {
    const pre = preOf("alpha beta", [A0]);
    const split = planTransition(pre, { text: "alpha\n\n beta" }, [{ fromA: 5, toA: 5, fromB: 5, toB: 7 }], ctx());
    expect(split.paras[1]!.id).toBe(T0);

    // Undo: delete the inserted separator from the post-split text.
    const pre2 = preOf("alpha\n\n beta", [A0, T0]);
    const undo = planTransition(pre2, { text: "alpha beta" }, [{ fromA: 5, toA: 7, fromB: 5, toB: 5 }], ctx());
    expect(undo.ops).toEqual([{ op: "end", id: T0, kind: "merged", into: A0 }]);
    expect(undo.paras.map((p) => p.id)).toEqual([A0]);

    // Redo: the same text edit again, but the tail is gone. A NEW id is minted; T0 is not resurrected.
    const redo = planTransition(preOf("alpha beta", [A0]), { text: "alpha\n\n beta" }, [{ fromA: 5, toA: 5, fromB: 5, toB: 7 }], ctx({ mint: () => U0 }));
    expect(redo.paras.map((p) => p.id)).toEqual([A0, U0]);
    expect(redo.ops).toEqual([{ op: "born", id: U0, born: "split", parent: A0, at: 8 }]);
    expect(redo.ops.some((o) => "id" in o && o.id === T0)).toBe(false);
  });

  it("undo of a delete re-types a NEW node; the deleted anchor stays deleted", () => {
    const pre = preOf("alpha\n\nbeta", [A0, B0]);
    const del = planTransition(pre, { text: "alpha\n\n" }, [{ fromA: 7, toA: 11, fromB: 7, toB: 7 }], ctx());
    expect(del.ops).toEqual([{ op: "end", id: B0, kind: "deleted" }]);

    const undo = planTransition(preOf("alpha\n\n", [A0]), { text: "alpha\n\nbeta" }, [{ fromA: 7, toA: 7, fromB: 7, toB: 11 }], ctx({ mint: () => U0 }));
    expect(undo.paras.map((p) => p.id)).toEqual([A0, U0]);
    expect(undo.ops).toEqual([{ op: "born", id: U0, born: "init", parent: null, at: 7 }]);
    expect(undo.ops.some((o) => "id" in o && o.id === B0)).toBe(false);
  });
});

describe("ATX headings get their own persistent nodes", () => {
  it("typing 'heading + paragraph' mints one id per block in one plan", () => {
    const ids = [A0, B0, T0];
    let i = 0;
    const post = "# Title\nBody\n\nnext";
    const plan = planTransition(
      { text: "", paras: [] },
      { text: post },
      [{ fromA: 0, toA: 0, fromB: 0, toB: post.length }],
      ctx({ mint: () => ids[i++]! }),
    );
    expect(plan.transition.blocks.map((b) => b.kind)).toEqual(["heading", "paragraph", "paragraph"]);
    expect(plan.paras.map((p) => p.id)).toEqual(ids);
    expect(plan.ops).toEqual([
      { op: "born", id: A0, born: "init", parent: null, at: 0 },
      { op: "born", id: B0, born: "init", parent: null, at: 8 },
      { op: "born", id: T0, born: "init", parent: null, at: 14 },
    ]);

    let d = initDoc(DOC_ID, { author: HUMAN_A });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 0, 0, post);
      writeOps(x, plan.ops);
    });
    expect(d.anchors[A0]!.born.toString()).toBe("init");
    expect(d.anchors[B0]!.born.toString()).toBe("init");
    expect(A.getCursorPosition(d, BODY, d.anchors[A0]!.at.toString())).toBe(0);
    expect(A.getCursorPosition(d, BODY, d.anchors[B0]!.at.toString())).toBe(8);
  });
});

describe("resolveAnchors: reconciliation from document state", () => {
  it("two witnesses in one block: the earliest keeps it, the loser is merged into it", () => {
    const r = resolveAnchors("first para\nsecond para", [
      { id: B0, pos: 11, alive: true },
      { id: A0, pos: 0, alive: true },
    ]);
    expect(r.blocks.map((b) => b.id)).toEqual([A0]);
    expect(r.merged).toEqual([{ id: B0, into: A0 }]);
  });

  it("a dead witness never outranks a live one; a block with no witness is a repair candidate", () => {
    const dead = resolveAnchors("alpha", [
      { id: B0, pos: 0, alive: false },
      { id: A0, pos: 0, alive: true },
    ]);
    expect(dead.blocks[0]!.id).toBe(A0);
    expect(dead.merged).toEqual([{ id: B0, into: A0 }]);

    const gap = resolveAnchors("one\n\ntwo", [{ id: A0, pos: 0, alive: true }]);
    expect(gap.blocks.map((b) => b.id)).toEqual([A0, null]);
    expect(gap.repair).toEqual([1]);
  });

  it("an anchor whose witness lives in no block is an orphan (ended deleted by reconcile)", () => {
    const r = resolveAnchors("only one", [{ id: A0, pos: 0, alive: true }, { id: B0, pos: 99, alive: false }]);
    expect(r.orphans).toEqual([B0]);
  });
});

describe("last cut register: move vs paste", () => {
  it("a cut is recorded in the plan; a matching paste within TTL becomes born=move with parent", () => {
    const reg = new LastCutRegister();
    const pre = preOf("alpha\n\nbeta", [A0, B0]);
    const cutPlan = planTransition(pre, { text: "alpha\n\n" }, [{ fromA: 7, toA: 11, fromB: 7, toB: 7 }], ctx({ cut: true, register: reg }));
    expect(cutPlan.cutRecord).toEqual({ text: "beta", nodeId: B0 });
    reg.record(cutPlan.cutRecord!.text, cutPlan.cutRecord!.nodeId, 1_000);

    const pasteCtx = ctx({ paste: true, register: reg, now: 1_000 + CUT_TTL_MS });
    const paste = planTransition(preOf("alpha\n\n", [A0]), { text: "alpha\n\nbeta" }, [{ fromA: 7, toA: 7, fromB: 7, toB: 11 }], pasteCtx);
    expect(paste.ops).toEqual([{ op: "born", id: T0, born: "move", parent: B0, at: 7 }]);

    const late = planTransition(preOf("alpha\n\n", [A0]), { text: "alpha\n\nbeta" }, [{ fromA: 7, toA: 7, fromB: 7, toB: 11 }], ctx({ paste: true, register: reg, now: 1_000 + CUT_TTL_MS + 1 }));
    expect(late.ops).toEqual([{ op: "born", id: T0, born: "paste", parent: null, at: 7 }]);
  });

  it("multi-paragraph cut and paste preserves born=move parent lineage for every moved block", () => {
    const reg = new LastCutRegister();
    const C0 = nid("c");
    const pre = preOf("# Section\n\nFirst body\n\nTrailing", [A0, B0, C0]);
    // Cut "# Section\n\nFirst body\n\n"
    const cutPlan = planTransition(
      pre,
      { text: "Trailing" },
      [{ fromA: 0, toA: 23, fromB: 0, toB: 0 }],
      ctx({ cut: true, register: reg }),
    );
    expect(cutPlan.cutRecord).toBeNull();
    expect(cutPlan.cutBlocks).toEqual([
      { text: "# Section", nodeId: A0 },
      { text: "First body", nodeId: B0 },
    ]);
    reg.recordBlocks(cutPlan.cutBlocks!, 2_000);

    const minted = [T0, U0];
    let idx = 0;
    const pastePlan = planTransition(
      preOf("Trailing", [C0]),
      { text: "Trailing\n\n# Section\n\nFirst body" },
      [{ fromA: 8, toA: 8, fromB: 8, toB: 31 }],
      ctx({ paste: true, register: reg, now: 2_500, mint: () => minted[idx++]! }),
    );
    expect(pastePlan.ops).toEqual([
      { op: "born", id: T0, born: "move", parent: A0, at: 10 },
      { op: "born", id: U0, born: "move", parent: B0, at: 21 },
    ]);

    // Consuming by nodeId removes only the matched block, leaving other multi-cut entries intact
    expect(reg.consume(A0)).toBe(true);
    expect(reg.peek("# Section", 2_600)).toEqual({ born: "paste" });
    expect(reg.peek("First body", 2_600)).toEqual({ born: "move", parent: B0 });
    expect(reg.consume(B0)).toBe(true);
    expect(reg.peek("First body", 2_600)).toEqual({ born: "paste" });
  });

  it("readDocHistoryFrames and readDeletedAnchorPassages recover CRDT checkpoints and deleted cuts", () => {
    let d = initDoc(DOC_ID, { author: HUMAN_A });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 0, 0, "Opening thesis\n\nAbandoned paragraph cut during revision");
      writeOps(x, [
        { op: "born", id: A0, born: "init", parent: null, at: 0 },
        { op: "born", id: B0, born: "init", parent: null, at: 16 },
      ]);
    });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 14, 41, "");
      writeOps(x, [{ op: "end", id: B0, kind: "deleted" }]);
    });

    const frames = readDocHistoryFrames(d);
    expect(frames.map((f) => f.body)).toEqual([
      "Opening thesis\n\nAbandoned paragraph cut during revision",
      "Opening thesis",
    ]);
    const deleted = readDeletedAnchorPassages(d);
    expect(deleted).toHaveLength(1);
    expect(deleted[0]!.nodeId).toBe(B0);
    expect(deleted[0]!.text).toBe("Abandoned paragraph cut during revision");
  });
});
