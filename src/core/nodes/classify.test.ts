import { describe, expect, it } from "vitest";
import { classifyTransition } from "./classify";
import { classify, nid, preOf, summary } from "./testutil";

// a = "alpha beta" [0,10)   b = "gamma" [12,17)   c = "delta" [19,24)
const DOC = "alpha beta\n\ngamma\n\ndelta";

describe("classifyTransition: the five edits the design exists for", () => {
  it("1. typing inside a paragraph: everything is kept, nothing is born, nothing ends", () => {
    const { t } = classify(DOC, [{ from: 3, insert: "X" }]);
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.fresh).toEqual([]);
    expect(t.refresh).toEqual([]);
    expect(t.owners).toEqual([nid("a"), nid("b"), nid("c")]);
  });

  it("2. Enter (a paragraph break) in the middle of a paragraph: SPLIT, the tail is fresh and its parent is the source", () => {
    const { t, post } = classify(DOC, [{ from: 5, insert: "\n\n" }]);
    expect(post).toBe("alpha\n\n beta\n\ngamma\n\ndelta");
    expect(summary(t)).toEqual(["split:a", "kept:b", "kept:c"]);
    expect(t.verdicts[0]).toMatchObject({ kind: "split", block: 0, tails: [1] });
    expect(t.fresh).toEqual([{ block: 1, parent: nid("a") }]);
    expect(t.owners).toEqual([nid("a"), null, nid("b"), nid("c")]);
    expect(t.witness[1]).toBe(8); // the tail's witness is its first ink ("b" of " beta"; the leading space is skipped)
  });

  it("2b. a single newline is a soft line break, not a new paragraph: kept", () => {
    const { t } = classify(DOC, [{ from: 5, insert: "\n" }]);
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
  });

  it("2c. Enter at the very end, or the very start, of a paragraph does not split: there is no text on the other side", () => {
    expect(summary(classify(DOC, [{ from: 10, insert: "\n\n" }]).t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(summary(classify(DOC, [{ from: 12, insert: "\n\n" }]).t)).toEqual(["kept:a", "kept:b", "kept:c"]);
  });

  it("3. Backspace at the start of a paragraph (joining it to the previous one): the second is MERGED into the first, never deleted", () => {
    // the cursor is at 12, the first character of b; Backspace removes the character before it (index 11)
    const { t, post } = classify(DOC, [{ from: 11, to: 12 }]);
    expect(post).toBe("alpha beta\ngamma\n\ndelta");
    expect(summary(t)).toEqual(["kept:a", "merged:b>a", "kept:c"]);
    expect(t.verdicts.some((v) => v.kind === "deleted")).toBe(false);
    expect(t.owners).toEqual([nid("a"), nid("c")]);
    expect(t.fresh).toEqual([]);
  });

  it("3b. any single-newline deletion in the separator joins; so does Delete at the end of the previous paragraph", () => {
    for (const from of [10, 11]) {
      const { t } = classify(DOC, [{ from, to: from + 1 }]);
      expect(summary(t)).toEqual(["kept:a", "merged:b>a", "kept:c"]);
    }
  });

  it("4. selecting a whole paragraph and deleting it: DELETED, never merged", () => {
    const { t, post } = classify(DOC, [{ from: 12, to: 17 }]);
    expect(post).toBe("alpha beta\n\n\n\ndelta");
    expect(summary(t)).toEqual(["kept:a", "deleted:b", "kept:c"]);
    expect(t.verdicts.some((v) => v.kind === "merged")).toBe(false);
    expect(t.owners).toEqual([nid("a"), nid("c")]);
  });

  it("4b. ... however much of the surrounding separator the selection took with it", () => {
    for (const [from, to] of [
      [12, 19], // the paragraph and the separator after it
      [10, 17], // the separator before it and the paragraph
    ] as const) {
      const { t, post } = classify(DOC, [{ from, to }]);
      expect(summary(t), `delete [${from},${to}) -> ${JSON.stringify(post)}`).toEqual(["kept:a", "deleted:b", "kept:c"]);
    }
  });

  it("4b'. a selection that also eats BOTH separators deletes b and, because a and c now touch, joins c into a (text really did join)", () => {
    const { t, post } = classify(DOC, [{ from: 10, to: 19 }]);
    expect(post).toBe("alpha betadelta");
    expect(summary(t)).toEqual(["kept:a", "deleted:b", "merged:c>a"]);
  });

  it("4c. deleting the first and the last paragraph", () => {
    expect(summary(classify(DOC, [{ from: 0, to: 12 }]).t)).toEqual(["deleted:a", "kept:b", "kept:c"]);
    expect(summary(classify(DOC, [{ from: 17, to: 24 }]).t)).toEqual(["kept:a", "kept:b", "deleted:c"]);
  });

  it("4d. deleting everything", () => {
    const { t, post } = classify(DOC, [{ from: 0, to: DOC.length }]);
    expect(post).toBe("");
    expect(summary(t)).toEqual(["deleted:a", "deleted:b", "deleted:c"]);
    expect(t.blocks).toEqual([]);
  });

  it("5. paste over a selected paragraph: the paragraph is REWRITTEN (keeps its id), not deleted and not merged", () => {
    const { t, post } = classify(DOC, [{ from: 12, to: 17, insert: "pasted text" }]);
    expect(post).toBe("alpha beta\n\npasted text\n\ndelta");
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.verdicts[1]).toMatchObject({ kind: "kept", rewrite: true, block: 1 });
    expect(t.refresh).toEqual([nid("b")]); // its witness character died with the old text: `at` must be rewritten
    expect(t.fresh).toEqual([]);
  });

  it("5b. paste several paragraphs over one: the first keeps the id, the rest are fresh (no parent: they came from outside)", () => {
    const { t } = classify(DOC, [{ from: 12, to: 17, insert: "p1\n\np2\n\np3" }]);
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.verdicts[1]).toMatchObject({ kind: "kept", rewrite: true, block: 1 });
    expect(t.fresh).toEqual([
      { block: 2, parent: null },
      { block: 3, parent: null },
    ]);
  });

  it("6. replacing a paragraph wholesale (type over a selection): kept as a rewrite", () => {
    const { t } = classify(DOC, [{ from: 19, to: 24, insert: "z" }]);
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.verdicts[2]).toMatchObject({ kind: "kept", rewrite: true });
  });

  it("6b. replacing a paragraph with only whitespace is a delete (no ink was inserted)", () => {
    expect(summary(classify(DOC, [{ from: 12, to: 17, insert: "  " }]).t)).toEqual(["kept:a", "deleted:b", "kept:c"]);
  });

  it("6c. a selection from the middle of one paragraph to the middle of the next, replaced: they join (merged), neither is deleted", () => {
    const { t, post } = classify(DOC, [{ from: 7, to: 15, insert: "-" }]);
    expect(post).toBe("alpha b-ma\n\ndelta");
    expect(summary(t)).toEqual(["kept:a", "merged:b>a", "kept:c"]);
  });

  it("6d. ...but a selection from the middle of one paragraph to the END of the next deletes the second, because none of its ink is left", () => {
    expect(summary(classify(DOC, [{ from: 7, to: 17 }]).t)).toEqual(["kept:a", "deleted:b", "kept:c"]);
  });

  it("6e. a selection spanning paragraphs with a paragraph break typed over it keeps BOTH identities (each side still has its own ink)", () => {
    const { t, post } = classify(DOC, [{ from: 7, to: 15, insert: "\n\n" }]);
    expect(post).toBe("alpha b\n\nma\n\ndelta");
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.refresh).toEqual([nid("b")]); // b's witness ("g" of gamma) was inside the deleted range
  });
});

