import { describe, it, expect } from "vitest";
import type { TraceEvent } from "./trace.ts";
import { reduceTrace } from "./trace.ts";
import { myVoice, writerPrompts } from "./voice.ts";

function ev(partial: Partial<TraceEvent>): TraceEvent {
  return {
    id: partial.id ?? `e${partial.seq ?? 0}`,
    seq: partial.seq ?? 1,
    t: partial.t ?? 0,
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

describe("myVoice", () => {
  it("human insert then model replace -> the human text", () => {
    const events = [
      ev({ seq: 1, kind: "insert", from: 0, to: 0, inserted: "hello" }),
      ev({
        seq: 2,
        origin: "model",
        kind: "replace",
        from: 0,
        to: 5,
        inserted: "world",
        deleted: "hello",
      }),
    ];
    expect(myVoice(events)).toBe("hello");
    expect(reduceTrace(events)).toBe("world");
  });

  it("no model events -> equals reduceTrace", () => {
    const events = [
      ev({ seq: 1, kind: "insert", from: 0, to: 0, inserted: "abc" }),
      ev({ seq: 2, origin: "system", kind: "select", selection: { anchor: 1, head: 2 } }),
    ];
    expect(myVoice(events)).toBe(reduceTrace(events));
    expect(myVoice(events)).toBe("abc");
  });

  it("empty input -> empty string", () => {
    expect(myVoice([])).toBe("");
  });

  it("import/system/undo events still apply", () => {
    const events = [
      ev({ seq: 1, origin: "import", kind: "insert", from: 0, to: 0, inserted: "x" }),
      ev({ seq: 2, kind: "insert", from: 1, to: 1, inserted: "y" }),
    ];
    expect(myVoice(events)).toBe("xy");
    const withSelect = [
      ...events,
      ev({ seq: 3, origin: "system", kind: "select" }),
    ];
    expect(myVoice(withSelect)).toBe("xy");
  });

  it("does not mutate the input events array", () => {
    const events = [
      ev({ seq: 1, kind: "insert", from: 0, to: 0, inserted: "a" }),
      ev({
        seq: 2,
        origin: "model",
        kind: "replace",
        from: 0,
        to: 1,
        inserted: "b",
        deleted: "a",
      }),
    ];
    const copy = [...events];
    myVoice(events);
    expect(events).toEqual(copy);
    expect(events.length).toBe(2);
  });
});

describe("writerPrompts", () => {
  it("does not include proposal text", () => {
    expect(writerPrompts(["tighten this"])).toEqual(["tighten this"]);
    expect(writerPrompts(["tighten this"])).not.toContain("rewritten by model");
  });

  it("keeps order", () => {
    expect(writerPrompts(["tighten this", "shorter"])).toEqual([
      "tighten this",
      "shorter",
    ]);
  });

  it("drops empty and whitespace-only entries", () => {
    expect(writerPrompts(["  ", "hello", ""])).toEqual(["hello"]);
  });

  it("does not mutate the input array", () => {
    const prompts = ["a", "", "b"];
    const copy = [...prompts];
    writerPrompts(prompts);
    expect(prompts).toEqual(copy);
  });
});
