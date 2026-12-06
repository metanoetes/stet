// S3 spike: every premise PROPOSAL §3/§4 marked [mem] or [src]-but-unrun becomes a test that fails loudly.
// Numbering follows the S3 brief (§5). Test 7 (vendored binding) lives in cmBinding.test.ts.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { agentMarkId, aiSpans, markAi } from "../core/attribution/marks";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import { initDoc, mintNodeId } from "../core/schema/doc";
import type { NodeId } from "../core/schema/doc";
import { ensureReady } from "./init";
import { AGENT, DOC_ID, HUMAN_A, HUMAN_B, docWith, exchange, fork } from "./testkit";

const IS = A.ImmutableString;

beforeAll(ensureReady);

describe("1. `author` accepts a 64-hex pubkey (premise for the whole attribution design)", () => {
  it("init({author}) -> getAuthor returns the exact 64-hex string", () => {
    const d = A.init<{ n?: number }>({ author: HUMAN_A });
    expect(A.getAuthor(d)).toBe(HUMAN_A);
  });

  it("the author is stamped on the change metadata and survives save/load", () => {
    let d = initDoc(DOC_ID, { author: HUMAN_A });
    d = A.change(d, (x) => A.splice(x, ["body"], 0, 0, "hello"));
    const metas = A.getChangesMetaSince(d, []);
    expect(metas.length).toBe(2);
    expect(metas.map((m) => m.author)).toEqual([HUMAN_A, HUMAN_A]);

    // load() takes its own author option; the *history's* authors must come from the bytes, not the loader.
    const loaded = A.load<typeof d>(A.save(d), { author: HUMAN_B });
    expect(A.getChangesMetaSince(loaded, []).map((m) => m.author)).toEqual([HUMAN_A, HUMAN_A]);
    expect(A.getAuthors(loaded)).toEqual([HUMAN_A]);
  });

  it("Automerge LOWERCASES the author hex: an upper-case pubkey is stored and returned lower-case", () => {
    const upper = HUMAN_A.toUpperCase();
    expect(upper).not.toBe(HUMAN_A);
    const d = A.change(A.init<{ n?: number }>({ author: upper }), (x) => void (x.n = 1));
    expect(A.getChangesMetaSince(d, [])[0]?.author).toBe(HUMAN_A);
  });

  it("records what else the field accepts (shape report; none of these may crash the suite)", () => {
    const shapes: Record<string, string> = {
      upper64: HUMAN_A.toUpperCase(),
      hex66: HUMAN_A + "ab",
      hex2: "ab",
      odd3: "abc",
      empty: "",
      npub: "npub1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
      unicode: "héllo✓",
    };
    const out: Record<string, string> = {};
    for (const [k, v] of Object.entries(shapes)) {
      try {
        let d = A.init<{ n?: number }>({ author: v });
        d = A.change(d, (x) => {
          x.n = 1;
        });
        out[k] = `accepted; changeAuthor=${JSON.stringify(A.getChangesMetaSince(d, [])[0]?.author)}`;
      } catch (e) {
        out[k] = `rejected: ${(e as Error).message}`;
      }
    }
    // Printed so the verdict in docs/PHASE1-NOTES.md quotes real output.
    console.log("AUTHOR-SHAPES " + JSON.stringify(out));
    expect(Object.keys(out).length).toBe(Object.keys(shapes).length);
  });

  it("is not signed: two replicas can claim the same author (stamp-only, decision #7)", () => {
    const x = A.change(A.init<{ n?: number }>({ author: HUMAN_A }), (d) => void (d.n = 1));
    const y = A.change(A.init<{ n?: number }>({ author: HUMAN_A }), (d) => void (d.n = 2));
    expect(A.getActorId(x)).not.toBe(A.getActorId(y));
    expect(A.getChangesMetaSince(y, [])[0]?.author).toBe(HUMAN_A);
  });
});

