import { describe, it, expect } from "vitest";
import type { TraceEvent } from "./trace.ts";
import { appendReversal } from "./trace.ts";
import { projectGhosts, DEFAULT_MIN_CHARS } from "./ghosts.ts";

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

describe("projectGhosts", () => {
  it("a long delete is a ghost with matching fields", () => {
    const e = ev({ seq: 3, t: 500, kind: "delete", from: 4, to: 20, deleted: "fourteen chars!" });
    const out = projectGhosts([e]);
    expect(out).toHaveLength(1);
    expect(out[0]).toEqual({ deleted: "fourteen chars!", from: 4, seq: 3, t: 500 });
  });

  it("a tiny delete below the default threshold is not a ghost", () => {
    const e = ev({ kind: "delete", from: 0, to: 2, deleted: "no" });
    expect(projectGhosts([e])).toHaveLength(0);
  });

  it("changing minChars re-projects the same events", () => {
    const tiny = ev({ seq: 1, kind: "delete", from: 0, to: 2, deleted: "no" });
    const long = ev({ seq: 2, kind: "delete", from: 0, to: 12, deleted: "twelve char!" });
    expect(projectGhosts([tiny, long], { minChars: 1 })).toHaveLength(2);
    expect(projectGhosts([tiny, long], { minChars: 100 })).toHaveLength(0);
  });

  it("a reversal of the long delete removes the ghost", () => {
    const del = ev({ id: "d1", seq: 1, kind: "delete", from: 0, to: 14, deleted: "fourteen chars!" });
    const rev = appendReversal([del], "d1");
    expect(projectGhosts([del, rev])).toHaveLength(0);
  });

  it("replace with long deleted text is a ghost", () => {
    const e = ev({ kind: "replace", from: 0, to: 13, inserted: "x", deleted: "old sentence!" });
    expect(projectGhosts([e])).toHaveLength(1);
    expect(projectGhosts([e])[0].deleted).toBe("old sentence!");
  });

  it("a reversal of an insert (undo) whose deleted text is long is a ghost", () => {
    const ins = ev({ id: "i1", seq: 1, kind: "insert", from: 0, to: 0, inserted: "a long inserted sentence" });
    const rev = appendReversal([ins], "i1");
    const out = projectGhosts([ins, rev]);
    expect(out).toHaveLength(1);
    expect(out[0].deleted).toBe("a long inserted sentence");
    expect(out[0].seq).toBe(rev.seq);
  });

  it("returns ghosts in seq order and does not mutate input", () => {
    const b = ev({ seq: 2, kind: "delete", from: 0, to: 14, deleted: "second ghost!" });
    const a = ev({ seq: 1, kind: "delete", from: 0, to: 14, deleted: "first ghost x" });
    const input = [b, a];
    const out = projectGhosts(input);
    expect(out.map((g) => g.seq)).toEqual([1, 2]);
    expect(input[0]).toBe(b);
    expect(DEFAULT_MIN_CHARS).toBe(12);
  });
});