describe("classifyTransition: structure", () => {
  it("a heading typed into the middle of a paragraph splits it (decision #3)", () => {
    const text = "line one\nline two";
    const { t, post } = classify(text, [{ from: 9, insert: "# " }]);
    expect(post).toBe("line one\n# line two");
    expect(summary(t)).toEqual(["split:a"]);
    expect(t.fresh).toEqual([{ block: 1, parent: nid("a") }]);
  });

  it("closing a fence around paragraphs merges them into the first; an unclosed fence line changes nothing", () => {
    const only = classify(DOC, [{ from: 0, insert: "```\n" }]);
    expect(summary(only.t)).toEqual(["kept:a", "kept:b", "kept:c"]);

    const both = classify(DOC, [
      { from: 0, insert: "```\n" },
      { from: 24, insert: "\n```" },
    ]);
    expect(summary(both.t)).toEqual(["kept:a", "merged:b>a", "merged:c>a"]);
  });

  it("an edit far above does not disturb paragraphs it does not touch (fast path)", () => {
    const { t } = classify(DOC, [{ from: 0, insert: "ZZZZ" }]);
    expect(summary(t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(t.witness).toEqual([4, 16, 23]); // a's witness (the 'a') moved by 4; b and c by 4
  });

  it("the witness is carried through when its character survives, and re-pointed when it does not", () => {
    const kept = classify(DOC, [{ from: 6, to: 10 }]); // delete "beta"; a's witness is index 0
    expect(kept.t.refresh).toEqual([]);
    expect(kept.t.witness[0]).toBe(0);

    const died = classify(DOC, [{ from: 0, to: 6 }]); // delete "alpha ": the witness is gone but "beta" lives on
    expect(summary(died.t)).toEqual(["kept:a", "kept:b", "kept:c"]);
    expect(died.t.refresh).toEqual([nid("a")]);
    expect(died.t.witness[0]).toBe(0);
  });

  it("the split head is the block holding the witness, even if the witness is not the paragraph's first character", () => {
    // a's witness drifted to index 6 ('b' of beta); Enter after "al" puts the witness in the TAIL, so the tail keeps the id
    const pre = preOf(DOC);
    pre.paras[0]!.witness = 6;
    const edits = [{ fromA: 2, toA: 2, fromB: 2, toB: 4 }];
    const post = "al\n\npha beta\n\ngamma\n\ndelta";
    const t = classifyTransition(pre, { text: post }, edits);
    expect(t.owners[1]).toBe(nid("a"));
    expect(t.owners[0]).toBeNull();
    expect(t.fresh).toEqual([{ block: 0, parent: nid("a") }]);
    expect(summary(t)[0]).toBe("split:a"); // the owner is the block with the witness; the head half is the fresh one, parent = a
  });

  it("a paragraph split into three by a pasted block", () => {
    const { t } = classify(DOC, [{ from: 5, insert: "\n\nX\n\n" }]);
    expect(summary(t)).toEqual(["split:a", "kept:b", "kept:c"]);
    expect(t.fresh).toEqual([
      { block: 1, parent: null }, // the pasted "X": nothing came from the old text
      { block: 2, parent: nid("a") }, // " beta"
    ]);
  });

  it("an empty pre-edit document: the first typed character opens a fresh block", () => {
    const { t } = classify("", [{ from: 0, insert: "hello" }]);
    expect(t.verdicts).toEqual([]);
    expect(t.fresh).toEqual([{ block: 0, parent: null }]);
  });

  it("a multi-range ChangeSet (two edits in one transaction) is classified as one transition", () => {
    const { t } = classify(DOC, [
      { from: 3, insert: "X" },
      { from: 12, to: 17 },
    ]);
    expect(summary(t)).toEqual(["kept:a", "deleted:b", "kept:c"]);
  });
});
