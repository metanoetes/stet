import { describe, it, expect } from "vitest";
import type { TraceEvent } from "./trace.ts";
import { reduceTrace } from "./trace.ts";
import { stetProposal, type Proposal } from "./proposal.ts";

function ev(partial: Partial<TraceEvent>): TraceEvent {
  return {
    id: partial.id ?? `e${partial.seq ?? 0}`,
    seq: partial.seq ?? 0,
    t: partial.t ?? 1000,
    origin: partial.origin ?? "human",
    kind: partial.kind ?? "insert",
    from: partial.from ?? 0,
    to: partial.to ?? 0,
    inserted: partial.inserted ?? "",
    deleted: partial.deleted ?? "",
    selection: partial.selection ?? { anchor: 0, head: 0 },
  };
}

describe("stetProposal", () => {
  it("stets on matching baseSeq as one model replace of the whole manuscript", () => {
    const events: TraceEvent[] = [ev({ seq: 1, kind: "insert", inserted: "hello" })];
    const proposal: Proposal = {
      id: "p1",
      baseSeq: 1,
      text: "rewritten by model",
      modelLabel: "test-model",
    };
    const accepted = stetProposal(events, proposal, 2);
    expect(accepted).not.toBeNull();
    expect(accepted!.origin).toBe("model");
    expect(accepted!.kind === "replace" || accepted!.kind === "insert").toBe(true);
    expect(reduceTrace([...events, accepted!])).toBe("rewritten by model");
    expect(accepted!.inserted).toBe("rewritten by model");
    expect(accepted!.deleted).toBe("hello");
    expect(accepted!.from).toBe(0);
    expect(accepted!.seq).toBe(2);
    expect(events.length).toBe(1);
  });

  it("refuses a stale baseSeq without mutating events", () => {
    const events: TraceEvent[] = [
      ev({ seq: 1, kind: "insert", inserted: "a" }),
      ev({ seq: 2, kind: "insert", from: 1, inserted: "b" }),
    ];
    const before = reduceTrace(events);
    const proposal: Proposal = { id: "p2", baseSeq: 1, text: "x", modelLabel: "m" };
    expect(stetProposal(events, proposal, 3)).toBeNull();
    expect(events.length).toBe(2);
    expect(events.map((e) => e.seq)).toEqual([1, 2]);
    expect(reduceTrace(events)).toBe(before);
  });

  it("discard does nothing: not calling stetProposal leaves everything unchanged", () => {
    const events: TraceEvent[] = [ev({ seq: 1, kind: "insert", inserted: "kept" })];
    const snapshot = reduceTrace(events);
    // Discard is not an event; nothing is called.
    expect(reduceTrace(events)).toBe(snapshot);
    expect(events.length).toBe(1);
  });

  it("stets an empty manuscript", () => {
    const events: TraceEvent[] = [ev({ seq: 1, origin: "system", kind: "select" })];
    const proposal: Proposal = { id: "p3", baseSeq: 1, text: "first words", modelLabel: "m" };
    const accepted = stetProposal(events, proposal, 2);
    expect(accepted).not.toBeNull();
    expect(reduceTrace([...events, accepted!])).toBe("first words");
  });
});
