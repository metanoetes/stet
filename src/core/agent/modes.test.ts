// The margin agent's modes, pacing and snapshot (Phase 4 slice B), pure. The gate itself is Rust's table lookup and is
// proven there (`workers::agent::profile_gates_recipes_by_name`); what is proven here is that the words the author reads
// describe that table, that the pane's pacing can never ask in Summoned or in replay, and that the snapshot says who wrote
// each paragraph.
import * as fs from "node:fs";
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import type { DocRef } from "../../automerge/cmBinding";
import { ensureReady } from "../../automerge/init";
import { HUMAN_A, docWith } from "../../automerge/testkit";
import { headlessPeer, seededMint } from "../../editor/testkit";
import { AI_MODIFIED_MARK, markAi } from "../attribution/marks";
import {
  ACTIVE_PROMISES,
  IDLE_BEFORE_PASS_MS,
  MIN_PASS_GAP_MS,
  MODES,
  MODE_ORDER,
  RECIPE_LABEL,
  RECIPE_NOTICED,
  buildSnapshot,
  passDue,
  passNote,
  sweepNote,
  triggerLine,
} from "./modes";
import type { AgentPassResult, AgentSweepResult, PassPacing } from "./modes";
import type { RecipeName } from "../proposals/state";

beforeAll(ensureReady);

describe("the modes say what the Rust gate does", () => {
  it("every mode's recipe list is exactly the list in Rust's `allowed_recipes`", () => {
    const src = fs.readFileSync("src-tauri/src/core/recipes.rs", "utf8");
    const body = src.slice(src.indexOf("pub const fn allowed_recipes"), src.indexOf("pub fn recipe_allowed"));
    const rust = (variant: string): string[] => {
      const m = new RegExp(`Mode::${variant} => ([^,\\n]+(?:, [^\\n]+)?),?\\n`).exec(body)?.[1] ?? "";
      if (m.includes("PRECEDENCE")) {
        const prec = /pub const PRECEDENCE: \[Recipe; 5\] = \[([^\]]+)\]/.exec(src)![1]!;
        return prec.split(",").map((r) => r.trim().replace("Recipe::", ""));
      }
      return [...m.matchAll(/Recipe::(\w+)/g)].map((x) => x[1]!);
    };
    const snake = (pascal: string) => pascal.replace(/(?<!^)([A-Z])/g, "_$1").toLowerCase();
    expect(MODES.summoned.recipes).toEqual([]);
    expect(body).toMatch(/Mode::Summoned => &\[\]/);
    expect([...MODES.active_drafting.recipes].sort()).toEqual(rust("ActiveDrafting").map(snake).sort());
    expect([...MODES.active_revising.recipes].sort()).toEqual(rust("ActiveRevising").map(snake).sort());
  });

  it("three modes, in order, each with a label and one sentence; Drafting is the quieter Active mode", () => {
    expect(MODE_ORDER).toEqual(["summoned", "active_drafting", "active_revising"]);
    for (const id of MODE_ORDER) {
      expect(MODES[id].label.length).toBeGreaterThan(0);
      expect(MODES[id].description.split(/[.!?]\s/).length, `${id} is one or two sentences`).toBeLessThanOrEqual(2);
    }
    const drafting = MODES.active_drafting.recipes;
    const revising = MODES.active_revising.recipes;
    expect(drafting.length).toBeLessThan(revising.length);
    expect(drafting.every((r) => revising.includes(r)), "Drafting's recipes are a strict subset of Revising's").toBe(true);
    expect(MODES.active_drafting.description).toMatch(/quiet/i);
    expect(MODES.summoned.description).toMatch(/never interrupts/i);
    // Revising names what Drafting cannot do.
    expect(MODES.active_revising.description).toMatch(/cuts/);
    expect(MODES.active_revising.description).toMatch(/voice drift/);
    expect(MODES.active_drafting.description).not.toMatch(/voice drift|cuts/);
  });

  it("the promises that hold in every Active mode are stated, and are the ones the cooldowns enforce", () => {
    expect(ACTIVE_PROMISES).toMatch(/never edits your text/);
    expect(ACTIVE_PROMISES).toMatch(/six an hour/);
    expect(ACTIVE_PROMISES).toMatch(/dismiss two and the document/);
    // The numbers are Rust's `Cooldowns::default()`; a change there must change the sentence.
    const src = fs.readFileSync("src-tauri/src/core/recipes.rs", "utf8");
    expect(src).toMatch(/doc_budget: 6,/);
    expect(src).toMatch(/node_dismissals: 1,/);
    expect(src).toMatch(/doc_dismissals: 2,/);
  });

  it("every recipe has a name and a plain sentence about what it noticed", () => {
    const all = new Set<RecipeName>(MODES.active_revising.recipes);
    expect(all.size).toBe(5);
    for (const r of all) {
      expect(RECIPE_LABEL[r]).toBeTruthy();
      expect(RECIPE_NOTICED[r]).toMatch(/\.$/);
    }
  });
});

