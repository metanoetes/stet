// @vitest-environment jsdom
// The Milestones (L3) zoom level and Ghost View's wiring into the app (Phase 3 slice C).
//   * Scrubber alone: three zoom levels with milestones, only L1/L2 without, never an empty rail or an error.
//   * The whole app over a fake Tauri bridge: a milestone click scrubs the editor to its tx_first in the existing
//     read-only replay AND opens Ghost View; returning restores editing; nothing is appended on the way.
import { EditorView } from "@codemirror/view";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { CLASSIFICATIONS } from "../core/lineage/ghost";
import type { LineageForNodeDto, LineageMilestoneDto, ParagraphMarkDto } from "../core/lineage/ghost";
import { nodeDotLines } from "../editor/gutter";
import { encodeDocFrame } from "../storage/frame";
import { createMemoryStorage } from "../storage/memory";
import type { EventsBatch } from "../storage/port";
import { createTauriStorage } from "../storage/tauri";
import type { InvokeFn } from "../storage/tauri";
import { App } from "./App";
import { Scrubber } from "./Scrubber";
import type { ScrubberProps } from "./Scrubber";

const AGENT_A = "b".repeat(64);

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

afterEach(() => {
  vi.useRealTimers();
});

async function flushAsync(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 12; i++) await Promise.resolve();
  });
}

async function waitForEditor(host: HTMLElement): Promise<EditorView> {
  for (let i = 0; i < 60; i++) {
    const cm = host.querySelector(".cm-editor") as HTMLElement | null;
    const view = cm ? EditorView.findFromDOM(cm) : null;
    if (view) return view;
    await new Promise((r) => setTimeout(r, 15));
  }
  throw new Error("EditorView did not mount in time");
}

const q = (host: HTMLElement, id: string) => host.querySelector<HTMLElement>(`[data-testid=${id}]`);
const click = async (el: HTMLElement | null) => {
  expect(el, "element to click").not.toBeNull();
  await act(async () => el!.click());
};

// ---------------------------------------------------------------------------------------------------------------------
// the Scrubber on its own

function milestone(lineageId: string, txFirst: number, classification: LineageMilestoneDto["classification"], over: Partial<LineageMilestoneDto> = {}): LineageMilestoneDto {
  return { lineageId, nodeId: "n_aaaaaaaaaaaa", txFirst, classification, highFriction: false, ...over };
}

async function renderScrubber(props: Partial<ScrubberProps> = {}) {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  const zooms: string[] = [];
  const picks: LineageMilestoneDto[] = [];
  const txs: (number | null)[] = [];
  const full: ScrubberProps = {
    zoom: "l1",
    onZoomChange: (z) => zooms.push(z),
    points: [],
    bursts: [],
    replayTxId: null,
    onSelectTx: (t) => txs.push(t),
    onSelectMilestone: (m) => picks.push(m),
    ...props,
  };
  await act(async () => root.render(createElement(Scrubber, full)));
  return { host, zooms, picks, txs, unmount: async () => { await act(async () => root.unmount()); host.remove(); } };
}

