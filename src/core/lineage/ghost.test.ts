// The pure side of Ghost View: which situation applies, what the chain says, and that a gone paragraph is never
// presented as present. No DOM here (the panel's own tests are `app/ghost.test.ts`).
import * as fs from "node:fs";
import { describe, expect, it } from "vitest";
import {
  aiStateOf,
  buildGhostModel,
  CLASSIFICATIONS,
  classificationGlyph,
  classificationLabel,
  involvementSentence,
  paragraphName,
  snippet,
} from "./ghost";
import type { LineageForNodeDto, LineageNodeDto, LineageRowDto } from "./ghost";

const A = "n_aaaaaaaaaaaa";
const B = "n_bbbbbbbbbbbb";
const C = "n_cccccccccccc";
const D = "n_dddddddddddd";

function node(nodeId: string, over: Partial<LineageNodeDto> = {}): LineageNodeDto {
  return { nodeId, witness: "alive", bornKind: "init", bornTx: 0, parentId: null, splitFrom: null, mergedInto: null, endTx: null, lineageCount: 0, ...over };
}

function row(nodeId: string, tx: number, over: Partial<LineageRowDto> = {}): LineageRowDto {
  return {
    lineageId: `lin_${tx}_${tx}_1`,
    nodeId,
    txRange: [tx, tx],
    classification: "refinement",
    beforeState: `before ${tx}`,
    afterState: `after ${tx}`,
    inferredIntent: `intent ${tx}`,
    aiInvolvement: "none",
    modelId: "llama3.2:latest",
    createdMs: 1,
    ...over,
  };
}

describe("classification is a shape and a word, never a colour", () => {
  it("every classification has its own glyph and its own label", () => {
    expect(new Set(CLASSIFICATIONS.map(classificationGlyph)).size).toBe(CLASSIFICATIONS.length);
    expect(new Set(CLASSIFICATIONS.map(classificationLabel)).size).toBe(CLASSIFICATIONS.length);
    for (const c of CLASSIFICATIONS) {
      expect(classificationGlyph(c).length).toBeGreaterThan(0);
      expect(classificationGlyph(c)).not.toBe("•");
    }
  });

  it("an unknown classification (a future vocabulary) still gets a visible glyph and its own name", () => {
    expect(classificationGlyph("something_new")).toBe("•");
    expect(classificationLabel("something_new")).toBe("something_new");
  });

  it("says something about AI involvement only when there was some", () => {
    expect(involvementSentence("none")).toBeNull();
    expect(involvementSentence("modified_ai_suggestion")).toMatch(/edited an AI suggestion/);
    expect(involvementSentence("not_a_value")).toBeNull();
  });
});

describe("aiStateOf: is there a model to run the lineage layer?", () => {
  const bg = (over: Partial<{ kind: string; modelId: string; enabled: boolean; keyPresent: boolean; configId: string }> = {}) => ({
    configId: "background",
    kind: "ollama",
    modelId: "llama3.2:latest",
    enabled: true,
    keyPresent: false,
    ...over,
  });

  it("unreadable Settings are 'unknown', not 'not configured'", () => {
    expect(aiStateOf(null)).toBe("unknown");
  });

  it("nothing, off, or no model named is not configured", () => {
    expect(aiStateOf([])).toBe("not_configured");
    expect(aiStateOf([bg({ enabled: false })])).toBe("not_configured");
    expect(aiStateOf([bg({ modelId: "   " })])).toBe("not_configured");
  });

  it("only the Background slot counts: a switched-on Main Agent does not run the lineage layer", () => {
    expect(aiStateOf([bg({ configId: "agent" })])).toBe("not_configured");
    expect(aiStateOf([bg({ enabled: false }), bg({ configId: "agent" })])).toBe("not_configured");
  });

  it("a local model needs no key; a cloud one does", () => {
    expect(aiStateOf([bg()])).toBe("ready");
    expect(aiStateOf([bg({ kind: "anthropic" })])).toBe("not_configured");
    expect(aiStateOf([bg({ kind: "anthropic", keyPresent: true })])).toBe("ready");
    expect(aiStateOf([bg({ kind: "unheard-of" })])).toBe("not_configured");
  });
});

