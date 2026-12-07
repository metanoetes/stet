// @vitest-environment jsdom
// Ghost View (Phase 3 slice C): the three honest empty states are distinct and never blank, a split child still shows
// its parent's history, a gone paragraph is never resurrected, paging works, and the panel can only read.
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { LineageForNodeDto, LineageNodeDto, LineageRowDto } from "../core/lineage/ghost";
import { createMemoryStorage } from "../storage/memory";
import type { ModelConfigDto } from "../storage/port";
import { StorageError } from "../storage/port";
import { GHOST_COPY, GhostView } from "./GhostView";
import type { GhostReader, GhostViewProps } from "./GhostView";

const DOC = "d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0";
const A = "n_aaaaaaaaaaaa";
const B = "n_bbbbbbbbbbbb";
const C = "n_cccccccccccc";

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
});

const mounted: { host: HTMLElement; unmount: () => Promise<void> }[] = [];
afterEach(async () => {
  while (mounted.length) await mounted.pop()!.unmount();
});

function node(nodeId: string, over: Partial<LineageNodeDto> = {}): LineageNodeDto {
  return { nodeId, witness: "alive", bornKind: "init", bornTx: 0, parentId: null, splitFrom: null, mergedInto: null, endTx: null, lineageCount: 0, ...over };
}

function row(nodeId: string, tx: number, over: Partial<LineageRowDto> = {}): LineageRowDto {
  return {
    lineageId: `lin_${tx}_${tx + 1}_1`,
    nodeId,
    txRange: [tx, tx + 1],
    classification: "refinement",
    beforeState: `before-text-${tx}`,
    afterState: `after-text-${tx}`,
    inferredIntent: `intent-${tx}`,
    aiInvolvement: "none",
    modelId: "llama3.2:latest",
    createdMs: 1,
    ...over,
  };
}

function config(over: Partial<ModelConfigDto> = {}): ModelConfigDto {
  return { configId: "background", kind: "ollama", baseUrl: null, modelId: "llama3.2:latest", enabled: true, updatedMs: 1, keyPresent: false, ...over };
}

const AI_ON = [config()];
const AI_OFF: ModelConfigDto[] = [];

/** A reader that answers `dto` / `configs` and records every method the panel calls. */
function fakeReader(dto: LineageForNodeDto, configs: ModelConfigDto[] | Error = AI_ON) {
  const calls: string[] = [];
  const reader: GhostReader = {
    lineageForNode: async () => {
      calls.push("lineageForNode");
      return dto;
    },
    modelConfigs: async () => {
      calls.push("modelConfigs");
      if (configs instanceof Error) throw configs;
      return configs;
    },
  };
  return { reader, calls };
}

async function mount(props: Partial<GhostViewProps> & { reader: GhostReader }) {
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  const closes: number[] = [];
  const opened: string[] = [];
  const full: GhostViewProps = { docId: DOC, nodeId: A, onClose: () => closes.push(1), onOpenNode: (id) => opened.push(id), ...props };
  await act(async () => {
    root.render(createElement(GhostView, full));
  });
  await settle();
  mounted.push({ host, unmount: async () => { await act(async () => root.unmount()); host.remove(); } });
  return { host, closes, opened, root, rerender: async (p: Partial<GhostViewProps>) => { await act(async () => root.render(createElement(GhostView, { ...full, ...p }))); await settle(); } };
}

async function settle() {
  await act(async () => {
    for (let i = 0; i < 12; i++) await Promise.resolve();
  });
}

const text = (host: HTMLElement, id: string) => host.querySelector(`[data-testid=${id}]`)?.textContent ?? null;
const click = async (host: HTMLElement, id: string) => {
  await act(async () => {
    (host.querySelector(`[data-testid=${id}]`) as HTMLButtonElement).click();
  });
};

