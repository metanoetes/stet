import { describe, it, expect } from "vitest";
import { EditorState } from "@codemirror/state";
import { transactionToEvent } from "./editor.ts";
import { reduceTrace } from "./trace.ts";

describe("transactionToEvent", () => {
  it("insert at 0", () => {
    const tr = EditorState.create({ doc: "" }).update({
      changes: { from: 0, to: 0, insert: "hello" },
    });
    const ev = transactionToEvent(tr, "", 2);
    expect(ev).not.toBeNull();
    expect(ev!.kind).toBe("insert");
    expect(ev!.from).toBe(0);
    expect(ev!.to).toBe(0);
    expect(ev!.inserted).toBe("hello");
    expect(ev!.deleted).toBe("");
  });

  it("delete a range", () => {
    const tr = EditorState.create({ doc: "hello world" }).update({
      changes: { from: 5, to: 11 },
    });
    const ev = transactionToEvent(tr, "hello world", 2);
    expect(ev!.kind).toBe("delete");
    expect(ev!.from).toBe(5);
    expect(ev!.to).toBe(11);
    expect(ev!.deleted).toBe(" world");
    expect(ev!.inserted).toBe("");
  });

  it("replace a range", () => {
    const tr = EditorState.create({ doc: "hello world" }).update({
      changes: { from: 0, to: 5, insert: "goodbye" },
    });
    const ev = transactionToEvent(tr, "hello world", 2);
    expect(ev!.kind).toBe("replace");
    expect(ev!.from).toBe(0);
    expect(ev!.to).toBe(5);
    expect(ev!.deleted).toBe("hello");
    expect(ev!.inserted).toBe("goodbye");
  });

  it("folds multi-change transactions to one event over the outermost range", () => {
    const tr = EditorState.create({ doc: "abcdef" }).update({
      changes: [
        { from: 0, to: 1, insert: "X" },
        { from: 5, to: 6, insert: "Y" },
      ],
    });
    const ev = transactionToEvent(tr, "abcdef", 2);
    expect(ev!.from).toBe(0);
    expect(ev!.to).toBe(6);
    expect(ev!.deleted).toBe("abcdef");
    expect(ev!.inserted).toBe("XbcdeY");
  });

  it("seq is the caller-supplied number", () => {
    const tr = EditorState.create({ doc: "" }).update({
      changes: { from: 0, insert: "a" },
    });
    const ev = transactionToEvent(tr, "", 2);
    expect(ev!.seq).toBe(2);
  });

  it("two independent seq counters do not share state", () => {
    let aSeq = 2;
    let bSeq = 100;
    const a1 = EditorState.create({ doc: "" }).update({
      changes: { from: 0, insert: "a" },
    });
    const a2 = EditorState.create({ doc: "a" }).update({
      changes: { from: 1, insert: "b" },
    });
    const b1 = EditorState.create({ doc: "" }).update({
      changes: { from: 0, insert: "z" },
    });
    const evA1 = transactionToEvent(a1, "", aSeq++);
    const evA2 = transactionToEvent(a2, "a", aSeq++);
    const evB1 = transactionToEvent(b1, "", bSeq++);
    expect(evA1!.seq).toBe(2);
    expect(evA2!.seq).toBe(3);
    expect(evB1!.seq).toBe(100);
  });

  it("userEvent input.type.compose yields kind composition with typed text", () => {
    const tr = EditorState.create({ doc: "" }).update({
      changes: { from: 0, to: 0, insert: "にほん" },
      userEvent: "input.type.compose",
    });
    const ev = transactionToEvent(tr, "", 2);
    expect(ev).not.toBeNull();
    expect(ev!.kind).toBe("composition");
    expect(ev!.inserted).toBe("にほん");
    expect(reduceTrace([ev!])).toBe("にほん");
  });
});
