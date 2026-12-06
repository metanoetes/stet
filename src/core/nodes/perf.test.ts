// Cost of one keystroke on a long document. classifyTransition is O(document) (it re-splits the post-edit text), so the
// budget is checked on ~1000 paragraphs / ~70 KB: a novel chapter, not a note. The bound is generous on purpose: it is a
// tripwire for an accidental O(n^2), not a benchmark.
import { expect, it } from "vitest";
import { LastCutRegister } from "./lastCut";
import { planTransition } from "./plan";
import { apply, nid, preOf } from "./testutil";

it("one keystroke on a 1000-paragraph document plans in well under a frame", () => {
  const para = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor.";
  const doc = Array.from({ length: 1000 }, (_, i) => `${para} ${i}`).join("\n\n");
  const pre = preOf(doc, Array.from({ length: 1000 }, (_, i) => `p${i}`));
  const register = new LastCutRegister();
  let n = 0;
  const mint = () => nid(`m${n++}`);

  const times: number[] = [];
  for (const [label, eds] of [
    ["type a character mid-document", [{ from: 40_000, insert: "x" }]],
    ["Enter (paragraph break) mid-document", [{ from: 40_010, insert: "\n\n" }]],
    ["delete ~80 characters across a paragraph boundary", [{ from: 40_041 + 1, to: 40_041 + 1 + 79 }]],
  ] as const) {
    const { post, edits } = apply(doc, [...eds]);
    const t0 = performance.now();
    const plan = planTransition(pre, { text: post }, edits, { mint, paste: false, cut: false, register, now: 0 });
    const ms = performance.now() - t0;
    times.push(ms);
    console.log(`PERF ${label}: ${ms.toFixed(2)} ms (${plan.paras.length} paragraphs, ${doc.length} chars)`);
  }
  expect(Math.max(...times)).toBeLessThan(100);
});
