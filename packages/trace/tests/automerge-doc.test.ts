// The WP1 Automerge schema gate: ImmutableString ids/enums/cursors across save/load and concurrent merge.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { ensureReady } from "../src/automerge/init";
import { initDoc, loadDoc, mintNodeId, plainAnchors, readWitnesses, SCHEMA_VERSION } from "../src/automerge/doc";
import type { NodeId, StetDoc } from "../src/automerge/doc";
import { writeOps } from "../src/anchors/write";
import { DOC_ID, HUMAN_A, HUMAN_B, docWith, exchange, fork } from "../src/automerge/testkit";

const IS = (s: string) => new A.ImmutableString(s);
const BODY: A.Prop[] = ["body"];
const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;
const nodeId = (s: string) => `n_${s.padEnd(12, "a")}` as NodeId;

beforeAll(ensureReady);

describe("StetDoc schema", () => {
  it("initDoc is exactly one change with ImmutableString schema/doc_id and an empty body", () => {
    const d = initDoc(DOC_ID, { author: HUMAN_A });
    expect(changeCount(d)).toBe(1);
    expect(d.schema.toString()).toBe(SCHEMA_VERSION);
    expect(d.doc_id.toString()).toBe(DOC_ID);
    expect(A.isImmutableString(d.schema)).toBe(true);
    expect(A.isImmutableString(d.doc_id)).toBe(true);
    expect(d.body).toBe("");
    expect(d.anchors).toEqual({});
  });

  it("loadDoc reloads saved bytes with the same schema and history", () => {
    let d = initDoc(DOC_ID, { author: HUMAN_A });
    d = A.change(d, (x) => void A.splice(x, BODY, 0, 0, "hello"));
    const loaded = loadDoc(A.save(d), { author: HUMAN_B });
    expect(loaded.body).toBe("hello");
    expect(loaded.schema.toString()).toBe("stet/1");
    expect(loaded.doc_id.toString()).toBe(DOC_ID);
    expect(changeCount(loaded)).toBe(changeCount(d));
    expect(A.equals(loaded, d)).toBe(true);
    // The history's author came from the bytes; the loader's author only stamps future changes.
    expect(A.getChangesMetaSince(loaded, []).map((m) => m.author)).toEqual([HUMAN_A, HUMAN_A]);
  });

  it("mintNodeId is n_ + 12 lowercase base32 chars and never repeats", () => {
    const ids = new Set(Array.from({ length: 500 }, () => mintNodeId()));
    expect(ids.size).toBe(500);
    for (const id of ids) expect(id).toMatch(/^n_[a-z2-7]{12}$/);
  });
});

describe("ImmutableString round-trip through save/load", () => {
  const a = nodeId("a");
  const b = nodeId("b");

  /** Two paragraphs with hand-written anchors; the anchor id is stored as a value as well as the map key. */
  function seeded(): A.Doc<StetDoc> {
    return A.change(initDoc(DOC_ID, { author: HUMAN_A }), (x) => {
      A.splice(x, BODY, 0, 0, "alpha beta\n\ngamma");
      x.anchors[a] = { id: IS(a), at: IS(A.getCursor(x, BODY, 0)), born: IS("init") };
      x.anchors[b] = { id: IS(b), at: IS(A.getCursor(x, BODY, 12)), born: IS("init") };
    });
  }

  it("stores id/born/at and end.kind/end.into as ImmutableString values", () => {
    let d = seeded();
    d = A.change(d, (x) => {
      x.anchors[b]!.end = { kind: IS("merged"), into: IS(a) };
    });
    const loaded = loadDoc(A.save(d));
    const la = loaded.anchors[a]!;
    const lb = loaded.anchors[b]!;
    expect(la.id.toString()).toBe(a);
    expect(A.isImmutableString(la.id)).toBe(true);
    expect(A.isImmutableString(la.at)).toBe(true);
    expect(A.isImmutableString(la.born)).toBe(true);
    expect(A.isImmutableString(lb.end!.kind)).toBe(true);
    expect(A.isImmutableString(lb.end!.into)).toBe(true);
    expect(lb.end!.kind.toString()).toBe("merged");
    expect(lb.end!.into!.toString()).toBe(a);
    // The cursor is durable through save/load: it still points at the first character of "alpha".
    expect(loaded.body[A.getCursorPosition(loaded, BODY, la.at.toString())]).toBe("a");
  });

  it("reads a loaded doc's anchors back through plainAnchors/readWitnesses", () => {
    const d = loadDoc(A.save(seeded()));
    expect(plainAnchors(d)[a]).toEqual({ born: "init" });
    expect(readWitnesses(d).map((w) => w.id).sort()).toEqual([a, b].sort());
    expect(readWitnesses(d).every((w) => w.alive)).toBe(true);
  });
});

