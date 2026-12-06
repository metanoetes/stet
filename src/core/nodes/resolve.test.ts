import { describe, expect, it } from "vitest";
import { resolveAnchors } from "./resolve";
import { nid } from "./testutil";

const A = nid("a");
const B = nid("b");
const C = nid("c");

describe("resolveAnchors", () => {
  const text = "first para\n\nsecond para\n\nthird";

  it("one witness: the paragraph keeps the id", () => {
    const r = resolveAnchors(text, [
      { id: A, pos: 3 },
      { id: B, pos: 14 },
      { id: C, pos: 26 },
    ]);
    expect(r.blocks.map((b) => b.id)).toEqual([A, B, C]);
    expect(r.merged).toEqual([]);
    expect(r.repair).toEqual([]);
    expect(r.orphans).toEqual([]);
  });

  it("two witnesses in one block (a merge): the earliest keeps it, the other is merged into it", () => {
    const merged = "first para\nsecond para";
    // B is listed first on purpose: order of input must not matter
    const r = resolveAnchors(merged, [
      { id: B, pos: 11 },
      { id: A, pos: 0 },
    ]);
    expect(r.blocks).toHaveLength(1);
    expect(r.blocks[0]!.id).toBe(A);
    expect(r.merged).toEqual([{ id: B, into: A }]);
  });

  it("three witnesses: one winner, two losers, both into the winner", () => {
    const r = resolveAnchors("a\nb\nc", [
      { id: C, pos: 4 },
      { id: B, pos: 2 },
      { id: A, pos: 0 },
    ]);
    expect(r.blocks[0]!.id).toBe(A);
    expect(r.merged).toEqual([
      { id: B, into: A },
      { id: C, into: A },
    ]);
  });

  it("a dead witness (a tombstone that resolved onto a neighbour) never outranks a live one", () => {
    // B's character was deleted; its cursor resolved to index 0, the first character of A's block.
    const r = resolveAnchors("alpha", [
      { id: B, pos: 0, alive: false },
      { id: A, pos: 0, alive: true },
    ]);
    expect(r.blocks[0]!.id).toBe(A);
    expect(r.merged).toEqual([{ id: B, into: A }]);
  });

  it("equal positions break ties by id, so every peer picks the same winner", () => {
    const r1 = resolveAnchors("x", [{ id: B, pos: 0 }, { id: A, pos: 0 }]);
    const r2 = resolveAnchors("x", [{ id: A, pos: 0 }, { id: B, pos: 0 }]);
    expect(r1.blocks[0]!.id).toBe(A);
    expect(r2.blocks[0]!.id).toBe(A);
  });

  it("no witness: the block is a repair candidate (id null), not minted here", () => {
    const r = resolveAnchors(text, [
      { id: A, pos: 0 },
      { id: C, pos: 26 },
    ]);
    expect(r.blocks.map((b) => b.id)).toEqual([A, null, C]);
    expect(r.repair).toEqual([1]);
    expect(r.blocks[1]!.witness).toBe(12); // where the repair anchor should point: the block's first character
  });

  it("a witness at the very start and at the very end of a paragraph belongs to it", () => {
    const r = resolveAnchors("abc\n\ndef", [
      { id: A, pos: 0 },
      { id: B, pos: 5 },
    ]);
    expect(r.blocks.map((b) => b.id)).toEqual([A, B]);
    const last = resolveAnchors("abc\n\ndef", [
      { id: A, pos: 2 },
      { id: B, pos: 7 },
    ]);
    expect(last.blocks.map((b) => b.id)).toEqual([A, B]);
  });

  it("a witness one past the end (a deleted last character resolves to the line terminator) is still that paragraph's", () => {
    const r = resolveAnchors("abc\n\ndef", [
      { id: A, pos: 3, alive: false },
      { id: B, pos: 5 },
    ]);
    expect(r.blocks.map((b) => b.id)).toEqual([A, B]);
    expect(r.blocks[0]!.witness).toBe(0); // dead: re-pointed at the first character
  });

  it("a paragraph cut in half: the half that holds the witness keeps the id, the other half is a repair candidate", () => {
    // "head\n\ntail" used to be one paragraph "head tail" whose witness was the 't' of "tail" (index 5 before the cut).
    const r = resolveAnchors("head\n\ntail", [{ id: A, pos: 6 }]);
    expect(r.blocks.map((b) => b.id)).toEqual([null, A]);
    expect(r.repair).toEqual([0]);
  });

  it("a live witness in a blank gap belongs to no block: reported as an orphan", () => {
    const r = resolveAnchors("one\n\n\n\ntwo", [
      { id: A, pos: 0 },
      { id: B, pos: 5 },
      { id: C, pos: 8 },
    ]);
    expect(r.orphans).toEqual([B]);
    expect(r.blocks.map((b) => b.id)).toEqual([A, C]);
  });

  it("an empty document resolves to nothing; every witness is an orphan", () => {
    const r = resolveAnchors("", [{ id: A, pos: 0 }]);
    expect(r.blocks).toEqual([]);
    expect(r.orphans).toEqual([A]);
  });
});