describe("a card names its trigger", () => {
  it("recipe, paragraph and the row that fired it, and whether Active mode or a sweep asked", () => {
    expect(triggerLine({ recipe: "cut_check", nodeId: "n_a", burstId: 12, origin: "active" }, 3)).toBe("cut check · ¶3 · burst 12 · Active mode");
    expect(triggerLine({ recipe: "undo_fork", nodeId: "n_a", lineageId: "lin_x", origin: "whole_work" }, 1)).toBe("undo fork · ¶1 · lineage lin_x · Whole-Work Upgrade");
    expect(triggerLine({ recipe: "stall_bridge", nodeId: "n_a", burstId: 1, origin: "active" }, null)).toContain("a paragraph that is gone");
  });
});

describe("pacing: when the pane asks for a pass", () => {
  const base: PassPacing = { mode: "active_revising", replaying: false, busy: false, hasVault: true, nowMs: 100_000, lastEditMs: null, lastPassMs: null };
  const why = (over: Partial<PassPacing>) => {
    const d = passDue({ ...base, ...over });
    return d.run ? "run" : d.why;
  };

  it("never in Summoned and never while replaying, whatever else is true", () => {
    expect(why({})).toBe("run");
    expect(why({ mode: "summoned" })).toBe("summoned");
    expect(why({ replaying: true })).toBe("replaying");
    // The two refusals come before any question about time: an idle, long-quiet document is still not asked.
    expect(why({ mode: "summoned", lastEditMs: 0, lastPassMs: 0 })).toBe("summoned");
    expect(why({ replaying: true, lastEditMs: 0, lastPassMs: 0 })).toBe("replaying");
  });

  it("not without a vault, not while one is running, not while the author is typing, not too soon after the last", () => {
    expect(why({ hasVault: false })).toBe("no_vault");
    expect(why({ busy: true })).toBe("busy");
    expect(why({ lastEditMs: base.nowMs - (IDLE_BEFORE_PASS_MS - 1) })).toBe("typing");
    expect(why({ lastEditMs: base.nowMs - IDLE_BEFORE_PASS_MS })).toBe("run");
    expect(why({ lastPassMs: base.nowMs - (MIN_PASS_GAP_MS - 1) })).toBe("too_soon");
    expect(why({ lastPassMs: base.nowMs - MIN_PASS_GAP_MS })).toBe("run");
  });

  it("the idle wait is longer than Layer 2's pause, so a card never lands mid-sentence", () => {
    const src = fs.readFileSync("src-tauri/src/core/burst.rs", "utf8");
    const pause = Number(/pub const DEFAULT_PAUSE_MS: i64 = ([\d_]+);/.exec(src)![1]!.replace(/_/g, ""));
    expect(IDLE_BEFORE_PASS_MS).toBeGreaterThan(pause);
  });
});