describe("Scrubber: the three zoom levels", () => {
  it("with milestones: Keystrokes (L1), Bursts (L2) and Milestones (L3), exact labels, one pressed", async () => {
    const { host, zooms, unmount } = await renderScrubber({ milestones: [milestone("lin_1", 5, "refinement")], zoom: "l3" });
    expect(q(host, "zoom-l1")!.textContent).toBe("Keystrokes (L1)");
    expect(q(host, "zoom-l2")!.textContent).toBe("Bursts (L2)");
    expect(q(host, "zoom-l3")!.textContent).toBe("Milestones (L3)");
    expect(["zoom-l1", "zoom-l2", "zoom-l3"].map((id) => q(host, id)!.getAttribute("aria-pressed"))).toEqual(["false", "false", "true"]);
    expect(q(host, "track-l3")).not.toBeNull();
    expect(q(host, "track-l1")).toBeNull();
    await click(q(host, "zoom-l1"));
    await click(q(host, "zoom-l2"));
    await click(q(host, "zoom-l3"));
    expect(zooms).toEqual(["l1", "l2", "l3"]);
    await unmount();
  });

  it("with NO milestones: only L1 and L2 exist, no L3 button, no L3 rail, no error", async () => {
    for (const milestones of [undefined, []] as const) {
      const { host, zooms, unmount } = await renderScrubber(milestones ? { milestones } : {});
      expect(host.querySelectorAll(".scrubber-zoom button")).toHaveLength(2);
      expect(q(host, "zoom-l1")).not.toBeNull();
      expect(q(host, "zoom-l2")).not.toBeNull();
      expect(q(host, "zoom-l3")).toBeNull();
      expect(q(host, "track-l3")).toBeNull();
      expect(host.querySelector("[role=alert]")).toBeNull();
      expect(host.textContent).not.toMatch(/Milestones/);
      // L1 and L2 still work.
      await click(q(host, "zoom-l2"));
      expect(zooms).toEqual(["l2"]);
      await unmount();
    }
  });

  it("asking for L3 with nothing to show falls back to the L1 track rather than drawing an empty rail", async () => {
    const { host, unmount } = await renderScrubber({ zoom: "l3", milestones: [] });
    expect(q(host, "track-l1")).not.toBeNull();
    expect(q(host, "track-l3")).toBeNull();
    expect(q(host, "zoom-l1")!.getAttribute("aria-pressed")).toBe("true");
    await unmount();
  });

  it("with no milestones the L2 rail still renders its bursts and its honest empty line", async () => {
    const a = await renderScrubber({ zoom: "l2" });
    expect(q(a.host, "scrubber-empty-l2")!.textContent).toBe("No closed bursts yet");
    await a.unmount();
  });

  it("markers are placed in tx_first order whatever order they arrive in", async () => {
    const { host, unmount } = await renderScrubber({
      zoom: "l3",
      milestones: [milestone("lin_c", 30, "tone_shift"), milestone("lin_a", 4, "refinement"), milestone("lin_b", 4, "ai_rejection"), milestone("lin_d", 12, "structural_cut")],
    });
    const order = [...host.querySelectorAll<HTMLElement>("[data-testid^=milestone-lin_]")].filter((e) => e.dataset["txFirst"]).map((e) => [e.dataset["txFirst"], e.getAttribute("data-testid")]);
    expect(order).toEqual([["4", "milestone-lin_a"], ["4", "milestone-lin_b"], ["12", "milestone-lin_d"], ["30", "milestone-lin_c"]]);
    await unmount();
  });

  it("classification is visible without clicking and without colour: a distinct glyph AND a word on every marker", async () => {
    const ms = CLASSIFICATIONS.map((c, i) => milestone(`lin_${i}`, i + 1, c));
    const { host, unmount } = await renderScrubber({ zoom: "l3", milestones: ms });
    const glyphs = ms.map((m) => q(host, `milestone-glyph-${m.lineageId}`)!.textContent);
    expect(new Set(glyphs).size).toBe(CLASSIFICATIONS.length);
    for (const g of glyphs) expect(g!.length).toBeGreaterThan(0);
    const labels = ms.map((m) => q(host, `milestone-${m.lineageId}`)!.textContent!);
    expect(labels[0]).toMatch(/Refinement/);
    expect(labels[1]).toMatch(/Tone shift/);
    expect(labels[2]).toMatch(/Abandoned branch/);
    expect(labels[3]).toMatch(/AI rejection/);
    expect(labels[4]).toMatch(/Structural cut/);
    // The accessible name carries the classification too, and the data attribute is for tests and styling hooks.
    expect(q(host, "milestone-lin_3")!.getAttribute("aria-label")).toMatch(/AI rejection/);
    expect(q(host, "milestone-lin_3")!.dataset["classification"]).toBe("ai_rejection");
    await unmount();
  });

  it("flags a high-friction milestone in words, and not a calm one", async () => {
    const { host, unmount } = await renderScrubber({ zoom: "l3", milestones: [milestone("lin_hot", 3, "tone_shift", { highFriction: true }), milestone("lin_calm", 9, "tone_shift")] });
    expect(q(host, "milestone-friction-lin_hot")!.textContent).toBe("High friction");
    expect(q(host, "milestone-lin_hot")!.dataset["highFriction"]).toBe("true");
    expect(q(host, "milestone-lin_hot")!.getAttribute("aria-label")).toMatch(/high friction/);
    expect(q(host, "milestone-friction-lin_calm")).toBeNull();
    expect(q(host, "milestone-lin_calm")!.dataset["highFriction"]).toBe("false");
    await unmount();
  });

  it("choosing a milestone reports the milestone (the host scrubs and opens Ghost View); it does not itself seek or write", async () => {
    const m = milestone("lin_x", 17, "refinement", { nodeId: "n_bbbbbbbbbbbb" });
    const { host, picks, txs, unmount } = await renderScrubber({ zoom: "l3", milestones: [m], selectedMilestoneId: null });
    await click(q(host, "milestone-lin_x"));
    expect(picks).toEqual([m]);
    expect(txs).toEqual([]);
    await unmount();
    const sel = await renderScrubber({ zoom: "l3", milestones: [m], selectedMilestoneId: "lin_x", replayTxId: 17 });
    expect(q(sel.host, "milestone-lin_x")!.getAttribute("aria-pressed")).toBe("true");
    await sel.unmount();
  });
});

