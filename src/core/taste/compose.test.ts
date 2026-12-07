// composeTasteContext (docs/taste-profile.md §6): unit tests, the shared-fixture replay that keeps it identical to
// Rust's `core::taste::synthesize`, and the monotone-under-reset fuzz.
import * as fs from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  MAX_TRAITS,
  NEGATIVE_PREFIX,
  composeTasteContext,
  traitsInForce,
  withTraitState,
} from "./compose";
import type { DocTasteScope, TasteRule, TasteSettings, TasteTrait, TraitState } from "./compose";

const DOC = "d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0";
const OTHER = "e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1";

function trait(id: number, over: Partial<TasteTrait> = {}): TasteTrait {
  return {
    traitId: id,
    scope: "global",
    docId: null,
    statement: `statement ${id}`,
    evidence: { lineageIds: [`lin_${id}_${id}_1`], txRanges: [[id, id]] },
    observedMs: 100,
    weight: 1,
    state: "active",
    stateMs: null,
    ...over,
  };
}

function rule(id: number, over: Partial<TasteRule> = {}): TasteRule {
  return { ruleId: id, scope: "global", docId: null, text: `rule ${id}`, priority: 0, createdMs: id, retiredMs: null, ...over };
}

const fresh: TasteSettings = { docId: DOC, globalResetAt: null, docResetAt: null };

afterEach(() => vi.restoreAllMocks());

