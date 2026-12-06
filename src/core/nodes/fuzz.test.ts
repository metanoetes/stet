// Pure fuzz: classifyTransition/planTransition vs resolveAnchors, with NO Automerge and NO CodeMirror.
//
// The simulation gives every character a unique id and keeps tombstones, like a CRDT: deleting marks a character dead
// without removing it; inserting at index i lands right after live character i-1 and BEFORE any tombstones that
// follow it (measured on Automerge 3.5.0: replacing "abc" with "ZZZ" resolved a cursor on 'a' to index 3, after "ZZZ").
// An anchor's witness is a character id; its resolved position is its index, or, if dead, the index of the next live
// character. After every edit, the ids the edit-time plan assigned must equal what resolveAnchors derives from the
// anchors alone, with nothing left to merge, repair or orphan. That is the property the editor-level fuzz asserts
// against the real document; this one asserts it where a failing seed is cheap to shrink.
import { describe, expect, it } from "vitest";
import { resolveAnchors } from "./resolve";
import type { Witness } from "./resolve";
import { planTransition } from "./plan";
import type { AnchorOp } from "./plan";
import { LastCutRegister } from "./lastCut";
import { splitParagraphs } from "./split";
import { apply, nid, preOf } from "./testutil";
import type { NodeId } from "../schema/doc";

function rng(seed: number) {
  let s = seed >>> 0;
  return () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 2 ** 32);
}

const COVERAGE: Record<string, number> = {};
const count = (k: string) => void (COVERAGE[k] = (COVERAGE[k] ?? 0) + 1);

interface Ch {
  ch: string;
  uid: number;
  dead: boolean;
}

class SimDoc {
  chars: Ch[] = [];
  next = 1;
  constructor(text: string) {
    this.insert(0, text);
  }
  get text() {
    return this.chars.filter((c) => !c.dead).map((c) => c.ch).join("");
  }
  /** Array index of live character `i`, or -1. */
  private live(i: number) {
    let n = -1;
    for (let k = 0; k < this.chars.length; k++) if (!this.chars[k]!.dead && ++n === i) return k;
    return -1;
  }
  insert(at: number, s: string) {
    const after = at === 0 ? -1 : this.live(at - 1);
    const add: Ch[] = []; // one entry per UTF-16 unit, like Automerge text
    for (let i = 0; i < s.length; i++) add.push({ ch: s[i]!, uid: this.next++, dead: false });
    this.chars.splice(after + 1, 0, ...add);
  }
  delete(from: number, to: number) {
    for (let i = from; i < to; i++) this.chars[this.live(from)]!.dead = true;
  }
  /** uid of live character `i`. */
  uidAt(i: number) {
    return this.chars[this.live(i)]!.uid;
  }
  /** Where a witness on `uid` resolves: its index, or if dead, the index of the next live character. */
  resolve(uid: number): { pos: number; alive: boolean } {
    let n = 0;
    for (const c of this.chars) {
      if (c.uid === uid) return { pos: n, alive: !c.dead };
      if (!c.dead) n++;
    }
    throw new Error(`unknown uid ${uid}`);
  }
}

const TOKENS = ["alpha ", "beta", " ", "x", "\n", "\n\n", "\n\n\n", "# ", "é", "𝒳", "```\n", "\n```", "- ", "gamma delta", "\t", "\r\n"];
const BLOCKS = ["Fresh.", "One\n\nTwo", "# H\n\nbody", "```\ncode\n\nmore\n```", "  indented", "a\n\n\n\nb\n\nc"];

function snap(s: string, i: number) {
  return i > 0 && i < s.length && /[\udc00-\udfff]/.test(s[i]!) && /[\ud800-\udbff]/.test(s[i - 1]!) ? i - 1 : i;
}