describe("the three honest empty states", () => {
  const nothing: LineageForNodeDto = { nodeId: A, lineage: [], nodes: [node(A)] };
  const splitChild: LineageForNodeDto = {
    nodeId: B,
    // The parent's LATEST recorded text names it in the banner; its latest entry is the one shown first.
    lineage: [row(A, 3), row(A, 6, { afterState: "The harbour was quiet at dawn." })],
    nodes: [node(B, { bornKind: "split", bornTx: 8, parentId: A, splitFrom: A }), node(A, { lineageCount: 2 })],
  };

  it("'no history yet': a model is configured, nothing has been extracted", async () => {
    const { host } = await mount({ reader: fakeReader(nothing, AI_ON).reader });
    const view = host.querySelector("[data-testid=ghost-view]") as HTMLElement;
    expect(view.dataset["state"]).toBe("no_history");
    expect(text(host, "ghost-empty-no-history")).toBe(GHOST_COPY.noHistory);
    expect(host.querySelector("[data-testid=ghost-empty-no-ai]")).toBeNull();
    expect(host.querySelector("[data-testid=ghost-split-from]")).toBeNull();
    expect(host.querySelector("[data-testid=ghost-entry]")).toBeNull();
  });

  it("'no AI configured': the layer cannot run until Settings turns a model on", async () => {
    const { host } = await mount({ reader: fakeReader(nothing, AI_OFF).reader });
    expect((host.querySelector("[data-testid=ghost-view]") as HTMLElement).dataset["state"]).toBe("no_ai");
    expect(text(host, "ghost-empty-no-ai")).toBe(GHOST_COPY.noAi);
    expect(text(host, "ghost-empty-no-ai")).toMatch(/Settings/);
    expect(host.querySelector("[data-testid=ghost-empty-no-history]")).toBeNull();
  });

  it("a disabled Background slot, or a cloud one with no key, is also 'no AI configured'", async () => {
    for (const cfgs of [[config({ enabled: false })], [config({ kind: "anthropic", keyPresent: false })]]) {
      const { host } = await mount({ reader: fakeReader(nothing, cfgs).reader });
      expect(host.querySelector("[data-testid=ghost-empty-no-ai]")).not.toBeNull();
    }
  });

  it("Settings that cannot be read are not reported as 'no AI configured' (we do not claim what we could not check)", async () => {
    const { host } = await mount({ reader: fakeReader(nothing, new StorageError("quarantined", "vault")).reader });
    expect(host.querySelector("[data-testid=ghost-empty-no-ai]")).toBeNull();
    expect(host.querySelector("[data-testid=ghost-empty-no-history]")).not.toBeNull();
  });

  it("'created by a split from ‹para›': says so AND shows the parent's history instead of nothing", async () => {
    const { host } = await mount({ nodeId: B, reader: fakeReader(splitChild, AI_ON).reader });
    expect((host.querySelector("[data-testid=ghost-view]") as HTMLElement).dataset["state"]).toBe("split_from");
    const banner = text(host, "ghost-split-from")!;
    expect(banner).toBe(GHOST_COPY.splitFrom("“The harbour was quiet at dawn.”"));
    expect(banner).toMatch(/created by a split from/);
    expect(host.querySelector("[data-testid=ghost-empty-no-history]")).toBeNull();
    expect(host.querySelector("[data-testid=ghost-empty-no-ai]")).toBeNull();
    // The parent's most recent entry is on screen, with its before and after.
    expect(text(host, "ghost-page")).toBe("Entry 2 of 2");
    expect(text(host, "ghost-before")).toBe("before-text-6");
    expect(text(host, "ghost-after")).toBe("The harbour was quiet at dawn.");
    expect(text(host, "ghost-relation")).toMatch(/this was split from/);
    // ... and it is still there with AI off: the parent's history is a record, not something extraction must re-run for.
    const off = await mount({ nodeId: B, reader: fakeReader(splitChild, AI_OFF).reader });
    expect(off.host.querySelector("[data-testid=ghost-split-from]")).not.toBeNull();
    expect(off.host.querySelector("[data-testid=ghost-empty-no-ai]")).toBeNull();
  });

  it("each state has its own copy, none is blank, and no two are the same", async () => {
    const shown = new Map<string, string>();
    for (const [label, props] of [
      ["no_history", { reader: fakeReader(nothing, AI_ON).reader }],
      ["no_ai", { reader: fakeReader(nothing, AI_OFF).reader }],
      ["split_from", { nodeId: B, reader: fakeReader(splitChild, AI_ON).reader }],
    ] as const) {
      const { host } = await mount(props);
      const panel = host.querySelector("[data-testid=ghost-view]") as HTMLElement;
      const body = (panel.textContent ?? "").replace(/Ghost View|Close/g, "").trim();
      expect(body.length, `${label} must not be a blank panel`).toBeGreaterThan(60);
      shown.set(label, body);
    }
    expect(new Set(shown.values()).size).toBe(3);
    expect(new Set([GHOST_COPY.noHistory, GHOST_COPY.noAi, GHOST_COPY.splitFrom("x")]).size).toBe(3);
  });

  it("loading and failure are not blank either", async () => {
    let release!: (d: LineageForNodeDto) => void;
    const pending: GhostReader = {
      lineageForNode: () => new Promise((r) => (release = r)),
      modelConfigs: async () => AI_ON,
    };
    const { host } = await mount({ reader: pending });
    expect(text(host, "ghost-loading")).toMatch(/Reading/);
    await act(async () => release(nothing));
    await settle();
    expect(host.querySelector("[data-testid=ghost-loading]")).toBeNull();

    const failing: GhostReader = { lineageForNode: async () => Promise.reject(new StorageError("quarantined", "disk")), modelConfigs: async () => AI_ON };
    const failed = await mount({ reader: failing });
    expect(failed.host.querySelector("[role=alert]")!.textContent).toMatch(/Couldn’t read this paragraph’s history: quarantined: disk/);
    expect((failed.host.querySelector("[data-testid=ghost-view]") as HTMLElement).dataset["state"]).toBe("error");
  });
});