describe("2. getCursor inside change() survives a concurrent peer", () => {
  const TEXT = "alpha beta gamma\n\ndelta epsilon";
  const WITNESS = TEXT.indexOf("beta"); // 6
  const ID = "n_aaaaaaaaaaaa" as NodeId;

  /** A mints the cursor INSIDE its change; B edits concurrently; both merge. */
  function scenario(bEdit: (d: A.Doc<ReturnType<typeof docWith>>) => void, move?: "before" | "after") {
    const base = docWith(TEXT);
    const a0 = fork(base, HUMAN_A);
    const b0 = fork(base, HUMAN_B);
    let cursor = "";
    const a1 = A.change(a0, (d) => {
      cursor = A.getCursor(d, ["body"], WITNESS, move);
      d.anchors[ID] = { at: new IS(cursor), born: new IS("init") };
    });
    const b1 = A.change(b0, bEdit as never);
    const [aM, bM] = exchange(a1, b1);
    expect(aM.body).toBe(bM.body);
    const posA = A.getCursorPosition(aM, ["body"], cursor);
    const posB = A.getCursorPosition(bM, ["body"], cursor);
    expect(posA).toBe(posB);
    return { cursor, merged: aM, pos: posA, stored: aM.anchors[ID]?.at.toString() };
  }

  it("the cursor string is stored as the anchor's `at`, in the same change that minted it", () => {
    const r = scenario(() => {});
    expect(r.stored).toBe(r.cursor);
    expect(r.merged.body[r.pos]).toBe("b");
  });

  it("B inserts BEFORE the witness: still resolves to the same 'b'", () => {
    const r = scenario((d) => A.splice(d, ["body"], 0, 0, "XX "));
    expect(r.pos).toBe(WITNESS + 3);
    expect(r.merged.body[r.pos]).toBe("b");
  });

  it("B inserts AFTER the witness: still resolves to the same 'b'", () => {
    const r = scenario((d) => A.splice(d, ["body"], TEXT.length, 0, " tail"));
    expect(r.pos).toBe(WITNESS);
    expect(r.merged.body[r.pos]).toBe("b");
  });

  it("B deletes a range AROUND (not containing) the witness: same 'b'", () => {
    // delete "alpha " [0,6) and " gamma" [10,16)
    const r = scenario((d) => {
      A.splice(d, ["body"], 10, 6);
      A.splice(d, ["body"], 0, 6);
    });
    expect(r.merged.body.startsWith("beta")).toBe(true);
    expect(r.pos).toBe(0);
    expect(r.merged.body[r.pos]).toBe("b");
  });

  it("B deletes ACROSS the witness: identity is lost; the cursor collapses to the deletion point", () => {
    // delete [2,12) = "pha beta g". The 'b' is gone. This is why deleted-vs-merged is decided at edit time (PROPOSAL §3).
    const after = scenario((d) => A.splice(d, ["body"], 2, 10), "after");
    expect(after.merged.body).toBe("alamma\n\ndelta epsilon");
    expect(after.pos).toBe(2);
    expect(after.merged.body[after.pos]).not.toBe("b");

    const before = scenario((d) => A.splice(d, ["body"], 2, 10), "before");
    // Not asserting a theory: record the observed value so the notes quote it.
    console.log(`CURSOR-DELETED move=after pos=${after.pos} move=before pos=${before.pos}`);
    expect(before.pos).toBeGreaterThanOrEqual(0);
    expect(before.pos).toBeLessThanOrEqual(2);
  });

  it("an anchor map entry minted by two peers under distinct ids never conflicts", () => {
    const base = docWith(TEXT);
    const a = A.change(fork(base, HUMAN_A), (d) => {
      d.anchors[mintNodeId()] = { at: new IS(A.getCursor(d, ["body"], 0)), born: new IS("split") };
    });
    const b = A.change(fork(base, HUMAN_B), (d) => {
      d.anchors[mintNodeId()] = { at: new IS(A.getCursor(d, ["body"], 3)), born: new IS("split") };
    });
    const [m] = exchange(a, b);
    expect(Object.keys(m.anchors).length).toBe(2);
  });
});