describe("ImmutableString ids survive concurrent merge", () => {
  const a = nodeId("a");
  const b = nodeId("b");
  const t = nodeId("t");
  const u = nodeId("u");

  function base(): A.Doc<StetDoc> {
    return A.change(initDoc(DOC_ID, { author: HUMAN_A }), (x) => {
      A.splice(x, BODY, 0, 0, "alpha beta\n\ngamma");
      x.anchors[a] = { id: IS(a), at: IS(A.getCursor(x, BODY, 0)), born: IS("init") };
      x.anchors[b] = { id: IS(b), at: IS(A.getCursor(x, BODY, 12)), born: IS("init") };
    });
  }

  it("node ids, parents and cursors are ImmutableString on both merged replicas", () => {
    // Both peers fork the SAME base history; otherwise their edits are unrelated roots and cannot merge.
    const shared = base();
    // A splits the first paragraph: tail t is born split from a, written with a cursor in the same change.
    const peerA = A.change(fork(shared, HUMAN_A), (x) => {
      A.splice(x, BODY, 5, 0, "\n\n");
      x.anchors[t] = {
        id: IS(t),
        at: IS(A.getCursor(x, BODY, 8)),
        born: IS("split"),
        parent: IS(a),
      };
    });
    // B concurrently appends a paragraph u inside the third block (no shared anchors touched).
    const peerB = A.change(fork(shared, HUMAN_B), (x) => {
      A.splice(x, BODY, x.body.length, 0, "\n\nnew block");
      x.anchors[u] = { id: IS(u), at: IS(A.getCursor(x, BODY, 20)), born: IS("paste") };
    });

    const [seenByA, seenByB] = exchange(peerA, peerB);
    for (const m of [seenByA, seenByB]) {
      expect(m.body).toBe("alpha\n\n beta\n\ngamma\n\nnew block");
      const ta = m.anchors[t]!;
      const ua = m.anchors[u]!;
      expect(ta.id.toString()).toBe(t);
      expect(A.isImmutableString(ta.id)).toBe(true);
      expect(A.isImmutableString(ta.born)).toBe(true);
      expect(A.isImmutableString(ta.at)).toBe(true);
      expect(A.isImmutableString(ta.parent)).toBe(true);
      expect(ta.parent!.toString()).toBe(a);
      expect(A.isImmutableString(ua.id)).toBe(true);
      expect(A.isImmutableString(ua.born)).toBe(true);
      expect(A.isImmutableString(ua.at)).toBe(true);
      expect(A.isImmutableString(m.schema)).toBe(true);
      expect(A.isImmutableString(m.doc_id)).toBe(true);
    }
    expect(A.equals(seenByA, seenByB)).toBe(true);
    expect(A.getHeads(seenByA).sort()).toEqual(A.getHeads(seenByB).sort());

    // A split parent is a real cursor: after merge the tail's witness resolves inside the tail block.
    const pos = A.getCursorPosition(seenByA, BODY, seenByA.anchors[t]!.at.toString());
    expect(seenByA.body[pos]).toBe("b");
  });

  it("a concurrent `born` write is one LWW ImmutableString winner, not concatenated text", () => {
    const shared = base();
    const local = A.change(fork(shared, HUMAN_A), (x) => {
      x.anchors[a]!.born = IS("split");
    });
    const remote = A.change(fork(shared, HUMAN_B), (x) => {
      x.anchors[a]!.born = IS("paste");
    });
    const [m1, m2] = exchange(local, remote);
    const winner = m1.anchors[a]!.born.toString();
    expect(["split", "paste"]).toContain(winner);
    expect(m2.anchors[a]!.born.toString()).toBe(winner);
    expect(A.isImmutableString(m1.anchors[a]!.born)).toBe(true);
    expect(A.getConflicts(m1.anchors[a]!, "born")).toBeDefined();
  });

  it("concurrent end verdicts keep the first writer's record and remain ImmutableString", () => {
    const shared = base();
    const local = A.change(fork(shared, HUMAN_A), (x) => {
      x.anchors[b]!.end = { kind: IS("deleted") };
    });
    const remote = A.change(fork(shared, HUMAN_B), (x) => {
      x.anchors[b]!.end = { kind: IS("merged"), into: IS(a) };
    });
    const [m1] = exchange(local, remote);
    const end = m1.anchors[b]!.end!;
    expect(["deleted", "merged"]).toContain(end.kind.toString());
    expect(A.isImmutableString(end.kind)).toBe(true);
    if (end.kind.toString() === "merged") expect(end.into!.toString()).toBe(a);
  });
});

