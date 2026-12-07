// Editor-level fuzz (S4 exit criterion): 1000 random operations over 1-3 peers, each peer a real session
// (paragraph StateField + vendored binding + real Automerge doc).
//
// After EVERY operation, for each peer that is not holding unpulled remote changes:
//   - CM text == doc.body
//   - the StateField paragraph map == resolveAnchors(doc) (ids and extents)
//   - and, after a LOCAL edit, the document is already settled: nothing to merge, repair, orphan or re-point.
// At the end the peers sync to a fixpoint and must agree on text and on every paragraph's id.
//
// Seeded and deterministic. The seed is printed; set STET_FUZZ_SEED to replay one.
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import { ensureReady } from "../automerge/init";
import { HUMAN_A, HUMAN_B, docWith } from "../automerge/testkit";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import { resolveAnchors } from "../core/nodes";
import type { StetDoc } from "../core/schema/doc";
import { readWitnesses } from "./anchors";
import { headlessPeer, rng, seededMint } from "./testkit";
import type { Peer } from "./testkit";

beforeAll(ensureReady);

const HUMAN_C = "d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3";
const HUMANS = [HUMAN_A, HUMAN_B, HUMAN_C];

const env = (globalThis as { process?: { env?: Record<string, string | undefined> } }).process?.env ?? {};
const BASE_SEED = Number(env["STET_FUZZ_SEED"] ?? 20261206);

const TOKENS = ["alpha ", "beta", " ", "x", "\n", "\n\n", "# ", "é", "𝒳", "- ", "gamma delta", "\n```\n", "\t"];
const BLOCKS = ["Fresh paragraph.", "One\n\nTwo", "# Heading\n\nbody text", "```\ncode\n\nmore code\n```", "a\n\n\n\nb\n\nc"];

const snap = (s: string, i: number) => (i > 0 && i < s.length && /[\udc00-\udfff]/.test(s[i]!) && /[\ud800-\udbff]/.test(s[i - 1]!) ? i - 1 : i);
const heads = (d: A.Doc<StetDoc>) => A.getHeads(d).join();

interface Stats {
  ops: number;
  byKind: Record<string, number>;
  syncs: number;
  checks: number;
  skippedPending: number;
}

function run(seed: number, peerCount: number, ops: number): Stats {
  const r = rng(seed);
  const pick = (n: number) => Math.floor(r() * n);
  let clock = 0;
  const now = () => clock;

  // peer 0 settles the anchors first; the others fork from its settled doc (a realistic second device)
  const ref0 = { doc: docWith("Opening paragraph, written first.\n\nA second paragraph follows it.\n\n# A heading\n\nThe last one.", HUMANS[0]) };
  const peers: Peer[] = [headlessPeer(ref0, { mint: seededMint(seed * 31 + 1), now })];
  for (let i = 1; i < peerCount; i++) {
    peers.push(headlessPeer({ doc: A.clone(ref0.doc, { author: HUMANS[i]! }) }, { mint: seededMint(seed * 31 + 1 + i), now }));
  }
  const stats: Stats = { ops: 0, byKind: {}, syncs: 0, checks: 0, skippedPending: 0 };
  const lastCut: string[] = [];

  const pending = (p: Peer) => heads(p.ref.doc) !== p.session.sync.synced.join();

  /** The invariants. `settled`: the peer just made a local edit from a settled state, so nothing may be left to reconcile. */
  function check(p: Peer, label: string, settled: boolean) {
    if (pending(p)) {
      stats.skippedPending++;
      return;
    }
    stats.checks++;
    const doc = p.ref.doc;
    const res = resolveAnchors(doc.body, readWitnesses(doc));
    const fieldMap = p.session.paragraphs().map((q) => [q.id, q.start, q.end]);
    const docMap = res.blocks.map((b) => [b.id, b.start, b.end]);
    const where = `${label}\n  text: ${JSON.stringify(doc.body)}`;
    expect(p.port.text, `CM text != doc.body. ${where}`).toBe(doc.body);
    expect(fieldMap, `StateField map != resolveAnchors(doc). ${where}`).toEqual(docMap);
    expect(p.session.anomalies, `anomalies. ${where}`).toEqual([]);
    if (settled) {
      expect(res.merged, `unsettled merge after a local edit. ${where}`).toEqual([]);
      expect(res.repair, `block with no witness after a local edit. ${where}`).toEqual([]);
      expect(res.orphans, `live anchor in no block after a local edit. ${where}`).toEqual([]);
      expect(res.refresh, `dead witness left in place after a local edit. ${where}`).toEqual([]);
    }
  }

  function sync(i: number, j: number) {
    const a = peers[i]!;
    a.ref.doc = A.merge(a.ref.doc, A.clone(peers[j]!.ref.doc));
  }

  for (let step = 0; step < ops; step++) {
    clock += 50 + pick(400);
    const i = pick(peerCount);
    const p = peers[i]!;
    const text = p.port.text;
    const len = text.length;
    let kind = ["insert", "insert", "insert", "delete", "delete", "split", "split", "paste", "replace", "cut", "pastecut", "sync", "sync", "merge-no-pull"][pick(14)]!;
    if (peerCount === 1 && (kind === "sync" || kind === "merge-no-pull")) kind = "insert";
    if (kind === "pastecut" && lastCut.length === 0) kind = "paste";
    if (len > 700 && kind !== "delete" && kind !== "cut" && kind !== "sync") kind = "delete";
    stats.byKind[kind] = (stats.byKind[kind] ?? 0) + 1;
    stats.ops++;
    const label = `seed ${seed} peers ${peerCount} step ${step} peer ${i} op ${kind}`;

    try {
      if (kind === "sync" || kind === "merge-no-pull") {
        let j = pick(peerCount - 1);
        if (j >= i) j++;
        sync(i, j);
        stats.syncs++;
        if (kind === "sync") {
          p.session.pull();
          check(p, label, false);
        }
        continue;
      }

      const at = snap(text, pick(len + 1));
      switch (kind) {
        case "insert":
          p.port.dispatch({ changes: { from: at, insert: TOKENS[pick(TOKENS.length)]! }, userEvent: "input.type" });
          break;
        case "delete": {
          if (len === 0) break;
          const from = snap(text, pick(len));
          const to = snap(text, Math.min(len, from + 1 + (r() < 0.2 ? pick(80) : pick(6))));
          p.port.dispatch({ changes: { from, to }, userEvent: "delete.selection" });
          break;
        }
        case "split":
          p.port.dispatch({ changes: { from: at, insert: "\n\n" }, userEvent: "input" }); // what Enter does
          break;
        case "paste":
          p.port.dispatch({ changes: { from: at, insert: BLOCKS[pick(BLOCKS.length)]! }, userEvent: "input.paste" });
          break;
        case "replace": {
          // select a stretch and type over it ("undo-free re-edit")
          const from = snap(text, pick(len + 1));
          const to = snap(text, Math.min(len, from + pick(60)));
          p.port.dispatch({ changes: { from, to, insert: TOKENS[pick(TOKENS.length)]! }, userEvent: "input.type" });
          break;
        }
        case "cut": {
          const paras = p.session.paragraphs();
          if (paras.length === 0) break;
          const q = paras[pick(paras.length)]!;
          lastCut.push(text.slice(q.start, q.end));
          p.port.dispatch({ changes: { from: q.start, to: q.end }, userEvent: "delete.cut" });
          break;
        }
        case "pastecut":
          p.port.dispatch({ changes: { from: len, insert: "\n\n" + lastCut.pop() }, userEvent: "input.paste" });
          break;
      }
      // a local edit made while remote changes were merged but not pulled is checked after the next pull instead
      check(p, label, !pending(p));
    } catch (e) {
      throw new Error(`FUZZ FAILURE  seed=${seed} peers=${peerCount} (run(${seed}, ${peerCount}, ${ops}); the main run's base seed is STET_FUZZ_SEED=${BASE_SEED})  ${label}\n${(e as Error).message}`, { cause: e });
    }
  }

  // fixpoint: sync everyone with everyone until nothing changes (reconcile may write; that needs another round)
  let rounds = 0;
  for (; rounds < 6; rounds++) {
    const before = peers.map((p) => heads(p.ref.doc)).join("|");
    for (let i = 0; i < peerCount; i++) for (let j = 0; j < peerCount; j++) if (i !== j) sync(i, j);
    for (const p of peers) p.session.pull();
    if (peers.map((p) => heads(p.ref.doc)).join("|") === before) break;
  }
  const where = `seed ${seed} peers ${peerCount}: after ${rounds} sync rounds`;
  for (const p of peers) check(p, where, false);
  const ids = peers.map((p) => p.session.paragraphs().map((q) => q.id));
  for (const p of peers) {
    expect(p.ref.doc.body, `${where}: bodies differ`).toBe(peers[0]!.ref.doc.body);
    expect(p.session.paragraphs().map((q) => q.id), `${where}: paragraph ids differ between peers`).toEqual(ids[0]);
    expect(() => assertNoAgentAuthors(p.ref.doc, HUMANS)).not.toThrow();
  }
  return stats;
}