// ---------------------------------------------------------------------------------------------------------------------
// the whole app over a fake bridge

interface Bridge {
  invoke: InvokeFn;
  changes: Uint8Array[];
  batches: EventsBatch[];
  commands: string[];
  data: { milestones: LineageMilestoneDto[]; marks: ParagraphMarkDto[]; byNode: Map<string, LineageForNodeDto>; configs: unknown[] };
}

function bridge(): Bridge {
  let commitSeq = 0;
  const b: Bridge = {
    changes: [],
    batches: [],
    commands: [],
    data: { milestones: [], marks: [], byNode: new Map(), configs: [] },
    invoke: (async (cmd: string, args?: unknown) => {
      b.commands.push(cmd);
      switch (cmd) {
        case "identity_status":
          return { humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID };
        case "load_doc": {
          const frame = encodeDocFrame(null, b.changes);
          return frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength);
        }
        case "append_change":
          b.changes.push(new Uint8Array(args as Uint8Array));
          return { commitSeq: ++commitSeq };
        case "append_events":
          b.batches.push((args as { batch: EventsBatch }).batch);
          return { commitSeq: ++commitSeq };
        case "l2_bursts":
          return [];
        case "lineage_index":
          return b.data.milestones;
        case "lineage_paragraph_map":
          return b.data.marks;
        case "lineage_for_node": {
          const nodeId = (args as { nodeId: string }).nodeId;
          return b.data.byNode.get(nodeId) ?? { nodeId, lineage: [], nodes: [] };
        }
        case "model_configs":
          return b.data.configs;
        default:
          throw new Error(`unexpected invoke command: ${cmd}`);
      }
    }) as InvokeFn,
  };
  return b;
}

const WRITES = ["append_change", "append_events", "model_set_config", "model_set_key", "taste_set_trait_state", "taste_reset", "taste_add_rule", "doc_set_taste_scope"];