function run(seed: number, steps: number) {
  const r = rng(seed);
  const pick = (n: number) => Math.floor(r() * n);
  let mintN = 0;
  const mint = () => nid(`z${(mintN++).toString(36)}`);
  const initial = ["Opening paragraph here.", "Second one, a bit longer than the first.", "# Heading", "Third.\nWith a soft break."].join("\n\n");
  const sim = new SimDoc(initial);

  let pre = preOf(initial);
  const anchors = new Map<NodeId, number>(); // live anchors: id -> witness uid
  for (const p of pre.paras) anchors.set(p.id, sim.uidAt(p.witness));
  const register = new LastCutRegister();
  let lastCutText = "";

  const witnesses = (): Witness[] =>
    [...anchors].map(([id, uid]) => {
      const { pos, alive } = sim.resolve(uid);
      return { id, pos, alive };
    });

  for (let step = 0; step < steps; step++) {
    const text = sim.text;
    // one to three ascending, non-overlapping edits in pre coordinates
    const n = 1 + (r() < 0.2 ? 1 + pick(2) : 0);
    const cuts = [...new Set(Array.from({ length: n * 2 }, () => snap(text, pick(text.length + 1))))].sort((a, b) => a - b);
    const eds: { from: number; to: number; insert: string }[] = [];
    let lastEnd = -1;
    for (let k = 0; k + 1 < cuts.length || (k < cuts.length && eds.length === 0); k += 2) {
      const from = cuts[k]!;
      if (from < lastEnd) continue;
      let to = r() < 0.5 ? from : snap(text, Math.min(text.length, cuts[k + 1] ?? from + 1 + pick(12)));
      if (r() < 0.15) to = snap(text, Math.min(text.length, from + 20 + pick(60)));
      const kind = pick(10);
      const insert = kind < 5 ? TOKENS[pick(TOKENS.length)]! : kind < 7 ? "" : kind < 8 ? BLOCKS[pick(BLOCKS.length)]! : kind < 9 ? "\n\n" : TOKENS[pick(TOKENS.length)]! + TOKENS[pick(TOKENS.length)]!;
      eds.push({ from, to, insert });
      lastEnd = to;
    }
    if (eds.length === 0) eds.push({ from: 0, to: 0, insert: "x" });
    // a lone surrogate in an insert would be refused by the binding; the fuzz never makes one
    const paste = r() < 0.2;
    const cut = !paste && eds.length === 1 && eds[0]!.insert === "" && r() < 0.5;

    const { post, edits } = apply(text, eds);
    const plan = planTransition(pre, { text: post }, edits, { mint, paste, cut, register, now: step * 100 });

    // apply to the simulated CRDT (descending so earlier indexes stay valid), then apply the plan's anchor ops
    for (const e of [...eds].reverse()) {
      if (e.to > e.from) sim.delete(e.from, e.to);
      if (e.insert) sim.insert(e.from, e.insert);
    }
    expect(sim.text, `seed ${seed} step ${step}: sim text`).toBe(post);
    const apply1 = (op: AnchorOp) => {
      if (op.op === "born") anchors.set(op.id, sim.uidAt(op.at));
      else if (op.op === "witness") anchors.set(op.id, sim.uidAt(op.at));
      else anchors.delete(op.id);
    };
    for (const op of plan.ops) apply1(op);
    for (const v of plan.transition.verdicts) {
      count(v.kind);
      if (v.kind === "kept" && v.rewrite) count("rewrite");
    }
    for (const op of plan.ops) count(op.op === "born" ? `born:${op.born}` : op.op === "witness" ? "witness-refresh" : `end:${op.kind}`);
    if (plan.cutRecord) {
      register.record(plan.cutRecord.text, plan.cutRecord.nodeId, step * 100);
      lastCutText = plan.cutRecord.text;
    }
    if (plan.ops.some((o) => o.op === "born" && o.born === "move")) register.clear();
    void lastCutText;

    const res = resolveAnchors(post, witnesses());
    const ctx = `seed ${seed} step ${step}\n  pre : ${JSON.stringify(pre.text)}\n  edits: ${JSON.stringify(eds)}\n  post: ${JSON.stringify(post)}`;
    expect(res.blocks.map((b) => [b.id, b.start, b.end]), ctx).toEqual(plan.paras.map((p) => [p.id, p.start, p.end]));
    expect(res.merged, ctx + "\n  (unsettled merge)").toEqual([]);
    expect(res.repair, ctx + "\n  (block with no witness)").toEqual([]);
    expect(res.orphans, ctx + "\n  (live anchor in no block)").toEqual([]);
    expect(res.refresh, ctx + "\n  (dead witness left unrefreshed)").toEqual([]);
    expect(new Set(plan.paras.map((p) => p.id)).size, ctx).toBe(plan.paras.length);
    expect(plan.paras.length, ctx).toBe(splitParagraphs(post).length);
    expect(new Set(anchors.keys()), ctx + "\n  (live anchors != blocks)").toEqual(new Set(plan.paras.map((p) => p.id)));

    pre = { text: post, paras: plan.paras };
  }
}

describe("plan vs resolve: edit-time identity equals the identity the anchors alone imply", () => {
  for (const seed of [1, 2, 3, 4, 5, 6, 7, 8]) {
    it(`seed ${seed}: 400 random edits`, () => run(seed, 400));
  }
});

describe("the fuzz is not vacuous", () => {
  it("exercised every verdict and every birth kind (counts printed)", () => {
    for (const seed of [11, 12, 13, 14]) run(seed, 400);
    console.log("FUZZ-CORE coverage", JSON.stringify(COVERAGE));
    for (const k of ["kept", "split", "deleted", "merged", "rewrite", "born:init", "born:split", "born:paste", "born:move", "witness-refresh"]) {
      expect(COVERAGE[k] ?? 0, `never saw ${k}`).toBeGreaterThan(0);
    }
  });
});