describe("fuzz: StateField paragraph map == resolveAnchors(doc), CM text == doc.body, after every op", () => {
  // 1000 ops of real CRDT + CM work takes ~4.4s alone; under the full suite's 28 parallel workers it
  // crosses Vitest's 5s default. The explicit budget matches the sweep below, and the test still prints
  // its own wall time, so a real slowdown stays visible instead of being hidden by the timeout.
  it("1000 operations over 1, 2 and 3 peers", { timeout: 30_000 }, () => {
    console.log(`FUZZ seed=${BASE_SEED} (STET_FUZZ_SEED to replay)`);
    const t0 = performance.now();
    const plan: [number, number, number][] = [
      [BASE_SEED, 1, 250],
      [BASE_SEED + 1, 2, 350],
      [BASE_SEED + 2, 3, 400],
    ];
    const total: Stats = { ops: 0, byKind: {}, syncs: 0, checks: 0, skippedPending: 0 };
    for (const [seed, peers, ops] of plan) {
      const s = run(seed, peers, ops);
      total.ops += s.ops;
      total.syncs += s.syncs;
      total.checks += s.checks;
      total.skippedPending += s.skippedPending;
      for (const [k, v] of Object.entries(s.byKind)) total.byKind[k] = (total.byKind[k] ?? 0) + v;
    }
    const ms = Math.round(performance.now() - t0);
    console.log(`FUZZ done: ops=${total.ops} checks=${total.checks} skipped(pending remote)=${total.skippedPending} syncs=${total.syncs} wall=${ms}ms by-kind=${JSON.stringify(total.byKind)}`);
    expect(total.ops).toBe(1000);
    expect(total.checks).toBeGreaterThan(600);
    expect(ms).toBeLessThan(20_000);
  });

  // Breadth: more seeds, shorter runs, 1-3 peers. Same invariants; the failing seed is in the message.
  const SWEEP = 12;
  it(`sweep: ${SWEEP} more seeds x 250 ops`, { timeout: 30_000 }, () => {
    const t0 = performance.now();
    let ops = 0;
    for (let k = 0; k < SWEEP; k++) ops += run(1000 + k, 1 + (k % 3), 250).ops;
    console.log(`FUZZ sweep: seeds=1000..${999 + SWEEP} ops=${ops} wall=${Math.round(performance.now() - t0)}ms`);
  });
});