describe("a milestone click: scrub + Ghost View, read-only, and back", () => {
  it("replays the editor to tx_first, opens Ghost View on the paragraph, returns to an editable frontier, and appends nothing on the way", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const br = bridge();
    const storage = createTauriStorage(br.invoke);
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    await act(async () => root.render(createElement(App, { storage })));
    const view = await waitForEditor(host);
    await flushAsync();

    // tx 1 "Draft opening.", tx 2 the paragraph break, tx 3 the second paragraph, tx 4 a big cut inside it.
    await act(async () => view.dispatch({ changes: { from: 0, insert: "Draft opening." } }));
    await act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: "\n\n" } }));
    await act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: "An overwritten second paragraph with excess words." } }));
    const cutFrom = view.state.doc.toString().indexOf(" paragraph with excess words");
    await act(async () => view.dispatch({ changes: { from: cutFrom, to: view.state.doc.length - 1, insert: "" } }));
    await flushAsync();
    const frontierText = view.state.doc.toString();
    expect(frontierText).toBe("Draft opening.\n\nAn overwritten second.");

    // No milestones yet: the scrubber is exactly L1 + L2.
    expect(q(host, "zoom-l3")).toBeNull();

    const [p1, p2] = nodeDotLines(view.state).map((d) => d.id) as [string, string];
    // The extractor (out of band) has now written lineage for paragraph 2; the pane notices on its next look.
    br.data.milestones = [
      { lineageId: "lin_3_4_1", nodeId: p2, txFirst: 3, classification: "structural_cut", highFriction: true },
      { lineageId: "lin_1_1_1", nodeId: p1, txFirst: 1, classification: "refinement", highFriction: false },
    ];
    br.data.marks = [
      { nodeId: p1, lineageCount: 1, lastClassification: "refinement" },
      { nodeId: p2, lineageCount: 1, lastClassification: "structural_cut" },
    ];
    br.data.configs = [{ configId: "background", kind: "ollama", baseUrl: null, modelId: "llama3.2:latest", enabled: true, updatedMs: 1, keyPresent: false }];
    br.data.byNode.set(p2, {
      nodeId: p2,
      lineage: [
        {
          lineageId: "lin_3_4_1",
          nodeId: p2,
          txRange: [3, 4],
          classification: "structural_cut",
          beforeState: "An overwritten second paragraph with excess words.",
          afterState: "An overwritten second.",
          inferredIntent: "Cut the padding to keep the sentence short.",
          aiInvolvement: "none",
          modelId: "llama3.2:latest",
          createdMs: 1,
        },
      ],
      // As Rust answers: the paragraph first, then the paragraph it was split from (the walk includes the parent).
      nodes: [
        { nodeId: p2, witness: "alive", bornKind: "split", bornTx: 2, parentId: p1, splitFrom: p1, mergedInto: null, endTx: null, lineageCount: 1 },
        { nodeId: p1, witness: "alive", bornKind: "init", bornTx: 0, parentId: null, splitFrom: null, mergedInto: null, endTx: null, lineageCount: 0 },
      ],
    });
    await act(async () => {
      vi.advanceTimersByTime(10_000);
    });
    await flushAsync();

    // The L3 level appears; the gutter marks p2 and p1 as having history.
    expect(q(host, "zoom-l3")!.textContent).toBe("Milestones (L3)");
    const dot2 = host.querySelector<HTMLElement>(`.cm-node-dot[data-node="${p2}"]`)!;
    expect(dot2.classList.contains("cm-node-dot--history")).toBe(true);
    expect(dot2.textContent).toBe("✂");

    const writesBefore = { changes: br.changes.length, batches: br.batches.length };
    const commandsBefore = br.commands.length;
    expect(writesBefore).toEqual({ changes: 5, batches: 4 }); // genesis + 4 edits; 4 event batches

    await click(q(host, "zoom-l3"));
    const order = [...host.querySelectorAll<HTMLElement>("[data-testid^=milestone-lin_]")].filter((e) => e.dataset["txFirst"]).map((e) => e.dataset["txFirst"]);
    expect(order).toEqual(["1", "3"]);

    // ---- the click: replay to tx 3 AND Ghost View on p2 ---------------------------------------------------------
    expect(q(host, "ghost-view")).toBeNull();
    await click(q(host, "milestone-lin_3_4_1"));
    await flushAsync();

    expect(view.state.doc.toString()).toBe("Draft opening.\n\nAn overwritten second paragraph with excess words.");
    expect(view.state.readOnly).toBe(true);
    expect(q(host, "status-badge")!.textContent).toBe("Replaying tx #3 (read-only)");
    expect(q(host, "milestone-lin_3_4_1")!.getAttribute("aria-pressed")).toBe("true");

    const ghost = q(host, "ghost-view")!;
    expect(ghost.dataset["nodeId"]).toBe(p2);
    expect(ghost.dataset["state"]).toBe("history");
    expect(q(host, "ghost-before")!.textContent).toBe("An overwritten second paragraph with excess words.");
    expect(q(host, "ghost-after")!.textContent).toBe("An overwritten second.");
    expect(q(host, "ghost-intent")!.textContent).toBe("Cut the padding to keep the sentence short.");
    expect(q(host, "ghost-classification")!.textContent).toMatch(/Structural cut · tx #3–#4/);
    // "Now" is the LIVE paragraph, not the replayed one.
    expect(q(host, "ghost-now")!.textContent).toContain("An overwritten second.");
    expect(q(host, "ghost-now")!.textContent).not.toContain("excess words");
    expect(q(host, "ghost-chain-" + p1)!.dataset["role"]).toBe("ancestor"); // split from p1: what became what

    // Paging inside Ghost View while replaying.
    expect(q(host, "ghost-page")!.textContent).toBe("Entry 1 of 1");

    // The editor is still strictly read-only mid-replay.
    await act(async () => view.dispatch({ changes: { from: 0, insert: "ILLEGAL " } }));
    expect(view.state.doc.toString()).toBe("Draft opening.\n\nAn overwritten second paragraph with excess words.");

    // ---- back to the frontier ----------------------------------------------------------------------------------
    await click(q(host, "return-frontier"));
    expect(view.state.doc.toString()).toBe(frontierText);
    expect(view.state.readOnly).toBe(false);
    expect(host.querySelector(".cm-content")!.getAttribute("contenteditable")).toBe("true");
    expect(q(host, "status-badge")!.textContent).toBe("Saved to this device");
    expect(q(host, "milestone-lin_3_4_1")!.getAttribute("aria-pressed")).toBe("false"); // un-selected; the panel may stay open

    await click(q(host, "ghost-close"));
    expect(q(host, "ghost-view")).toBeNull();

    // Nothing was appended by any of that, and every command Ghost View used was one of the three reads or the settings read.
    expect({ changes: br.changes.length, batches: br.batches.length }).toEqual(writesBefore);
    const used = new Set(br.commands.slice(commandsBefore));
    for (const w of WRITES) expect(used.has(w), `${w} must not be called`).toBe(false);
    expect([...used].every((c) => ["lineage_for_node", "lineage_index", "lineage_paragraph_map", "model_configs", "l2_bursts"].includes(c))).toBe(true);
    expect(used.has("lineage_for_node")).toBe(true);

    // Editing is genuinely back: a keystroke is appended again.
    await act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: " Back live." } }));
    await flushAsync();
    expect(view.state.doc.toString()).toBe(frontierText + " Back live.");
    expect(br.changes.length).toBe(writesBefore.changes + 1);
    expect(br.batches.length).toBe(writesBefore.batches + 1);

    // ---- a gutter dot opens Ghost View too, including the paragraph with no history ------------------------------
    br.data.byNode.delete(p1);
    host.querySelector<HTMLElement>(`.cm-node-dot[data-node="${p1}"]`)!.click();
    await flushAsync();
    expect(q(host, "ghost-view")!.dataset["nodeId"]).toBe(p1);
    const writesAfterGutter = { changes: br.changes.length, batches: br.batches.length };
    expect(writesAfterGutter).toEqual({ changes: writesBefore.changes + 1, batches: writesBefore.batches + 1 });

    await act(async () => root.unmount());
    host.remove();
  });

  it("a fresh document with no AI: no L3 level, no error, L1 and L2 work, and a gutter dot says 'No AI configured' (browser build)", async () => {
    const mem = createMemoryStorage();
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    await act(async () => root.render(createElement(App, { storage: mem })));
    const view = await waitForEditor(host);
    await flushAsync();
    await act(async () => view.dispatch({ changes: { from: 0, insert: "Alpha." } }));
    await act(async () => view.dispatch({ changes: { from: view.state.doc.length, insert: " Beta." } }));

    expect(q(host, "zoom-l1")).not.toBeNull();
    expect(q(host, "zoom-l2")).not.toBeNull();
    expect(q(host, "zoom-l3")).toBeNull();
    expect(host.querySelector("[role=alert]")).toBeNull();
    await click(q(host, "zoom-l2"));
    await flushAsync();
    expect(q(host, "scrubber-empty-l2")).not.toBeNull();
    await click(q(host, "zoom-l1"));
    await click(q(host, "keystroke-1"));
    expect(view.state.doc.toString()).toBe("Alpha.");
    await click(q(host, "return-frontier"));
    expect(view.state.readOnly).toBe(false);

    const [p1] = nodeDotLines(view.state).map((d) => d.id);
    const dot = host.querySelector<HTMLElement>(`.cm-node-dot[data-node="${p1}"]`)!;
    expect(dot.classList.contains("cm-node-dot--history")).toBe(false); // anchored only
    dot.click();
    await flushAsync();
    expect(q(host, "ghost-view")!.dataset["state"]).toBe("no_ai");
    expect(q(host, "ghost-empty-no-ai")).not.toBeNull();
    expect(q(host, "ghost-now")!.textContent).toContain("Alpha. Beta."); // the live paragraph, from the frontier
    await click(q(host, "ghost-close"));
    expect(q(host, "ghost-view")).toBeNull();
    expect(mem.writes).toBe(0);

    await act(async () => root.unmount());
    host.remove();
  });
});