describe("composeTasteContext", () => {
  it("muted_excluded_from_positive_and_reported_as_negative", () => {
    const traits = [
      trait(1),
      trait(2, { weight: 99, state: "muted", stateMs: 5 }),
      trait(3, { scope: "document", docId: DOC, state: "muted", stateMs: 5 }),
    ];
    const ctx = composeTasteContext(fresh, traits, [], "global", 1000);
    expect(ctx.positive).toEqual(["statement 1"]);
    expect(ctx.positive.some((s) => s === "statement 2" || s === "statement 3")).toBe(false);
    expect(ctx.negative).toEqual([`${NEGATIVE_PREFIX}statement 2`, `${NEGATIVE_PREFIX}statement 3`]);
    // a reset forgets what was inferred, never what was refused
    const reset = composeTasteContext({ docId: DOC, globalResetAt: 10_000, docResetAt: 10_000 }, traits, [], "global", 20_000);
    expect(reset.positive).toEqual([]);
    expect(reset.negative).toHaveLength(2);
  });

  it("orders pinned, then weight desc, then oldest; rules last by priority", () => {
    const traits = [
      trait(1, { state: "pinned", stateMs: 1, weight: 0.1, observedMs: 10 }),
      trait(2, { weight: 5, observedMs: 20 }),
      trait(3, { weight: 9, observedMs: 30 }),
      trait(4, { weight: 5, observedMs: 5 }),
    ];
    const rules = [rule(1, { priority: 1 }), rule(2, { priority: 9 }), rule(3, { priority: 1, createdMs: 0 })];
    expect(composeTasteContext(fresh, traits, rules, "global", 1000).positive).toEqual([
      "statement 1", // pinned, though the lightest and oldest
      "statement 3", // heaviest
      "statement 4", // weight tie with 2: the oldest first
      "statement 2",
      "rule 2", // priority 9
      "rule 3", // priority tie: oldest
      "rule 1",
    ]);
  });

  it("is deterministic whatever order the rows arrive in", () => {
    const traits = [trait(1, { weight: 2 }), trait(2), trait(3, { observedMs: 7 }), trait(4, { state: "muted", stateMs: 1 })];
    const rules = [rule(1, { priority: 3 }), rule(2), rule(3, { priority: 3 })];
    const a = composeTasteContext(fresh, traits, rules, "global", 1000);
    const b = composeTasteContext(fresh, [...traits].reverse(), [...rules].reverse(), "global", 1000);
    expect(b).toEqual(a);
  });

  it("scopes decide what a document reads", () => {
    const traits = [
      trait(1),
      trait(2, { scope: "document", docId: DOC }),
      trait(3, { scope: "document", docId: OTHER, weight: 9 }),
      trait(4, { state: "muted", stateMs: 1 }),
    ];
    const rules = [rule(1), rule(2, { scope: "document", docId: DOC }), rule(3, { scope: "document", docId: OTHER })];
    const read = (s: DocTasteScope) => composeTasteContext(fresh, traits, rules, s, 1000);
    expect(read("global").positive).toEqual(["statement 1", "statement 2", "rule 1", "rule 2"]); // equal weight and age: lowest id first
    expect(read("document_only")).toEqual({ positive: ["statement 2", "rule 2"], negative: [], omitted: 0 });
    expect(read("excluded")).toEqual({ positive: [], negative: [], omitted: 0 });
    expect(composeTasteContext({ docId: null, globalResetAt: null, docResetAt: null }, traits, rules, "global", 1).positive).toEqual(["statement 1", "rule 1"]);
  });

  it("watermarks are per scope, and observedMs equal to the watermark is not after it", () => {
    const traits = [trait(1, { observedMs: 500 }), trait(2, { observedMs: 501 }), trait(3, { scope: "document", docId: DOC, observedMs: 100 })];
    expect(composeTasteContext({ ...fresh, globalResetAt: 500 }, traits, [], "global", 1000).positive).toEqual(["statement 3", "statement 2"]);
    expect(composeTasteContext({ ...fresh, docResetAt: 500 }, traits, [], "global", 1000).positive).toEqual(["statement 1", "statement 2"]);
  });

  it("cap_and_omitted_are_honest", () => {
    const actives = Array.from({ length: 45 }, (_, i) => trait(i + 1, { observedMs: 1000 + i + 1 }));
    const ctx = composeTasteContext(fresh, actives, [], "global", 99_999);
    expect(ctx.positive).toHaveLength(40);
    expect(ctx.omitted).toBe(5);
    expect(ctx.positive).not.toContain("statement 1"); // the oldest are the ones dropped
    expect(ctx.positive).not.toContain("statement 5");
    expect(ctx.positive).toContain("statement 6");

    const pinned = [101, 102, 103].map((id) => trait(id, { state: "pinned", stateMs: 1, observedMs: 1, weight: 0 }));
    const both = composeTasteContext(fresh, [...actives, ...pinned], [], "global", 99_999);
    expect(both.positive).toHaveLength(40);
    expect(both.omitted).toBe(8);
    for (const id of [101, 102, 103]) expect(both.positive).toContain(`statement ${id}`);
    expect(both.positive.slice(0, 3)).toEqual(["statement 101", "statement 102", "statement 103"]);
  });

  it("never drops a pinned trait or a rule, even past the cap", () => {
    const pinned = Array.from({ length: 45 }, (_, i) => trait(i + 1, { state: "pinned", stateMs: 1 }));
    const rules = Array.from({ length: 45 }, (_, i) => rule(i + 1));
    const ctx = composeTasteContext(fresh, pinned, rules, "global", 1000);
    expect(ctx.positive).toHaveLength(90);
    expect(ctx.omitted).toBe(0);
  });

  it("rule_retire_is_soft: a retired rule is not in the context, and the input rows are never mutated", () => {
    const rules = [rule(1), rule(2, { retiredMs: 500 }), rule(3, { retiredMs: 5000 }), rule(4, { retiredMs: 1000 })];
    const snapshot = JSON.stringify(rules);
    const ctx = composeTasteContext({ ...fresh, globalResetAt: 9999, docResetAt: 9999 }, [], rules, "global", 1000);
    expect(ctx.positive).toEqual(["rule 1", "rule 3"]); // retired at 500 and exactly at now are out; a future retirement is not yet
    expect(JSON.stringify(rules)).toBe(snapshot);
  });

  it("is pure: it never reads the clock or a random source, and mutates nothing", () => {
    const now = vi.spyOn(Date, "now").mockImplementation(() => {
      throw new Error("composeTasteContext read the clock");
    });
    const rnd = vi.spyOn(Math, "random").mockImplementation(() => {
      throw new Error("composeTasteContext read Math.random");
    });
    const traits = [trait(1), trait(2, { state: "muted", stateMs: 1 })];
    const frozen = JSON.stringify(traits);
    const a = composeTasteContext(fresh, traits, [rule(1)], "global", 1000);
    const b = composeTasteContext(fresh, traits, [rule(1)], "global", 1000);
    expect(b).toEqual(a);
    expect(JSON.stringify(traits)).toBe(frozen);
    expect(now).not.toHaveBeenCalled();
    expect(rnd).not.toHaveBeenCalled();
    const src = fs.readFileSync("src/core/taste/compose.ts", "utf8");
    const code = src.split("\n").filter((l) => !l.trim().startsWith("//")).join("\n");
    for (const banned of ["Date.now", "new Date", "Math.random", "performance.now", "import "]) {
      expect(code, `compose.ts must not use ${banned}`).not.toContain(banned);
    }
  });
});

// ---------------------------------------------------------------------------------------------------------------------
// Shared with Rust: the same cases, hand-written expected values, replayed by `core::taste` as well.

interface FixtureCase {
  name: string;
  scopeOfDoc: DocTasteScope;
  input: {
    settings: TasteSettings;
    nowMs: number;
    traits: Omit<TasteTrait, "evidence" | "stateMs">[];
    rules: TasteRule[];
  };
  expected: { positive: string[]; negative: string[]; omitted: number };
}