describe("a deleted or merged paragraph opened from the timeline", () => {
  const merged: LineageForNodeDto = {
    nodeId: C,
    lineage: [row(C, 4, { afterState: "A sentence that was cut loose." }), row(B, 10, { afterState: "The surviving paragraph, rewritten." })],
    nodes: [node(C, { witness: "merged_into", mergedInto: B, endTx: 7, lineageCount: 1 }), node(B, { lineageCount: 1 })],
  };

  it("shows what it became, says plainly that its text is gone, and never offers the neighbour's text as its own", async () => {
    const { host } = await mount({
      nodeId: C,
      focusLineageId: merged.lineage[0]!.lineageId,
      nowText: "THE SURVIVOR'S LIVE TEXT",
      reader: fakeReader(merged, AI_ON).reader,
    });
    const gone = text(host, "ghost-text-gone")!;
    expect(gone).toMatch(/merged into “The surviving paragraph, rewritten\.”/);
    expect(gone).toMatch(/at tx #7/);
    expect(gone).toMatch(/Its text is gone/);
    expect(gone).toMatch(/is a different paragraph/);
    // The chain: this paragraph (merged away), then the survivor (alive).
    const chain = host.querySelector("[data-testid=ghost-chain]")!;
    expect(chain.querySelector(`[data-testid=ghost-chain-${C}]`)!.getAttribute("data-witness")).toBe("merged_into");
    expect(chain.querySelector(`[data-testid=ghost-chain-${B}]`)!.getAttribute("data-witness")).toBe("alive");
    expect(text(host, `ghost-witness-${C}`)).toMatch(/merged into/);
    expect(text(host, `ghost-witness-${B}`)).toMatch(/alive/);
    // No "now" section for a paragraph that has no live text, and the survivor's live text appears nowhere.
    expect(host.querySelector("[data-testid=ghost-now]")).toBeNull();
    expect(host.textContent).not.toContain("THE SURVIVOR'S LIVE TEXT");
    // Its own recorded history is what is shown, focused on the entry the milestone named.
    expect(text(host, "ghost-after")).toBe("A sentence that was cut loose.");
  });

  it("a paragraph that was simply deleted says deleted, has a one-line chain, and has no 'now'", async () => {
    const dto: LineageForNodeDto = { nodeId: A, lineage: [row(A, 3)], nodes: [node(A, { witness: "deleted", endTx: 9, lineageCount: 1 })] };
    const { host } = await mount({ reader: fakeReader(dto, AI_ON).reader, nowText: null });
    expect(text(host, "ghost-text-gone")).toMatch(/was deleted at tx #9\. Its text is gone/);
    expect(host.querySelector("[data-testid=ghost-chain]")).toBeNull(); // one link is not a chain
    expect(host.querySelector("[data-testid=ghost-now]")).toBeNull();
  });

  it("a chain link opens that paragraph through the host; the current paragraph is not a link", async () => {
    const { host, opened } = await mount({ nodeId: C, reader: fakeReader(merged, AI_ON).reader });
    const links = host.querySelectorAll<HTMLButtonElement>(".ghost-chain button.chain-link");
    expect(links).toHaveLength(1);
    await act(async () => links[0]!.click());
    expect(opened).toEqual([B]);
  });
});

describe("a live paragraph", () => {
  const dto: LineageForNodeDto = { nodeId: A, lineage: [row(A, 3), row(A, 5), row(A, 9)], nodes: [node(A, { lineageCount: 3 })] };

  it("shows the live text as 'now', separately from the recorded before/after", async () => {
    const { host } = await mount({ reader: fakeReader(dto).reader, nowText: "What the paragraph says right now." });
    expect(text(host, "ghost-now")).toContain("What the paragraph says right now.");
    expect(text(host, "ghost-before")).toBe("before-text-9");
    expect(text(host, "ghost-after")).toBe("after-text-9");
    expect(text(host, "ghost-intent")).toBe("intent-9");
    expect(text(host, "ghost-classification")).toMatch(/Refinement · tx #9–#10/);
  });

  it("says so when the live document no longer has the paragraph; says nothing when the host did not supply text", async () => {
    const gone = await mount({ reader: fakeReader(dto).reader, nowText: null });
    expect(text(gone.host, "ghost-now")).toMatch(/not in the live document/);
    const unsupplied = await mount({ reader: fakeReader(dto).reader });
    expect(unsupplied.host.querySelector("[data-testid=ghost-now]")).toBeNull();
  });

  it("pages through entries oldest to newest, starting at the latest, with the ends disabled", async () => {
    const { host } = await mount({ reader: fakeReader(dto).reader });
    expect(text(host, "ghost-page")).toBe("Entry 3 of 3");
    expect((host.querySelector("[data-testid=ghost-next]") as HTMLButtonElement).disabled).toBe(true);
    await click(host, "ghost-prev");
    expect(text(host, "ghost-page")).toBe("Entry 2 of 3");
    expect(text(host, "ghost-before")).toBe("before-text-5");
    await click(host, "ghost-prev");
    expect(text(host, "ghost-before")).toBe("before-text-3");
    expect((host.querySelector("[data-testid=ghost-prev]") as HTMLButtonElement).disabled).toBe(true);
    await click(host, "ghost-next");
    expect(text(host, "ghost-before")).toBe("before-text-5");
  });

  it("opens on the entry a milestone named", async () => {
    const { host } = await mount({ reader: fakeReader(dto).reader, focusLineageId: dto.lineage[0]!.lineageId });
    expect(text(host, "ghost-page")).toBe("Entry 1 of 3");
    expect(text(host, "ghost-before")).toBe("before-text-3");
  });

  it("states AI involvement only when there was some, and credits the model without overclaiming", async () => {
    const withAi: LineageForNodeDto = { ...dto, lineage: [row(A, 3, { aiInvolvement: "modified_ai_suggestion" })] };
    const { host } = await mount({ reader: fakeReader(withAi).reader });
    expect(text(host, "ghost-involvement")).toMatch(/edited an AI suggestion/);
    expect(host.querySelector(".ghost-provenance")!.textContent).toMatch(/model’s reading/);
    const plain = await mount({ reader: fakeReader(dto).reader });
    expect(plain.host.querySelector("[data-testid=ghost-involvement]")).toBeNull();
  });

  it("renders a model's words as text, never as markup", async () => {
    const hostile: LineageForNodeDto = { ...dto, lineage: [row(A, 3, { beforeState: '<img src=x onerror="window.__pwned=1">', inferredIntent: "<b>bold</b>" })] };
    const { host } = await mount({ reader: fakeReader(hostile).reader });
    expect(host.querySelector("img")).toBeNull();
    expect(host.querySelector("[data-testid=ghost-intent] b")).toBeNull();
    expect(text(host, "ghost-before")).toBe('<img src=x onerror="window.__pwned=1">');
  });

  it("close button and Escape both call onClose", async () => {
    const { host, closes } = await mount({ reader: fakeReader(dto).reader });
    await click(host, "ghost-close");
    expect(closes).toHaveLength(1);
    await act(async () => {
      host.querySelector("[data-testid=ghost-view]")!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(closes).toHaveLength(2);
  });

  it("re-reads when pointed at another paragraph (and drops the old page position)", async () => {
    const other: LineageForNodeDto = { nodeId: B, lineage: [row(B, 20)], nodes: [node(B, { lineageCount: 1 })] };
    const reader: GhostReader = {
      lineageForNode: async (_d, n) => (n === B ? other : dto),
      modelConfigs: async () => AI_ON,
    };
    const { host, rerender } = await mount({ reader });
    await click(host, "ghost-prev");
    expect(text(host, "ghost-page")).toBe("Entry 2 of 3");
    await rerender({ nodeId: B });
    expect(text(host, "ghost-page")).toBe("Entry 1 of 1");
    expect(text(host, "ghost-before")).toBe("before-text-20");
  });
});

describe("Ghost View is read-only", () => {
  const dto: LineageForNodeDto = { nodeId: A, lineage: [row(A, 3), row(A, 5)], nodes: [node(A, { lineageCount: 2 })] };

  it("opening, paging and closing touch only the two reads: zero changes, zero events, zero settings writes", async () => {
    const mem = createMemoryStorage();
    const calls: string[] = [];
    // Every method on the whole port is recorded; the panel is handed all of it (a cast), so a stray write would show.
    const spy = new Proxy(mem, {
      get(target, prop, receiver) {
        const v = Reflect.get(target, prop, receiver);
        if (typeof v !== "function") return v;
        return (...args: unknown[]) => {
          calls.push(String(prop));
          if (prop === "lineageForNode") return Promise.resolve(dto);
          if (prop === "modelConfigs") return Promise.resolve(AI_ON);
          return (v as (...a: unknown[]) => unknown).apply(target, args);
        };
      },
    });
    const { host, closes } = await mount({ reader: spy as unknown as GhostReader });
    await click(host, "ghost-prev");
    await click(host, "ghost-next");
    await click(host, "ghost-close");
    expect(closes).toHaveLength(1);
    expect(new Set(calls)).toEqual(new Set(["lineageForNode", "modelConfigs"]));
    expect(mem.writes).toBe(0);
    for (const write of ["appendChanges", "appendEvents", "setModelConfig", "setModelKey", "tasteSetTraitState", "tasteReset", "docSetTasteScope"]) {
      expect(calls).not.toContain(write);
    }
  });

  it("the type it is given has no write on it (compile-time half of the guarantee)", () => {
    // `GhostReader` is exactly the two reads; this assignment would not compile if a write were required of it.
    const r: GhostReader = fakeReader(dto).reader;
    expect(Object.keys(r).sort()).toEqual(["lineageForNode", "modelConfigs"]);
  });
});
