import { describe, it, expect } from "vitest";
import {
  TraceEvent,
  applyEvent,
  appendReversal,
  reduceTrace,
} from "./trace.ts";

function ev(partial: Partial<TraceEvent>): TraceEvent {
  return {
    id: partial.id ?? "e" + Math.random().toString(36).slice(2),
    seq: partial.seq ?? 1,
    t: 0,
    origin: partial.origin ?? "human",
    kind: partial.kind ?? "insert",
    from: partial.from ?? 0,
    to: partial.to ?? 0,
    inserted: partial.inserted ?? "",
    deleted: partial.deleted ?? "",
    selection: partial.selection ?? { anchor: 0, head: 0 },
    reversalOf: partial.reversalOf,
  };
}

describe("applyEvent", () => {
  it("insert splices text at from", () => {
    const e = ev({ kind: "insert", from: 5, to: 5, inserted: " world" });
    expect(applyEvent("hello", e)).toBe("hello world");
  });

  it("delete removes range via splice", () => {
    const e = ev({ kind: "delete", from: 1, to: 4, deleted: "ell", inserted: "" });
    expect(applyEvent("hello", e)).toBe("ho");
  });

  it("delete of empty range is a no-op", () => {
    const e = ev({ kind: "delete", from: 2, to: 2, deleted: "" });
    expect(applyEvent("abcd", e)).toBe("abcd");
  });

  it("paste inserts multi-char content", () => {
    const e = ev({ kind: "paste", from: 2, to: 2, inserted: "XY" });
    expect(applyEvent("abcd", e)).toBe("abXYcd");
  });

  it("select is a no-op", () => {
    const e = ev({ kind: "select", from: 3, to: 9 });
    expect(applyEvent("unchanged", e)).toBe("unchanged");
  });

  it("composition splices inserted text like insert", () => {
    const e = ev({ kind: "composition", from: 0, to: 0, inserted: "にほん" });
    expect(applyEvent("", e)).toBe("にほん");
  });

  it("composition replacing a range splices like replace", () => {
    const e = ev({ kind: "composition", from: 0, to: 2, inserted: "k", deleted: "ka" });
    expect(applyEvent("ka", e)).toBe("k");
  });
});

describe("appendReversal + reduceTrace", () => {
  it("reversal restores prior text", () => {
    const insert = ev({ id: "ins1", seq: 1, kind: "insert", from: 0, to: 0, inserted: "hello" });
    const reversal = appendReversal([insert], "ins1");
    expect(reversal.reversalOf).toBe("ins1");
    expect(reversal.origin).toBe("undo");
    expect(reversal.kind).toBe("reversal");
    expect(reversal.inserted).toBe("");
    expect(reversal.deleted).toBe("hello");
    expect(reversal.seq).toBe(2);
    expect(reduceTrace([insert, reversal])).toBe("");
  });

  it("reversal of a delete restores removed text", () => {
    const del = ev({ id: "del1", seq: 1, kind: "delete", from: 0, to: 5, deleted: "hello" });
    const reversal = appendReversal([del], "del1");
    expect(reversal.inserted).toBe("hello");
    expect(reversal.deleted).toBe("");
    expect(reduceTrace([del, reversal])).toBe("hello");
  });

  it("throughSeq stops early", () => {
    const a = ev({ seq: 1, kind: "insert", from: 0, to: 0, inserted: "a" });
    const b = ev({ seq: 2, kind: "insert", from: 1, to: 1, inserted: "b" });
    const c = ev({ seq: 3, kind: "insert", from: 2, to: 2, inserted: "c" });
    expect(reduceTrace([c, a, b])).toBe("abc");
    expect(reduceTrace([c, a, b], 2)).toBe("ab");
    expect(reduceTrace([c, a, b], 1)).toBe("a");
  });

  it("reduceTrace keeps text from a composition insert", () => {
    const comp = ev({ seq: 1, kind: "composition", from: 0, to: 0, inserted: "こんにちは" });
    expect(reduceTrace([comp])).toBe("こんにちは");
  });
});