describe("the snapshot a pass carries", () => {
  const rig = (text: string) => {
    const ref: DocRef = { doc: docWith(text, HUMAN_A) };
    const peer = headlessPeer(ref, { mint: seededMint(3), now: () => 1_000 });
    return { ref, paras: () => peer.session.paragraphs() };
  };

  it("every paragraph with its text, who wrote it, and the heads it was read at", () => {
    const { ref, paras } = rig("the quick fox\n\nthe second paragraph");
    const snap = buildSnapshot(ref.doc, "d".repeat(32), false);
    expect(snap.doc_id).toBe("d".repeat(32));
    expect(snap.replaying).toBe(false);
    expect(snap.paragraphs.map((p) => p.text)).toEqual(["the quick fox", "the second paragraph"]);
    expect(snap.paragraphs.map((p) => p.node_id)).toEqual(paras().map((p) => p.id));
    expect(snap.paragraphs.every((p) => p.origin === "human")).toBe(true);
    expect(snap.base_heads).toEqual([...A.getHeads(ref.doc)]);
    expect(snap.base_heads.length).toBeGreaterThan(0);
    expect(buildSnapshot(ref.doc, "d".repeat(32), true).replaying).toBe(true);
  });

  it("marks accepted-AI text, and a paragraph the author rewrote after accepting is mixed, never accepted_ai", () => {
    const { ref, paras } = rig("alpha alpha\n\nbeta beta\n\ngamma gamma");
    const [a, b] = [paras()[0]!, paras()[1]!];
    // ¶1: wholly accepted as proposed. ¶2: wholly accepted but rewritten first (`ai_modified`). ¶3: untouched.
    ref.doc = A.change(ref.doc, (d) => {
      markAi(d, a.start, a.end, "p_aaaaaaaaaaaa");
      markAi(d, b.start, b.end, "p_bbbbbbbbbbbb");
      A.mark(d, ["body"], { start: b.start, end: b.end, expand: "none" }, AI_MODIFIED_MARK, "1");
    });
    expect(buildSnapshot(ref.doc, "d".repeat(32), false).paragraphs.map((p) => p.origin)).toEqual(["accepted_ai", "mixed", "human"]);

    // Part of a paragraph accepted, the rest the author's own: mixed.
    const { ref: ref2, paras: p2 } = rig("one two three four");
    const only = p2()[0]!;
    ref2.doc = A.change(ref2.doc, (d) => markAi(d, only.start, only.start + 7, "p_cccccccccccc"));
    expect(buildSnapshot(ref2.doc, "d".repeat(32), false).paragraphs[0]!.origin).toBe("mixed");
  });

  it("is derived from the document, not remembered: an edit changes the heads and the text", () => {
    const { ref } = rig("first");
    const before = buildSnapshot(ref.doc, "d".repeat(32), false);
    ref.doc = A.change(ref.doc, (d) => A.splice(d, ["body"], 5, 0, " and more"));
    const after = buildSnapshot(ref.doc, "d".repeat(32), false);
    expect(after.paragraphs[0]!.text).toBe("first and more");
    expect(after.base_heads).not.toEqual(before.base_heads);
  });
});

describe("what the mode bar says about a pass", () => {
  const pass = (over: Partial<AgentPassResult>): AgentPassResult => ({ skipped: null, held: [], fired: 0, turn: null, stopped: null, ...over });
  const turn = (outcome: "card" | "no_op" | "failed", reason: string | null = null) => ({
    recipe: "cut_check" as const,
    nodeId: "n_a",
    triggerKey: "burst:1",
    outcome,
    proposalId: outcome === "card" ? "p_a" : null,
    reason,
    attempts: 1,
  });

  it("says why nothing happened when the agent is off or unreachable, and is quiet about the ordinary cases", () => {
    expect(passNote(pass({ skipped: { code: "disabled", message: "AI is off: the Main Writing Agent is not enabled in Settings." } }))).toMatch(/AI is off/);
    expect(passNote(pass({ skipped: { code: "summoned", message: "x" } }))).toBeNull();
    expect(passNote(pass({ skipped: { code: "busy", message: "x" } }))).toBeNull();
    expect(passNote(pass({ stopped: "HTTP 401" }))).toMatch(/could not be reached: HTTP 401/);
    expect(passNote(pass({}))).toBeNull();
  });

  it("names a card, a chosen silence, and a refused card (which the author never sees as a card)", () => {
    expect(passNote(pass({ turn: turn("card") }))).toBe("Left a cut check note.");
    expect(passNote(pass({ turn: turn("no_op", "redundant") }))).toMatch(/chose to say nothing/);
    expect(passNote(pass({ turn: turn("failed", "rejected twice") }))).toMatch(/refused by the validator and never shown \(rejected twice\)/);
  });

  it("a sweep says how many notes it made, and whether it was cancelled or capped", () => {
    const sweep = (over: Partial<AgentSweepResult>): AgentSweepResult => ({ skipped: null, turns: [], cards: 0, cancelled: false, capped: false, held: [], stopped: null, ...over });
    expect(sweepNote(sweep({}))).toBe("Nothing in this document triggered a recipe.");
    expect(sweepNote(sweep({ cards: 1, turns: [turn("card")] }))).toBe("Done: 1 note.");
    expect(sweepNote(sweep({ cards: 5, capped: true }))).toMatch(/Done: 5 notes, the most one sweep makes/);
    expect(sweepNote(sweep({ cards: 2, cancelled: true }))).toBe("Cancelled. 2 notes made so far, and left in place.");
    expect(sweepNote(sweep({ skipped: { code: "not_summoned", message: "Switch the mode to Summoned first." } }))).toBe("Switch the mode to Summoned first.");
  });
});