describe("3. the `ai` mark survives a merge", () => {
  const TEXT = "0123456789ABCDEFGHIJ0123456789"; // mark [10,20) = "ABCDEFGHIJ"
  const PROPOSAL = "p_aaaaaaaaaaaa";

  function marked() {
    const base = docWith(TEXT);
    return A.change(fork(base, HUMAN_A), (d) => markAi(d, 10, 20, PROPOSAL));
  }

  it("a mark with expand:'none' exists on exactly [10,20) and carries the opaque proposal id", () => {
    expect(aiSpans(marked())).toEqual([{ start: 10, end: 20, proposal: PROPOSAL }]);
  });

  it("B inserts inside and outside the range; after merge the mark covers original + inside insert only", () => {
    const a = marked();
    // B forks from A's marked state, then inserts: "<<" at 15 (inside), "--" at 0 (before), "++" at the end (after).
    const b = A.change(fork(a, HUMAN_B), (d) => {
      A.splice(d, ["body"], TEXT.length, 0, "++");
      A.splice(d, ["body"], 15, 0, "<<");
      A.splice(d, ["body"], 0, 0, "--");
    });
    const [m] = exchange(a, b);
    expect(m.body).toBe("--0123456789ABCDE<<FGHIJ0123456789++");
    const spans = aiSpans(m);
    console.log("MARK-SPANS " + JSON.stringify(spans) + " body=" + JSON.stringify(m.body));
    expect(spans).toEqual([{ start: 12, end: 24, proposal: PROPOSAL }]);
    expect(m.body.slice(12, 24)).toBe("ABCDE<<FGHIJ");
  });

  it("CONCURRENT: A marks while B inserts inside the not-yet-marked range; the mark still covers the insert", () => {
    const base = docWith(TEXT);
    const a = A.change(fork(base, HUMAN_A), (d) => markAi(d, 10, 20, PROPOSAL));
    const b = A.change(fork(base, HUMAN_B), (d) => A.splice(d, ["body"], 15, 0, "<<"));
    const [aM, bM] = exchange(a, b);
    expect(aiSpans(aM)).toEqual(aiSpans(bM));
    console.log("MARK-SPANS-CONCURRENT " + JSON.stringify(aiSpans(aM)));
    const [s] = aiSpans(aM);
    expect(s).toBeDefined();
    expect(aM.body.slice(s!.start, s!.end)).toBe("ABCDE<<FGHIJ");
  });

  it("insertion exactly at the two edges does NOT extend the mark (expand:'none')", () => {
    const a = marked();
    const b = A.change(fork(a, HUMAN_B), (d) => {
      A.splice(d, ["body"], 20, 0, "R"); // right edge
      A.splice(d, ["body"], 10, 0, "L"); // left edge
    });
    const [m] = exchange(a, b);
    const [s] = aiSpans(m);
    expect(m.body.slice(s!.start, s!.end)).toBe("ABCDEFGHIJ");
  });

  it("an object-valued mark (PROPOSAL's {proposal, modified}) is not representable: values are scalars", () => {
    const d = fork(docWith(TEXT), HUMAN_A);
    let err = "";
    let seen: unknown = null;
    try {
      const out = A.change(d, (x) => {
        // The 3.5.0 .d.ts types MarkValue as a scalar; force it through to see what the runtime does.
        A.mark(x, ["body"], { start: 0, end: 3, expand: "none" }, "ai", { proposal: "p", modified: false } as never);
      });
      seen = A.marks(out, ["body"]);
    } catch (e) {
      err = (e as Error).message;
    }
    console.log("MARK-OBJECT-VALUE " + JSON.stringify({ err, seen }));
    // PINNED AFTER OBSERVATION (see notes): whichever way the runtime goes, an object value is not a supported shape.
    expect(err).not.toBe("");
  });

  it("agentMarkId() mints an opaque, non-pubkey id", () => {
    const id = agentMarkId();
    expect(id).toMatch(/^p_[a-z2-7]{12}$/);
    expect(agentMarkId()).not.toBe(id);
  });
});

describe("4. save/load round-trip", () => {
  it("preserves body, anchors, marks and the author history", () => {
    const nid = mintNodeId();
    let d = docWith("one two three four five six", HUMAN_A);
    d = A.change(d, (x) => {
      x.anchors[nid] = { at: new IS(A.getCursor(x, ["body"], 4)), born: new IS("init") };
      markAi(x, 8, 13, "p_bbbbbbbbbbbb");
    });
    const b = A.change(fork(d, HUMAN_B), (x) => A.splice(x, ["body"], 0, 0, ">> "));
    const [m] = exchange(d, b);

    const loaded = A.load<typeof m>(A.save(m));
    expect(loaded.body).toBe(m.body);
    expect(loaded.schema.toString()).toBe("stet/1");
    expect(loaded.anchors[nid]?.at.toString()).toBe(m.anchors[nid]?.at.toString());
    expect(aiSpans(loaded)).toEqual(aiSpans(m));
    expect(A.equals(loaded, m)).toBe(true);
    expect(A.getHeads(loaded)).toEqual(A.getHeads(m));

    const authors = (x: typeof m) => A.getChangesMetaSince(x, []).map((c) => `${c.hash}:${c.author}`);
    expect(authors(loaded)).toEqual(authors(m));
    expect(A.getAuthors(loaded).sort()).toEqual([HUMAN_A, HUMAN_B].sort());
  });

  it("cursors stay valid after a save/load (the anchor `at` is durable)", () => {
    let d = docWith("alpha beta gamma");
    let cursor = "";
    d = A.change(d, (x) => void (cursor = A.getCursor(x, ["body"], 6)));
    const loaded = A.load<typeof d>(A.save(d));
    expect(loaded.body[A.getCursorPosition(loaded, ["body"], cursor)]).toBe("b");
  });
});