describe("buildGhostModel: the four situations", () => {
  const empty: LineageForNodeDto = { nodeId: A, lineage: [], nodes: [node(A)] };

  it("nothing recorded and a model configured: 'no history yet'", () => {
    expect(buildGhostModel(empty, "ready").state).toEqual({ kind: "no_history" });
    expect(buildGhostModel(empty, "unknown").state).toEqual({ kind: "no_history" });
  });

  it("nothing recorded and no model configured: 'no AI configured', and it wins over 'no history'", () => {
    expect(buildGhostModel(empty, "not_configured").state).toEqual({ kind: "no_ai" });
  });

  it("an answer with no paragraph at all is still one of the four, never undefined", () => {
    const m = buildGhostModel({ nodeId: A, lineage: [], nodes: [] }, "ready");
    expect(m.state).toEqual({ kind: "no_history" });
    expect(m.subject).toBeNull();
    expect(m.chain).toEqual([]);
    expect(m.textGone).toBe(false);
  });

  it("a split child with no rows of its own, whose parent has history: 'split_from', parent's rows kept", () => {
    const dto: LineageForNodeDto = {
      nodeId: B,
      lineage: [row(A, 3), row(A, 5)],
      nodes: [node(B, { bornKind: "split", parentId: A, splitFrom: A }), node(A, { lineageCount: 2 })],
    };
    const m = buildGhostModel(dto, "not_configured"); // even with AI now off: the parent's history is real
    expect(m.state).toEqual({ kind: "split_from", parentId: A });
    expect(m.entries.map((e) => [e.row.nodeId, e.own, e.relation])).toEqual([
      [A, false, "split_from"],
      [A, false, "split_from"],
    ]);
  });

  it("a split child WITH rows of its own is plain history, its parent's rows marked inherited", () => {
    const dto: LineageForNodeDto = {
      nodeId: B,
      lineage: [row(A, 3), row(B, 7)],
      nodes: [node(B, { bornKind: "split", parentId: A, splitFrom: A, lineageCount: 1 }), node(A, { lineageCount: 1 })],
    };
    const m = buildGhostModel(dto, "ready");
    expect(m.state).toEqual({ kind: "history" });
    expect(m.entries.map((e) => [e.own, e.relation])).toEqual([
      [false, "split_from"],
      [true, "this"],
    ]);
  });

  it("a split child whose parent has no history either is not 'split_from' (there is nothing to show): it is an empty state", () => {
    const dto: LineageForNodeDto = { nodeId: B, lineage: [], nodes: [node(B, { bornKind: "split", parentId: A, splitFrom: A }), node(A)] };
    expect(buildGhostModel(dto, "ready").state).toEqual({ kind: "no_history" });
    expect(buildGhostModel(dto, "not_configured").state).toEqual({ kind: "no_ai" });
    // ... and the chain still says where it came from.
    expect(buildGhostModel(dto, "ready").chain.map((l) => [l.nodeId, l.role, l.edge])).toEqual([
      [A, "ancestor", null],
      [B, "this", "split into"],
    ]);
  });

  it("the paragraph's own history is 'history'", () => {
    const dto: LineageForNodeDto = { nodeId: A, lineage: [row(A, 3)], nodes: [node(A, { lineageCount: 1 })] };
    expect(buildGhostModel(dto, "not_configured").state).toEqual({ kind: "history" });
  });

  it("the four states are four different values", () => {
    const kinds = [
      buildGhostModel(empty, "ready").state.kind,
      buildGhostModel(empty, "not_configured").state.kind,
      buildGhostModel({ nodeId: B, lineage: [row(A, 3)], nodes: [node(B, { bornKind: "split", parentId: A, splitFrom: A }), node(A)] }, "ready").state.kind,
      buildGhostModel({ nodeId: A, lineage: [row(A, 3)], nodes: [node(A)] }, "ready").state.kind,
    ];
    expect(new Set(kinds).size).toBe(4);
  });
});

