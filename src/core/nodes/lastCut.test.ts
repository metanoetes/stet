import { describe, expect, it } from "vitest";
import { CUT_TTL_MS, LastCutRegister, hashText } from "./lastCut";
import { classify, nid } from "./testutil";
import { planTransition } from "./plan";
import { preOf, apply } from "./testutil";

const CUT = nid("cut");
const T0 = 1_000_000;

describe("lastCut register", () => {
  it("a paste of the cut text within the TTL is a MOVE whose parent is the cut node", () => {
    const r = new LastCutRegister();
    r.record("Some paragraph.", CUT, T0);
    expect(r.consume("Some paragraph.", T0 + 5_000)).toEqual({ born: "move", parent: CUT });
  });

  it("the TTL is 30 s inclusive; one millisecond later it is a fresh node", () => {
    const r = new LastCutRegister();
    r.record("x y z", CUT, T0);
    expect(r.peek("x y z", T0 + CUT_TTL_MS)).toEqual({ born: "move", parent: CUT });
    expect(r.peek("x y z", T0 + CUT_TTL_MS + 1)).toEqual({ born: "paste" });
  });

  it("a different text is a fresh node and leaves the register intact", () => {
    const r = new LastCutRegister();
    r.record("the cut text", CUT, T0);
    expect(r.consume("some other text", T0 + 1)).toEqual({ born: "paste" });
    expect(r.consume("the cut text", T0 + 2)).toEqual({ born: "move", parent: CUT });
  });

  it("a hit is consumed: pasting the same text again is a copy, not a second move", () => {
    const r = new LastCutRegister();
    r.record("once", CUT, T0);
    expect(r.consume("once", T0 + 1).born).toBe("move");
    expect(r.consume("once", T0 + 2).born).toBe("paste");
  });

  it("only the LAST cut counts", () => {
    const r = new LastCutRegister();
    r.record("first", nid("one"), T0);
    r.record("second", nid("two"), T0 + 1);
    expect(r.peek("first", T0 + 2).born).toBe("paste");
    expect(r.peek("second", T0 + 2)).toEqual({ born: "move", parent: nid("two") });
  });

  it("matches ignoring leading and trailing whitespace (a cut line pastes back with its newline)", () => {
    const r = new LastCutRegister();
    r.record("para\n", CUT, T0);
    expect(r.peek("\n  para", T0).born).toBe("move");
  });

  it("a blank cut records nothing", () => {
    const r = new LastCutRegister();
    r.record("  \n", CUT, T0);
    expect(r.current).toBeNull();
  });

  it("the hash separates texts that differ by one character or by length", () => {
    expect(hashText("abc")).not.toBe(hashText("abd"));
    expect(hashText("abc")).not.toBe(hashText("abcc"));
    expect(hashText("abc")).toBe(hashText("abc"));
  });
});

describe("planTransition: births and the register", () => {
  const DOC = "alpha\n\ngamma\n\ndelta";
  let n = 0;
  const mint = () => nid(`m${n++}`);
  const ctx = (over: Partial<Parameters<typeof planTransition>[3]>) => ({ mint, paste: false, cut: false, register: new LastCutRegister(), now: T0, ...over });

  it("cutting a whole paragraph ends it as deleted and offers a cut record; the paste elsewhere is born 'move' with that parent", () => {
    const reg = new LastCutRegister();
    const pre = preOf(DOC);
    const cutEdit = apply(DOC, [{ from: 7, to: 12 }]);
    const cutPlan = planTransition(pre, { text: cutEdit.post }, cutEdit.edits, ctx({ cut: true, register: reg }));
    expect(cutPlan.ops).toEqual([{ op: "end", id: nid("b"), kind: "deleted" }]);
    expect(cutPlan.cutRecord).toEqual({ text: "gamma", nodeId: nid("b") });
    reg.record(cutPlan.cutRecord!.text, cutPlan.cutRecord!.nodeId, T0);

    // paste it at the end, 10 s later
    const pre2 = preOf(cutEdit.post, ["a", "c"]);
    const pasteEdit = apply(cutEdit.post, [{ from: cutEdit.post.length, insert: "\n\ngamma" }]);
    const p = planTransition(pre2, { text: pasteEdit.post }, pasteEdit.edits, ctx({ paste: true, register: reg, now: T0 + 10_000 }));
    expect(p.ops).toEqual([{ op: "born", id: expect.stringMatching(/^n_/), born: "move", parent: nid("b"), at: pasteEdit.post.length - 5 }]);
  });

  it("after the TTL, or with different text, the same paste is a fresh 'paste' node with no parent", () => {
    const reg = new LastCutRegister();
    reg.record("gamma", nid("b"), T0);
    const base = apply(DOC, [{ from: 7, to: 12 }]).post;
    const pre = preOf(base, ["a", "c"]);
    const e = apply(base, [{ from: base.length, insert: "\n\ngamma" }]);
    const late = planTransition(pre, { text: e.post }, e.edits, ctx({ paste: true, register: reg, now: T0 + CUT_TTL_MS + 1 }));
    expect(late.ops[0]).toMatchObject({ op: "born", born: "paste", parent: null });

    const e2 = apply(base, [{ from: base.length, insert: "\n\nGAMMA" }]);
    const other = planTransition(pre, { text: e2.post }, e2.edits, ctx({ paste: true, register: reg, now: T0 + 1 }));
    expect(other.ops[0]).toMatchObject({ op: "born", born: "paste", parent: null });
  });

  it("typing a new paragraph (not a paste) is born 'init'; a split tail is born 'split' even inside a paste", () => {
    const t = classify(DOC, [{ from: DOC.length, insert: "\n\nbrand new" }]);
    expect(t.t.fresh).toEqual([{ block: 3, parent: null }]);
    const typed = planTransition(t.pre, { text: t.post }, apply(DOC, [{ from: DOC.length, insert: "\n\nbrand new" }]).edits, ctx({}));
    expect(typed.ops).toEqual([{ op: "born", id: expect.stringMatching(/^n_/), born: "init", parent: null, at: DOC.length + 2 }]);

    const e = apply(DOC, [{ from: 2, insert: "\n\nX\n\n" }]);
    const pasted = planTransition(preOf(DOC), { text: e.post }, e.edits, ctx({ paste: true }));
    expect(pasted.ops.filter((o) => o.op === "born").map((o) => (o.op === "born" ? [o.born, o.parent] : []))).toEqual([
      ["paste", null],
      ["split", nid("a")],
    ]);
  });

  it("a cut that spans two paragraphs records nothing (it could not be pasted back as one node)", () => {
    const e = apply(DOC, [{ from: 3, to: 10 }]);
    const p = planTransition(preOf(DOC), { text: e.post }, e.edits, ctx({ cut: true }));
    expect(p.cutRecord).toBeNull();
  });
});