describe("5. two peers converge", () => {
  it("A and B edit different paragraphs concurrently: equal docs, expected body", () => {
    const base = docWith("para one\n\npara two\n\npara three");
    const a = A.change(fork(base, HUMAN_A), (d) => A.splice(d, ["body"], 5, 3, "ONE")); // "one" -> "ONE"
    const b = A.change(fork(base, HUMAN_B), (d) => {
      const i = base.body.indexOf("three");
      A.splice(d, ["body"], i, 5, "3");
    });
    const [aM, bM] = exchange(a, b);
    expect(A.equals(aM, bM)).toBe(true);
    expect(A.getHeads(aM).sort()).toEqual(A.getHeads(bM).sort());
    expect(aM.body).toBe("para ONE\n\npara two\n\npara 3");
    expect(bM.body).toBe(aM.body);
  });
});

describe("6. assertNoAgentAuthors bites", () => {
  const HUMANS = [HUMAN_A, HUMAN_B];

  it("passes on a history with only human authors (including a merged second human)", () => {
    const a = docWith("hello", HUMAN_A);
    const b = A.change(fork(a, HUMAN_B), (d) => A.splice(d, ["body"], 5, 0, " world"));
    const [m] = exchange(a, b);
    expect(() => assertNoAgentAuthors(m, HUMANS)).not.toThrow();
  });

  it("throws, naming the change hash and the author, when a non-human key authored a change", () => {
    const a = docWith("hello", HUMAN_A);
    const agent = A.change(fork(a, AGENT), (d) => A.splice(d, ["body"], 5, 0, " from the agent"));
    const [m] = exchange(a, agent);
    const hash = A.getHeads(agent)[0]!;
    let msg = "";
    try {
      assertNoAgentAuthors(m, HUMANS);
    } catch (e) {
      msg = (e as Error).message;
    }
    expect(msg).toContain(AGENT);
    expect(msg).toContain(hash);
  });

  it("throws on a change with NO author (fail closed: unauthored is not human)", () => {
    const anon = A.change(A.init<{ n?: number }>(), (d) => void (d.n = 1));
    expect(() => assertNoAgentAuthors(anon, HUMANS)).toThrow(/no author/i);
  });

  it("matches hex case-insensitively on the allowed side, and exactly otherwise", () => {
    expect(() => assertNoAgentAuthors(docWith("x", HUMAN_A), [HUMAN_A.toUpperCase()])).not.toThrow();
    expect(() => assertNoAgentAuthors(docWith("x", HUMAN_A.slice(0, 63) + "0"), HUMANS)).toThrow();
  });

  it("an empty allowed set rejects everything (no vacuous pass)", () => {
    expect(() => assertNoAgentAuthors(docWith("x"), [])).toThrow();
  });
});

describe("schema: LWW scalars, not text", () => {
  it("two peers setting anchors[x].born concurrently resolve to ONE winner, not a concatenation", () => {
    const nid = mintNodeId();
    const base = A.change(docWith("hello world"), (d) => {
      d.anchors[nid] = { at: new IS(A.getCursor(d, ["body"], 0)), born: new IS("init") };
    });
    const a = A.change(fork(base, HUMAN_A), (d) => void (d.anchors[nid]!.born = new IS("split")));
    const b = A.change(fork(base, HUMAN_B), (d) => void (d.anchors[nid]!.born = new IS("paste")));
    const [aM, bM] = exchange(a, b);
    const winner = aM.anchors[nid]!.born.toString();
    expect(["split", "paste"]).toContain(winner);
    expect(bM.anchors[nid]!.born.toString()).toBe(winner);
    expect(A.getConflicts(aM.anchors[nid]!, "born")).toBeDefined();
  });

  it("initDoc is exactly one change and mints a stet/1 doc", () => {
    const d = initDoc(DOC_ID, { author: HUMAN_A });
    expect(A.getChangesMetaSince(d, []).length).toBe(1);
    expect(d.schema.toString()).toBe("stet/1");
    expect(d.doc_id.toString()).toBe(DOC_ID);
    expect(d.body).toBe("");
    expect(d.anchors).toEqual({});
  });

  it("mintNodeId: n_ + 12 lowercase base32 chars, unique", () => {
    const ids = new Set(Array.from({ length: 500 }, () => mintNodeId()));
    expect(ids.size).toBe(500);
    for (const id of ids) expect(id).toMatch(/^n_[a-z2-7]{12}$/);
  });
});
