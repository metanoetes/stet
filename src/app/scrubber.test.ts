// @vitest-environment jsdom
// End-to-end component + editor + storage port tests for the Phase 2 timeline scrubber and read-only replay.
import { EditorView } from "@codemirror/view";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { beforeAll, describe, expect, it } from "vitest";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { paragraphEnter } from "../editor/enter";
import { encodeDocFrame } from "../storage/frame";
import { createMemoryStorage } from "../storage/memory";
import type { BurstDto, EventsBatch } from "../storage/port";
import { createTauriStorage } from "../storage/tauri";
import type { InvokeFn } from "../storage/tauri";
import { App } from "./App";

const AGENT_A = "b".repeat(64);

beforeAll(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () =>
    ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

async function waitForEditor(host: HTMLElement): Promise<EditorView> {
  for (let i = 0; i < 60; i++) {
    const cm = host.querySelector(".cm-editor") as HTMLElement | null;
    if (cm) {
      const view = EditorView.findFromDOM(cm);
      if (view) return view;
    }
    await new Promise((r) => setTimeout(r, 15));
  }
  throw new Error("EditorView did not mount in time");
}

async function flushAsync(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve();
  });
}

describe("Scrubber UI and read-only Automerge replay", () => {
  it("renders L1 and L2 zoom levels, marks high-friction bursts, replays read-only from change bytes, and appends zero writes on scrub-and-return", async () => {
    let commitSeq = 0;
    const storedChanges: Uint8Array[] = [];
    const storedBatches: EventsBatch[] = [];
    let persistedBursts: BurstDto[] = [];
    let l2BurstsCalls = 0;

    const fakeInvoke: InvokeFn = (async (cmd, args) => {
      if (cmd === "identity_status") {
        return { humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID };
      }
      if (cmd === "load_doc") {
        const frame = encodeDocFrame(null, storedChanges);
        return frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength);
      }
      if (cmd === "append_change") {
        storedChanges.push(new Uint8Array(args as Uint8Array));
        commitSeq += 1;
        return { commitSeq };
      }
      if (cmd === "append_events") {
        const payload = (args as { batch: EventsBatch }).batch;
        storedBatches.push(payload);
        commitSeq += 1;
        return { commitSeq };
      }
      if (cmd === "l2_bursts") {
        l2BurstsCalls += 1;
        return persistedBursts;
      }
      throw new Error(`unexpected invoke command: ${cmd}`);
    }) as InvokeFn;

    const storage = createTauriStorage(fakeInvoke);
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    await act(async () => {
      root.render(createElement(App, { storage }));
    });
    const view = await waitForEditor(host);
    await flushAsync();

    // Author 4 edits at the frontier:
    // tx #1: "Draft opening."
    // tx #2: "\n\n" (Enter paragraph break)
    // tx #3: "An overwritten second paragraph with excess words." (50 chars)
    // tx #4: delete 26 chars (" paragraph with excess words" -> big_delete + high_friction)
    await act(async () => {
      view.dispatch({ changes: { from: 0, insert: "Draft opening." } });
    });
    await act(async () => {
      view.dispatch({ changes: { from: view.state.doc.length, insert: "\n\n" } });
    });
    const afterTx2 = view.state.doc.toString();
    expect(afterTx2).toBe("Draft opening.\n\n");

    const p2Text = "An overwritten second paragraph with excess words.";
    await act(async () => {
      view.dispatch({ changes: { from: view.state.doc.length, insert: p2Text } });
    });
    const delStart = view.state.doc.toString().indexOf(" paragraph with excess words");
    await act(async () => {
      view.dispatch({ changes: { from: delStart, to: view.state.doc.length - 1, insert: "" } });
    });
    await flushAsync();

    const frontierText = view.state.doc.toString();
    expect(frontierText).toBe("Draft opening.\n\nAn overwritten second.");
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("Saved to this device");

    // Seed the persisted bursts that Rust's L2 worker produces for those 4 L1 events.
    persistedBursts = [
      {
        burstId: 1,
        docId: DOC_ID,
        nodeId: "n_aaaaaaaaaaaa",
        txFirst: 1,
        txLast: 2,
        tStartMs: 1_000,
        tEndMs: 1_200,
        closeReason: "enter",
        charsIns: 16,
        charsDel: 0,
        delInsRatio: 0,
        rewriteCount: 0,
        stallMs: 200,
        highFriction: false,
        configJson: "{}",
      },
      {
        burstId: 2,
        docId: DOC_ID,
        nodeId: "n_bbbbbbbbbbbb",
        txFirst: 3,
        txLast: 4,
        tStartMs: 2_000,
        tEndMs: 2_500,
        closeReason: "big_delete",
        charsIns: 50,
        charsDel: 28,
        delInsRatio: 28 / 50,
        rewriteCount: 0,
        stallMs: 500,
        highFriction: true,
        configJson: "{}",
      },
    ];

    // Record exact storage write counts BEFORE scrubbing.
    const changesBeforeScrub = storedChanges.length;
    const eventsBeforeScrub = storedBatches.length;
    expect(changesBeforeScrub).toBe(5); // genesis + 4 edits
    expect(eventsBeforeScrub).toBe(4);

    // 1. Zoom controls: Keystrokes (L1) and Bursts (L2) both exist with exact labels.
    const zoomL1 = host.querySelector("[data-testid=zoom-l1]") as HTMLButtonElement;
    const zoomL2 = host.querySelector("[data-testid=zoom-l2]") as HTMLButtonElement;
    expect(zoomL1.textContent).toBe("Keystrokes (L1)");
    expect(zoomL2.textContent).toBe("Bursts (L2)");
    expect(zoomL1.getAttribute("aria-pressed")).toBe("true");
    expect(host.querySelectorAll("[data-testid^=keystroke-]")).toHaveLength(4);

    // 2. Switch to Bursts (L2): fetches `l2_bursts` and marks high-friction bursts distinctly.
    await act(async () => {
      zoomL2.click();
    });
    await flushAsync();
    expect(l2BurstsCalls).toBeGreaterThan(0);
    expect(zoomL2.getAttribute("aria-pressed")).toBe("true");

    const burst1 = host.querySelector("[data-testid=burst-1]") as HTMLButtonElement;
    const burst2 = host.querySelector("[data-testid=burst-2]") as HTMLButtonElement;
    expect(burst1.getAttribute("data-high-friction")).toBe("false");
    expect(burst1.classList.contains("is-high-friction")).toBe(false);
    expect(host.querySelector("[data-testid=friction-flag-1]")).toBeNull();

    expect(burst2.getAttribute("data-high-friction")).toBe("true");
    expect(burst2.classList.contains("is-high-friction")).toBe(true);
    expect(host.querySelector("[data-testid=friction-flag-2]")!.textContent).toBe("High friction");

    // 3. Select Burst #1 (`txLast = 2`): editor enters read-only replay at tx #2, badge shows honest replay label.
    await act(async () => {
      burst1.click();
    });
    expect(view.state.doc.toString()).toBe("Draft opening.\n\n");
    expect(view.state.readOnly).toBe(true);
    expect(host.querySelector(".cm-content")!.getAttribute("contenteditable")).toBe("false");
    const replayBadge = host.querySelector("[data-testid=status-badge]")!.textContent!;
    expect(replayBadge).toBe("Replaying tx #2 (read-only)");
    expect(replayBadge).not.toMatch(/saved|local/i);

    // Attempting to mutate the document or press Enter during replay is blocked and writes nothing.
    await act(async () => {
      view.dispatch({ changes: { from: 0, insert: "ILLEGAL EDIT " } });
      expect(paragraphEnter(view)).toBe(false);
    });
    expect(view.state.doc.toString()).toBe("Draft opening.\n\n");

    // 4. Switch back to Keystrokes (L1) and scrub to tx #1.
    await act(async () => {
      zoomL1.click();
    });
    const keystroke1 = host.querySelector("[data-testid=keystroke-1]") as HTMLButtonElement;
    await act(async () => {
      keystroke1.click();
    });
    expect(view.state.doc.toString()).toBe("Draft opening.");
    expect(view.state.readOnly).toBe(true);
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("Replaying tx #1 (read-only)");

    // 5. Return to frontier: restores frontier text, restores editing, restores durable badge, and appended ZERO writes!
    const returnBtn = host.querySelector("[data-testid=return-frontier]") as HTMLButtonElement;
    expect(returnBtn.disabled).toBe(false);
    await act(async () => {
      returnBtn.click();
    });
    expect(view.state.doc.toString()).toBe(frontierText);
    expect(view.state.readOnly).toBe(false);
    expect(host.querySelector(".cm-content")!.getAttribute("contenteditable")).toBe("true");
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("Saved to this device");
    expect(returnBtn.disabled).toBe(true);

    // Crucial zero-write assertion across the entire scrub-and-return cycle:
    expect(storedChanges.length).toBe(changesBeforeScrub);
    expect(storedBatches.length).toBe(eventsBeforeScrub);

    // 6. Editing at the frontier works normally again after returning from replay.
    await act(async () => {
      view.dispatch({ changes: { from: view.state.doc.length, insert: " Back live." } });
    });
    await flushAsync();
    expect(view.state.doc.toString()).toBe("Draft opening.\n\nAn overwritten second. Back live.");
    expect(storedChanges.length).toBe(changesBeforeScrub + 1);
    expect(storedBatches.length).toBe(eventsBeforeScrub + 1);

    await act(async () => {
      root.unmount();
    });
    host.remove();
  });

  it("scrubs L1 states in browser/memory mode without ever writing or claiming durability", async () => {
    const mem = createMemoryStorage();
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);

    await act(async () => {
      root.render(createElement(App, { storage: mem }));
    });
    const view = await waitForEditor(host);
    await flushAsync();

    await act(async () => {
      view.dispatch({ changes: { from: 0, insert: "Alpha." } });
    });
    await act(async () => {
      view.dispatch({ changes: { from: view.state.doc.length, insert: " Beta." } });
    });
    expect(view.state.doc.toString()).toBe("Alpha. Beta.");
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("In memory");
    expect(mem.writes).toBe(0);

    // Scrub back to tx #1, then return to frontier: writes remain 0 and badge restores to "In memory".
    await act(async () => {
      (host.querySelector("[data-testid=keystroke-1]") as HTMLButtonElement).click();
    });
    expect(view.state.doc.toString()).toBe("Alpha.");
    expect(view.state.readOnly).toBe(true);
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("Replaying tx #1 (read-only)");

    // Switch to Bursts (L2) in browser mode: no client-side chunker exists, so L2 shows empty state honestly.
    await act(async () => {
      (host.querySelector("[data-testid=zoom-l2]") as HTMLButtonElement).click();
    });
    await flushAsync();
    expect(host.querySelector("[data-testid=scrubber-empty-l2]")!.textContent).toBe("No closed bursts yet");

    await act(async () => {
      (host.querySelector("[data-testid=return-frontier]") as HTMLButtonElement).click();
    });
    expect(view.state.doc.toString()).toBe("Alpha. Beta.");
    expect(view.state.readOnly).toBe(false);
    expect(host.querySelector("[data-testid=status-badge]")!.textContent).toBe("In memory");
    expect(mem.writes).toBe(0);

    await act(async () => {
      root.unmount();
    });
    host.remove();
  });
});