describe("buildGhostModel: what became what, and a gone paragraph stays gone", () => {
  it("a paragraph merged into a survivor that was itself merged: the whole chain, with the edges named", () => {
    const dto: LineageForNodeDto = {
      nodeId: C,
      lineage: [row(C, 4), row(B, 6), row(D, 9)],
      nodes: [
        node(C, { witness: "merged_into", mergedInto: B, endTx: 7, lineageCount: 1 }),
        node(B, { witness: "merged_into", mergedInto: D, endTx: 10, lineageCount: 1 }),
        node(D, { lineageCount: 1 }),
      ],
    };
    const m = buildGhostModel(dto, "ready");
    expect(m.chain.map((l) => [l.nodeId, l.role, l.witness, l.edge])).toEqual([
      [C, "this", "merged_into", null],
      [B, "successor", "merged_into", "merged into"],
      [D, "successor", "alive", "merged into"],
    ]);
    expect(m.entries.map((e) => e.relation)).toEqual(["this", "became", "became"]);
    expect(m.textGone).toBe(true);
    expect(m.state).toEqual({ kind: "history" });
  });

  it("a deleted paragraph: text gone, a one-link chain, no neighbour attached", () => {
    const dto: LineageForNodeDto = { nodeId: A, lineage: [row(A, 3)], nodes: [node(A, { witness: "deleted", endTx: 8, lineageCount: 1 })] };
    const m = buildGhostModel(dto, "ready");
    expect(m.textGone).toBe(true);
    expect(m.chain).toHaveLength(1);
    expect(m.chain[0]).toMatchObject({ role: "this", witness: "deleted" });
  });

  it("an alive paragraph's text is not gone", () => {
    expect(buildGhostModel({ nodeId: A, lineage: [row(A, 3)], nodes: [node(A)] }, "ready").textGone).toBe(false);
  });

  it("a paragraph merged INTO the survivor hangs off the chain as 'absorbed'", () => {
    const dto: LineageForNodeDto = {
      nodeId: B,
      lineage: [row(C, 3), row(B, 5)],
      nodes: [node(B, { lineageCount: 1 }), node(C, { witness: "merged_into", mergedInto: B, endTx: 4, lineageCount: 1 })],
    };
    const m = buildGhostModel(dto, "ready");
    expect(m.chain.map((l) => [l.nodeId, l.role])).toEqual([[B, "this"], [C, "absorbed"]]);
    expect(m.entries.map((e) => e.relation)).toEqual(["absorbed", "this"]);
  });

  it("cycles in bad data do not loop forever", () => {
    const dto: LineageForNodeDto = {
      nodeId: A,
      lineage: [],
      nodes: [node(A, { parentId: B, witness: "merged_into", mergedInto: B }), node(B, { parentId: A, witness: "merged_into", mergedInto: A })],
    };
    expect(() => buildGhostModel(dto, "ready")).not.toThrow();
    const ids = buildGhostModel(dto, "ready").chain.map((l) => l.nodeId);
    expect(new Set(ids).size, "a paragraph is listed once even in a cycle (it is a React key)").toBe(ids.length);
  });
});

describe("naming a paragraph without resurrecting it", () => {
  it("uses the latest RECORDED text as a quoted snippet, else the id's tail", () => {
    expect(paragraphName(A, [row(A, 3, { afterState: "old" }), row(A, 9, { afterState: "the newest recorded words" })])).toBe("“the newest recorded words”");
    expect(paragraphName(A, [])).toBe("¶ …aaaa");
    expect(paragraphName(A, [row(B, 3)])).toBe("¶ …aaaa");
  });

  it("collapses whitespace and cuts long text with an ellipsis", () => {
    expect(snippet("  a\n\n b   c ")).toBe("a b c");
    expect(snippet("x".repeat(100), 10)).toBe("xxxxxxxxx…");
  });
});

describe("purity", () => {
  it("core/lineage/ghost.ts uses no clock, randomness, DOM, or import of anything but types", () => {
    const src = fs.readFileSync("src/core/lineage/ghost.ts", "utf8");
    const code = src.split("\n").filter((l) => !l.trim().startsWith("//")).join("\n");
    for (const banned of ["Date.now", "new Date", "Math.random", "performance.now", "document.", "window.", "invoke(", "import "]) {
      expect(code, `ghost.ts must not use ${banned}`).not.toContain(banned);
    }
  });
});
