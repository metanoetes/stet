import { describe, it, expect } from "vitest";
import type { TraceEvent } from "./trace.ts";
import { compileContext, DEFAULT_MAX_CHARS } from "./compile.ts";

function ev(partial: Partial<TraceEvent>): TraceEvent {
  return {
    id: partial.id ?? "e" + Math.random().toString(36).slice(2),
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

describe("compileContext", () => {
  it("empty trace: zero counts, headings present, empty origins", () => {
    const c = compileContext([]);
    expect(c.eventCount).toBe(0);
    expect(c.omitted).toBe(0);
    expect(typeof c.text).toBe("string");
    expect(c.text).toContain("## Manuscript");
    expect(c.text).toContain("## Process");
    expect(Object.keys(c.origins).filter((k) => c.origins[k] > 0)).toHaveLength(0);
  });

  it("a human insert lands in the manuscript and origin counts", () => {
    const e = ev({ seq: 1, origin: "human", kind: "insert", from: 0, to: 0, inserted: "zebrafish parade" });
    const c = compileContext([e]);
    expect(c.text).toContain("zebrafish parade");
    expect(c.origins.human ?? 0).toBeGreaterThanOrEqual(1);
  });

  it("a paste stays paste, not a fake keystroke history", () => {
    const pasted = "clipboard payload here";
    const e = ev({ seq: 1, origin: "human", kind: "paste", from: 0, to: 0, inserted: pasted });
    const c = compileContext([e]);
    expect(c.text.toLowerCase()).toContain("paste");
    expect(c.text).toContain(pasted);
    // The pasted string appears as itself in the process digest.
    expect(c.text).toContain(`paste [human]: ${pasted}`);
  });

  it("a long digest reports omitted honestly", () => {
    const events: TraceEvent[] = [];
    for (let i = 0; i < 30; i++) {
      events.push(
        ev({
          seq: i + 1,
          origin: "human",
          kind: "insert",
          from: i * 40,
          to: i * 40,
          inserted: `u${i.toString().padStart(2, "0")}abcdefghijabcdefghijabcdefghija`,
        })
      );
    }
    const c = compileContext(events, { maxChars: 80 });
    expect(c.omitted).toBeGreaterThan(0);
    expect(c.text).toContain("omitted");
    expect(DEFAULT_MAX_CHARS).toBe(4000);
  });

  it("overflow of the newest line omits all older, shorter candidates too", () => {
    // Older, shorter inserts that would individually fit the budget.
    const events: TraceEvent[] = [];
    for (let i = 0; i < 5; i++) {
      events.push(ev({ seq: i + 1, origin: "human", kind: "insert", from: 0, to: 0, inserted: `old${i}` }));
    }
    // Newest insert is far too long for maxChars 80.
    events.push(
      ev({
        seq: 6,
        origin: "human",
        kind: "insert",
        from: 0,
        to: 0,
        inserted: "x".repeat(120),
      })
    );
    const c = compileContext(events, { maxChars: 80 });
    // The Process section does not contain the overflowing digest line.
    const process = c.text.split("## Process")[1] ?? "";
    expect(process).not.toContain(`insert [human]: ${"x".repeat(120)}`);
    // Older shorter digest lines are absent from Process too.
    for (let i = 0; i < 5; i++) {
      expect(process).not.toContain(`insert [human]: old${i}`);
    }
    // Every candidate was omitted: 5 old + 1 overflowing.
    expect(c.omitted).toBe(6);
    expect(c.text).toContain("omitted 6");
    // The Manuscript section may legitimately contain the reconstructed document.
    expect(c.text).toContain("## Manuscript");
  });

  it("origin counts include human and system", () => {
    const s = ev({ seq: 1, origin: "system", kind: "select", from: 0, to: 0 });
    const h = ev({ seq: 2, origin: "human", kind: "insert", from: 0, to: 0, inserted: "x" });
    const c = compileContext([s, h]);
    expect(c.origins.human ?? 0).toBeGreaterThanOrEqual(1);
    expect(c.origins.system ?? 0).toBeGreaterThanOrEqual(1);
  });

  it("selects do not dominate the digest and no JSONL dump", () => {
    const events: TraceEvent[] = [];
    for (let i = 0; i < 20; i++) {
      events.push(ev({ seq: i + 1, origin: "system", kind: "select", from: 0, to: 0, selection: { anchor: i, head: i } }));
    }
    events.push(ev({ seq: 21, origin: "human", kind: "insert", from: 0, to: 0, inserted: "distinctive survivor" }));
    const c = compileContext(events);
    expect(c.text).toContain("distinctive survivor");
    expect(c.text).not.toContain('"kind"');
    expect(c.text).not.toContain('"seq"');
    expect(c.eventCount).toBe(21);
  });
});
