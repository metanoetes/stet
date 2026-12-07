// The margin's view-model: what a card is, which controls it carries, and where it lands, as a pure function of a row and
// a REAL document (built through a headless editor peer, so splits and merges are the app's own).
import * as A from "@automerge/automerge/slim";
import { beforeAll, describe, expect, it } from "vitest";
import type { DocRef } from "../automerge/cmBinding";
import { ensureReady } from "../automerge/init";
import { HUMAN_A, docWith } from "../automerge/testkit";
import { diffWords, spanDiff } from "../core/proposals/diff";
import { resolveHome } from "../core/proposals/home";
import { proposalState, staleness } from "../core/proposals/state";
import type { ProposalDto, ThreadDto } from "../core/proposals/state";
import { plainAnchors } from "../core/schema/doc";
import { headlessPeer, seededMint } from "../editor/testkit";
import { buildMargin } from "./marginModel";
import type { MarginInput, ProposalCard, ThreadCard } from "./marginModel";

beforeAll(ensureReady);

const rig = (text: string) => {
  const ref: DocRef = { doc: docWith(text, HUMAN_A) };
  const peer = headlessPeer(ref, { mint: seededMint(3), now: () => 1_000 });
  const heads = () => [...A.getHeads(ref.doc)];
  const text_ = (i: number) => ref.doc.body.slice(peer.session.paragraphs()[i]!.start, peer.session.paragraphs()[i]!.end);
  return { ref, peer, heads, ids: () => peer.session.paragraphs().map((p) => p.id), text: text_ };
};

function proposal(over: Partial<ProposalDto> = {}): ProposalDto {
  return {
    proposalId: "p_aaaaaaaaaaaa",
    threadId: null,
    docId: "d".repeat(32),
    nodeId: "n_aaaaaaaaaaaa",
    agentPubkey: "9".repeat(64),
    baseHeads: [],
    beforeText: "",
    proposedText: "",
    createdMs: 100,
    resolution: null,
    resolvedMs: null,
    finalText: null,
    acceptedChangeHash: null,
    resolvedTx: null,
    supersededBy: null,
    kind: "edit",
    trigger: null,
    rationale: null,
    evidence: null,
    ...over,
  };
}

function thread(over: Partial<ThreadDto> = {}): ThreadDto {
  return {
    threadId: "t_aaaaaaaaaaaa",
    docId: "d".repeat(32),
    nodeId: "n_aaaaaaaaaaaa",
    status: "open",
    createdMs: 50,
    messages: [{ msgId: "m_aaaaaaaaaaaa", authorPubkey: HUMAN_A, body: "why this word?", createdMs: 50 }],
    edges: [],
    ...over,
  };
}

const input = (r: ReturnType<typeof rig>, over: Partial<MarginInput> = {}): MarginInput => ({
  proposals: [],
  threads: [],
  doc: r.ref.doc,
  readOnly: false,
  showHistory: false,
  ...over,
});

const controls = (c: { controls: readonly string[] }) => [...c.controls];

/** A proposal computed against paragraph `i` as it stands now. */
const fresh = (r: ReturnType<typeof rig>, i: number, over: Partial<ProposalDto> = {}) =>
  proposal({ nodeId: r.ids()[i]!, baseHeads: r.heads(), beforeText: r.text(i), proposedText: `${r.text(i)}!`, ...over });

describe("staleness is computed, from both conditions", () => {
  it("heads differ -> stale (heads_changed); node text differs with equal heads -> stale (node_text_changed)", () => {
    const p = { baseHeads: ["a"], beforeText: "x" };
    expect(staleness(p, ["a"], "x")).toBeNull();
    expect(staleness(p, ["a", "b"], "x")).toBe("heads_changed");
    expect(staleness(p, ["a"], "y")).toBe("node_text_changed");
    expect(staleness(p, ["a"], null)).toBe("node_text_changed");
    expect(staleness(p, ["b"], "y")).toBe("heads_changed"); // both: heads are reported first
    expect(staleness({ baseHeads: ["a", "b"], beforeText: "x" }, ["b", "a"], "x")).toBeNull(); // order does not matter
  });

  it("a resolved proposal is never stale", () => {
    const base = proposal({ baseHeads: ["a"], beforeText: "x" });
    for (const resolution of ["accepted", "modified", "dismissed"] as const) {
      expect(proposalState({ ...base, resolution }, ["zzz"], null).kind).toBe(resolution);
    }
  });
});