describe("shared fixtures (contract/fixtures/taste/compose_cases.json)", () => {
  const cases = (JSON.parse(fs.readFileSync("contract/fixtures/taste/compose_cases.json", "utf8")) as { cases: FixtureCase[] }).cases;

  it("has enough cases to mean something", () => {
    expect(cases.length).toBeGreaterThanOrEqual(6);
  });

  for (const c of cases) {
    it(c.name, () => {
      const traits = c.input.traits.map((t) => ({ ...t, evidence: { lineageIds: [], txRanges: [] }, stateMs: null }));
      const got = composeTasteContext(c.input.settings, traits, c.input.rules, c.scopeOfDoc, c.input.nowMs);
      expect(got).toEqual(c.expected);
    });
  }
});

// ---------------------------------------------------------------------------------------------------------------------
// The invariants, fuzzed. mulberry32: tiny, seedable, no dependency, and a failure reproduces from its seed.

function prng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

interface Scenario {
  settings: TasteSettings;
  traits: TasteTrait[];
  rules: TasteRule[];
  scopeOfDoc: DocTasteScope;
  nowMs: number;
}

/** `maxTraits` small keeps most scenarios under the cap; a few large ones exercise it. */
function scenario(rnd: () => number, maxTraits: number): Scenario {
  const int = (lo: number, hi: number) => lo + Math.floor(rnd() * (hi - lo + 1));
  const pick = <T>(xs: readonly T[]): T => xs[int(0, xs.length - 1)] as T;
  const n = int(0, maxTraits);
  const traits: TasteTrait[] = Array.from({ length: n }, (_, i) => {
    const scope = pick(["global", "document"] as const);
    const state = pick(["active", "active", "active", "pinned", "muted"] as const);
    return {
      traitId: i + 1,
      scope,
      docId: scope === "global" ? null : pick([DOC, DOC, OTHER]),
      statement: `s${i + 1}`, // unique, so set operations on statements are set operations on traits
      evidence: { lineageIds: [`lin_${i + 1}`], txRanges: [[i, i + 1]] },
      observedMs: int(0, 50),
      weight: pick([0, 0.5, 1, 1, 2, 3.25]),
      state,
      stateMs: state === "active" ? null : int(0, 60),
    };
  });
  const rules: TasteRule[] = Array.from({ length: int(0, 6) }, (_, i) => {
    const scope = pick(["global", "document"] as const);
    return {
      ruleId: i + 1,
      scope,
      docId: scope === "global" ? null : pick([DOC, OTHER]),
      text: `r${i + 1}`,
      priority: int(-3, 3),
      createdMs: int(0, 50),
      retiredMs: rnd() < 0.3 ? int(0, 80) : null,
    };
  });
  const wm = () => (rnd() < 0.3 ? null : int(0, 55));
  return {
    settings: { docId: rnd() < 0.1 ? null : DOC, globalResetAt: wm(), docResetAt: wm() },
    traits,
    rules,
    scopeOfDoc: pick(["global", "global", "document_only", "excluded"] as const),
    nowMs: int(0, 80),
  };
}

const ids = (ts: readonly TasteTrait[]) => new Set(ts.map((t) => t.traitId));
const isSubset = <T>(a: ReadonlySet<T>, b: ReadonlySet<T>) => [...a].every((x) => b.has(x));