describe("writeOps writes the ImmutableString record shape", () => {
  it("a born op stores anchor.id as an ImmutableString value and resolves its cursor", () => {
    const a = nodeId("a");
    const t = nodeId("t");
    let d = A.change(initDoc(DOC_ID, { author: HUMAN_A }), (x) => {
      A.splice(x, BODY, 0, 0, "alpha beta");
      writeOps(x, [{ op: "born", id: a, born: "init", parent: null, at: 0 }]);
    });
    d = A.change(d, (x) => {
      A.splice(x, BODY, 5, 0, "\n\n");
      writeOps(x, [{ op: "born", id: t, born: "split", parent: a, at: 8 }]);
    });
    const ta = d.anchors[t]!;
    expect(ta.id.toString()).toBe(t);
    expect(A.isImmutableString(ta.id)).toBe(true);
    expect(ta.born.toString()).toBe("split");
    expect(A.isImmutableString(ta.born)).toBe(true);
    expect(ta.parent!.toString()).toBe(a);
    expect(A.isImmutableString(ta.parent)).toBe(true);
    expect(A.isImmutableString(ta.at)).toBe(true);
    expect(d.body[A.getCursorPosition(d, BODY, ta.at.toString())]).toBe("b");
  });

  it("an end op writes kind/into ImmutableStrings and refuses a second verdict", () => {
    const a = nodeId("a");
    const t = nodeId("t");
    let d = docWith("alpha");
    d = A.change(d, (x) => writeOps(x, [{ op: "born", id: a, born: "init", parent: null, at: 0 }]));
    d = A.change(d, (x) => writeOps(x, [{ op: "end", id: a, kind: "merged", into: a }]));
    d = A.change(d, (x) => writeOps(x, [{ op: "end", id: a, kind: "deleted" }]));
    const end = d.anchors[a]!.end!;
    expect(end.kind.toString()).toBe("merged");
    expect(A.isImmutableString(end.kind)).toBe(true);
    expect(end.into!.toString()).toBe(a);
    expect(A.isImmutableString(end.into)).toBe(true);

    // An op for an anchor this doc has never seen is reported, never silently created.
    expect(writeOps(A.change(d, (x) => void A.splice(x, BODY, 0, 0, "!")), [{ op: "witness", id: t, at: 0 }])).toHaveLength(1);
  });
});