describe("a card's controls follow from its state", () => {
  it("a fresh proposal: Accept, Modify, Dismiss", () => {
    const r = rig("the quick fox\n\nsecond");
    const m = buildMargin(input(r, { proposals: [fresh(r, 0)] }));
    const c = m.cards[0] as ProposalCard;
    expect(c.state).toEqual({ kind: "pending" });
    expect(controls(c)).toEqual(["accept", "modify", "dismiss"]);
  });

  it("a stale proposal (heads moved): exactly ONE control, Recompute", () => {
    const r = rig("the quick fox\n\nsecond");
    const p = fresh(r, 0);
    r.peer.port.dispatch({ changes: { from: r.ref.doc.body.length, insert: "!" } }); // typing elsewhere moves the heads
    const c = buildMargin(input(r, { proposals: [p] })).cards[0] as ProposalCard;
    expect(c.state).toEqual({ kind: "stale", reason: "heads_changed" });
    expect(controls(c)).toEqual(["recompute"]);
  });

  it("a stale proposal (node text changed, heads as stored): exactly ONE control, Recompute", () => {
    const r = rig("the quick fox\n\nsecond");
    const p = fresh(r, 0, { beforeText: "an older reading of the paragraph" });
    const c = buildMargin(input(r, { proposals: [p] })).cards[0] as ProposalCard;
    expect(c.state).toEqual({ kind: "stale", reason: "node_text_changed" });
    expect(controls(c)).toEqual(["recompute"]);
  });

  it("resolved proposals carry no controls and are history; each says which resolution it had", () => {
    const r = rig("the quick fox");
    for (const resolution of ["accepted", "modified", "dismissed"] as const) {
      const p = fresh(r, 0, { resolution, resolvedMs: 1, ...(resolution === "modified" ? { finalText: "other" } : {}) });
      const hidden = buildMargin(input(r, { proposals: [p] }));
      expect([hidden.cards.length, hidden.hiddenCount, hidden.total]).toEqual([0, 1, 1]);
      const shown = buildMargin(input(r, { proposals: [p], showHistory: true })).cards[0] as ProposalCard;
      expect(shown.state.kind).toBe(resolution);
      expect(controls(shown)).toEqual([]);
    }
  });

  it("a stale proposal that was recomputed is history, with no Recompute left on it", () => {
    const r = rig("the quick fox");
    const old = fresh(r, 0, { baseHeads: ["0".repeat(64)], supersededBy: "p_bbbbbbbbbbbb" });
    const neu = fresh(r, 0, { proposalId: "p_bbbbbbbbbbbb", createdMs: 200 });
    const m = buildMargin(input(r, { proposals: [old, neu] }));
    expect(m.cards.map((c) => c.key)).toEqual(["p_bbbbbbbbbbbb"]);
    expect(m.hiddenCount).toBe(1);
    const all = buildMargin(input(r, { proposals: [old, neu], showHistory: true }));
    const oldCard = all.cards.find((c) => c.key === old.proposalId) as ProposalCard;
    expect(controls(oldCard)).toEqual([]); // the stale row is still shown by history, but cannot be recomputed twice
    expect(oldCard.supersededBy).toBe("p_bbbbbbbbbbbb");
  });

  it("replay: every card is readable and none can be acted on", () => {
    const r = rig("the quick fox");
    const m = buildMargin(input(r, { proposals: [fresh(r, 0), fresh(r, 0, { proposalId: "p_cccccccccccc", baseHeads: ["f".repeat(64)] })], threads: [thread({ nodeId: r.ids()[0]! })], readOnly: true }));
    expect(m.cards).toHaveLength(3);
    for (const c of m.cards) expect(controls(c)).toEqual([]);
    expect((m.cards.find((c) => c.kind === "proposal" && c.key === "p_aaaaaaaaaaaa") as ProposalCard).state.kind).toBe("pending");
  });

  it("an empty margin is total 0 (the empty state), not an error", () => {
    const r = rig("alpha");
    expect(buildMargin(input(r))).toEqual({ cards: [], hiddenCount: 0, total: 0 });
  });
});