describe("fuzz: the invariants of docs/taste-profile.md §6", () => {
  const RUNS = 3000;

  it("a muted statement is never in positive, under any input", () => {
    const rnd = prng(0xdecade);
    for (let i = 0; i < RUNS; i++) {
      const s = scenario(rnd, i % 10 === 0 ? 70 : 12);
      // Make statements of muted traits collide with nothing else, then look for them in positive.
      const ctx = composeTasteContext(s.settings, s.traits, s.rules, s.scopeOfDoc, s.nowMs);
      for (const t of s.traits) {
        if (t.state === "muted") expect(ctx.positive, `seed run ${i}`).not.toContain(t.statement);
      }
      expect(ctx.negative.every((x) => x.startsWith(NEGATIVE_PREFIX))).toBe(true);
    }
  });

  it("raising a watermark never grows the traits in force, never touches negative, and never grows positive + omitted", () => {
    const rnd = prng(0xc0ffee);
    for (let i = 0; i < RUNS; i++) {
      const s = scenario(rnd, i % 10 === 0 ? 70 : 12);
      const raise = (w: number | null) => (w === null ? (rnd() < 0.5 ? null : Math.floor(rnd() * 60)) : w + Math.floor(rnd() * 20));
      const raised: TasteSettings = { ...s.settings, globalResetAt: raise(s.settings.globalResetAt), docResetAt: raise(s.settings.docResetAt) };
      // `null` -> a number is a raise; `null` -> `null` and n -> n + 0 are the identity. Never lowered.
      const before = composeTasteContext(s.settings, s.traits, s.rules, s.scopeOfDoc, s.nowMs);
      const after = composeTasteContext(raised, s.traits, s.rules, s.scopeOfDoc, s.nowMs);

      expect(isSubset(ids(traitsInForce(raised, s.traits, s.scopeOfDoc)), ids(traitsInForce(s.settings, s.traits, s.scopeOfDoc))), `run ${i}: in-force set grew`).toBe(true);
      expect(after.negative, `run ${i}: a watermark moved the negative list`).toEqual(before.negative);
      expect(after.positive.length + after.omitted, `run ${i}`).toBeLessThanOrEqual(before.positive.length + before.omitted);

      // Strict form of "can only shrink positive": whenever the cap is not in play on either side.
      if (before.omitted === 0 && after.omitted === 0) {
        expect(isSubset(new Set(after.positive), new Set(before.positive)), `run ${i}: positive grew under a raised watermark`).toBe(true);
      }
    }
  });

  it("the cap is the only way a raised watermark can add a statement to positive, and omitted says it was in play", () => {
    // Hand-built, because it is the honest counterexample to the spec's one-line invariant: an old PINNED trait is
    // retired by the reset, which frees a slot, which a previously omitted newer ACTIVE trait fills.
    const pinnedOld = trait(900, { state: "pinned", stateMs: 1, observedMs: 5 });
    const actives = Array.from({ length: MAX_TRAITS }, (_, i) => trait(i + 1, { observedMs: 100 + i }));
    const before = composeTasteContext(fresh, [pinnedOld, ...actives], [], "global", 1000);
    const after = composeTasteContext({ ...fresh, globalResetAt: 5 }, [pinnedOld, ...actives], [], "global", 1000);
    expect(before.omitted).toBe(1);
    expect(before.positive).not.toContain("statement 1");
    expect(after.omitted).toBe(0);
    expect(after.positive).toContain("statement 1"); // came back
    expect(after.positive).not.toContain("statement 900");
    expect(after.positive.length + after.omitted).toBeLessThanOrEqual(before.positive.length + before.omitted);
  });

  it("muting moves a statement from positive to negative and the evidence behind it survives", () => {
    const rnd = prng(0xfeed);
    let exercised = 0;
    for (let i = 0; i < RUNS; i++) {
      const s = scenario(rnd, 12); // under the cap: the strict form holds
      const before = composeTasteContext(s.settings, s.traits, s.rules, s.scopeOfDoc, s.nowMs);
      const target = s.traits.find((t) => t.state !== "muted" && before.positive.includes(t.statement));
      if (!target) continue;
      exercised++;
      const muted = s.traits.map((t) => (t.traitId === target.traitId ? withTraitState(t, "muted", s.nowMs) : t));
      const after = composeTasteContext(s.settings, muted, s.rules, s.scopeOfDoc, s.nowMs);

      expect(after.positive, `run ${i}`).not.toContain(target.statement);
      expect(after.negative, `run ${i}`).toContain(NEGATIVE_PREFIX + target.statement);
      expect(isSubset(new Set(after.positive), new Set(before.positive)), `run ${i}: muting added a statement`).toBe(true);
      expect(after.negative.length).toBe(before.negative.length + 1);
      // The row's evidence, and everything else about it, is byte-for-byte what it was.
      const row = muted.find((t) => t.traitId === target.traitId)!;
      expect(row.evidence).toEqual(target.evidence);
      expect(row.statement).toBe(target.statement);
      expect({ ...row, state: 0, stateMs: 0 }).toEqual({ ...target, state: 0, stateMs: 0 });
      // ...and unmuting returns exactly the context it left.
      const back = muted.map((t) => (t.traitId === target.traitId ? withTraitState(t, target.state as TraitState, target.stateMs ?? 0) : t));
      expect(composeTasteContext(s.settings, back, s.rules, s.scopeOfDoc, s.nowMs)).toEqual(before);
    }
    expect(exercised, "the fuzz must actually exercise muting").toBeGreaterThan(500);
  });

  it("withTraitState clears stateMs for active and stamps it for pinned and muted", () => {
    const t = trait(1);
    expect(withTraitState(t, "pinned", 7)).toMatchObject({ state: "pinned", stateMs: 7 });
    expect(withTraitState(withTraitState(t, "muted", 8), "active", 9)).toMatchObject({ state: "active", stateMs: null });
  });
});