describe("a card lands on its paragraph, through splits and merges, or says it cannot", () => {
  it("shows the paragraph's current text and number, in document order", () => {
    const r = rig("first one\n\nsecond one\n\nthird one");
    const m = buildMargin(input(r, { proposals: [fresh(r, 2, { proposalId: "p_cccccccccccc" }), fresh(r, 0, { proposalId: "p_aaaaaaaaaaaa" })] }));
    expect(m.cards.map((c) => [c.anchor.paraNumber, c.anchor.text])).toEqual([[1, "first one"], [3, "third one"]]);
  });

  it("a split leaves the thread on the original node; the new half has none (the author moves it)", () => {
    const r = rig("alpha beta\n\nomega");
    const [orig] = r.ids();
    const t = thread({ nodeId: orig! });
    r.peer.port.dispatch({ changes: { from: 5, insert: "\n\n" } }); // "alpha" | " beta"
    const after = r.ids();
    expect(after).toHaveLength(3);
    expect(after).toContain(orig);
    const card = buildMargin(input(r, { threads: [t] })).cards[0] as ThreadCard;
    expect(card.anchor.status).toBe("live");
    expect(card.anchor.nodeId).toBe(orig);
    const newHalf = after.find((id) => id !== orig && plainAnchors(r.ref.doc)[id]?.parent === orig)!;
    expect(newHalf).toBeTruthy();
    expect(card.anchor.nodeId).not.toBe(newHalf);
    // The author's own act: move it to the cursor's paragraph, offered only when the cursor is somewhere else.
    expect(controls(buildMargin(input(r, { threads: [t], cursorNodeId: newHalf })).cards[0]!)).toEqual(["reply", "resolve", "move"]);
    expect(controls(buildMargin(input(r, { threads: [t], cursorNodeId: orig! })).cards[0]!)).toEqual(["reply", "resolve"]);
  });

  it("a proposal on a paragraph that was split is stale, and its card still lands on the paragraph that kept the id", () => {
    const r = rig("alpha beta\n\nomega");
    const p = fresh(r, 0);
    r.peer.port.dispatch({ changes: { from: 5, insert: "\n\n" } });
    const c = buildMargin(input(r, { proposals: [p] })).cards[0] as ProposalCard;
    expect(c.state.kind).toBe("stale");
    expect(c.anchor.status).toBe("live");
    expect(c.anchor.text).toBe("alpha");
    expect(controls(c)).toEqual(["recompute"]);
  });

  it("a merge takes the card to the survivor and says so; the proposal is stale", () => {
    const r = rig("alpha\n\nomega");
    const [a, b] = r.ids();
    const p = fresh(r, 1);
    // Backspace-join: delete the blank line between them.
    r.peer.port.dispatch({ changes: { from: 5, to: 7, insert: "" } });
    expect(r.ids()).toHaveLength(1);
    const c = buildMargin(input(r, { proposals: [p], threads: [thread({ nodeId: b! })] }));
    for (const card of c.cards) {
      expect(card.anchor.status).toBe("live");
      expect(card.anchor.nodeId).toBe(a);
      expect(card.anchor.followedMerge).toBe(true);
      expect(card.anchor.note).toMatch(/merged into ¶1/);
    }
    expect((c.cards.find((x) => x.kind === "proposal") as ProposalCard).state.kind).toBe("stale");
  });

  it("a deleted paragraph is reported as deleted, never re-anchored to whatever sits there now", () => {
    const r = rig("alpha\n\nomega\n\nlast");
    const [, b] = r.ids();
    const t = thread({ nodeId: b! });
    r.peer.port.dispatch({ changes: { from: 7, to: 14, insert: "" } }); // "omega\n\n" is gone whole
    const c = buildMargin(input(r, { threads: [t] })).cards[0] as ThreadCard;
    expect(plainAnchors(r.ref.doc)[b!]?.end?.kind).toBe("deleted");
    expect(c.anchor).toMatchObject({ status: "deleted", nodeId: null, paraNumber: null, text: null });
    expect(c.anchor.note).toMatch(/deleted/);
  });

  it("an unknown node is 'unknown', not a guess; a merge cycle in bad data terminates", () => {
    const r = rig("alpha");
    expect(buildMargin(input(r, { threads: [thread({ nodeId: "n_zzzzzzzzzzzz" })] })).cards[0]!.anchor.status).toBe("unknown");
    const loop = { n_a: { born: "init", end: { kind: "merged" as const, into: "n_b" } }, n_b: { born: "init", end: { kind: "merged" as const, into: "n_a" } } };
    expect(resolveHome("n_a", loop as never, new Set())).toEqual({ status: "unknown" });
  });
});

describe("threads", () => {
  it("open: reply and resolve; resolved: reopen and history", () => {
    const r = rig("alpha");
    const open = thread({ nodeId: r.ids()[0]! });
    const done = thread({ threadId: "t_bbbbbbbbbbbb", nodeId: r.ids()[0]!, status: "resolved" });
    const m = buildMargin(input(r, { threads: [open, done], showHistory: true }));
    expect(m.cards.map((c) => [c.key, c.history, controls(c)])).toEqual([
      ["t_aaaaaaaaaaaa", false, ["reply", "resolve"]],
      ["t_bbbbbbbbbbbb", true, ["reopen"]],
    ]);
    expect(buildMargin(input(r, { threads: [open, done] })).hiddenCount).toBe(1);
  });
});

describe("the Modify diff", () => {
  it("diffWords marks exactly what changed and joins back to both texts", () => {
    const parts = diffWords("the quick fox jumps", "the slow fox jumps high");
    expect(parts.filter((p) => p.kind === "del").map((p) => p.text.trim())).toEqual(["quick"]);
    expect(parts.filter((p) => p.kind === "ins").map((p) => p.text.trim())).toEqual(["slow", "high"]);
    expect(parts.filter((p) => p.kind !== "ins").map((p) => p.text).join("")).toBe("the quick fox jumps");
    expect(parts.filter((p) => p.kind !== "del").map((p) => p.text).join("")).toBe("the slow fox jumps high");
    expect(diffWords("same", "same")).toEqual([{ kind: "same", text: "same" }]);
  });

  it("spanDiff never cuts a surrogate pair", () => {
    const d = spanDiff("a𝒳b", "a𝒴b");
    expect(d.removed).toBe("𝒳");
    expect(d.inserted).toBe("𝒴");
    expect(d.prefix + d.suffix + d.removed.length).toBe("a𝒳b".length);
  });
});
