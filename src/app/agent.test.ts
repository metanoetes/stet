// @vitest-environment jsdom
// The margin agent, end to end in the webview (Phase 4 slice B): the whole app over a fake Tauri bridge, a real EditorView
// and a real Automerge document. The bridge stands in for Rust — it records every command and answers what Rust would —
// but the rules under test are the webview's: when it asks for a pass, that it never asks in Summoned or in replay, what a
// card shows, that the mute is one click, and that acceptance is still slice A's path (one human-authored change).
// The gate itself (which recipe a mode may run) is Rust's and is proven in `workers::agent`.
import * as A from "@automerge/automerge/slim";
import { EditorView } from "@codemirror/view";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { MODES, MODE_ORDER } from "../core/agent/modes";
import type { AgentMode, AgentPassResult, AgentSessionView, AgentSweepResult } from "../core/agent/modes";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import type { CardTrigger, ProposalDto, RecipeName } from "../core/proposals/state";
import type { StetDoc } from "../core/schema/doc";
import { nodeDotLines } from "../editor/gutter";
import { encodeDocFrame } from "../storage/frame";
import { createMemoryStorage } from "../storage/memory";
import type { ChangeMeta, EventsBatch } from "../storage/port";
import { createTauriStorage } from "../storage/tauri";
import type { InvokeFn } from "../storage/tauri";
import { App } from "./App";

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

async function flush(): Promise<void> {
  await act(async () => {
    for (let round = 0; round < 4; round++) {
      for (let i = 0; i < 40; i++) await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0)); // only setInterval and Date are faked in these tests
    }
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
const all = (host: HTMLElement, id: string) => [...host.querySelectorAll<HTMLElement>(`[data-testid=${id}]`)];
const click = async (el: HTMLElement | null) => {
  expect(el, "element to click").not.toBeNull();
  await act(async () => el!.click());
  await flush();
};

// ---------------------------------------------------------------------------------------------------------------------

interface Deferred<T> {
  promise: Promise<T>;
  resolve(v: T): void;
}
function deferred<T>(): Deferred<T> {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
}

interface Bridge {
  invoke: InvokeFn;
  changes: Uint8Array[];
  metas: { author?: string | null }[];
  calls: { cmd: string; args: unknown }[];
  proposals: ProposalDto[];
  session: AgentSessionView;
  /** What `agent_pass` answers. */
  pass: () => AgentPassResult;
  /** What `agent_whole_work` answers; when set, the call waits for it (a sweep in flight). */
  sweep: () => Promise<AgentSweepResult>;
  doc(): A.Doc<StetDoc>;
  count(cmd: string): number;
  args<T>(cmd: string): T[];
}

const noPass = (): AgentPassResult => ({ skipped: null, held: [], fired: 0, turn: null, stopped: null });
const doneSweep = (over: Partial<AgentSweepResult> = {}): Promise<AgentSweepResult> =>
  Promise.resolve({ skipped: null, turns: [], cards: 0, cancelled: false, capped: false, held: [], stopped: null, ...over });

function bridge(): Bridge {
  let commitSeq = 0;
  const hashes = () => new Set(b.changes.map((c) => A.decodeChange(c).hash));
  const b: Bridge = {
    changes: [],
    metas: [],
    calls: [],
    proposals: [],
    session: { mode: "summoned", mutedRecipes: [], busy: false, sessionStartMs: 1 },
    pass: noPass,
    sweep: () => doneSweep(),
    doc: () => A.applyChanges(A.init<StetDoc>(), b.changes)[0],
    count: (cmd) => b.calls.filter((c) => c.cmd === cmd).length,
    args: <T>(cmd: string) => b.calls.filter((c) => c.cmd === cmd).map((c) => c.args as T),
    invoke: (async (cmd: string, args?: unknown, options?: { headers?: Record<string, string> }) => {
      b.calls.push({ cmd, args });
      const a = args as Record<string, unknown>;
      switch (cmd) {
        case "identity_status":
          return { humanPubkey: HUMAN_A, agentPubkey: AGENT_A, defaultDocId: DOC_ID };
        case "load_doc": {
          const frame = encodeDocFrame(null, b.changes);
          return frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength);
        }
        case "append_change":
          b.changes.push(new Uint8Array(args as Uint8Array));
          b.metas.push(JSON.parse(options?.headers?.["x-stet-meta"] ?? "{}") as { author?: string | null });
          return { commitSeq: ++commitSeq };
        case "append_events":
          return { commitSeq: ++commitSeq };
        case "l2_bursts":
        case "lineage_index":
        case "lineage_paragraph_map":
        case "model_configs":
        case "thread_list":
          return [];
        case "taste_profile":
          return {
            traits: [],
            rules: [],
            settings: { docId: DOC_ID, docScope: "global", globalResetAtMs: null, docResetAtMs: null, vaultOnly: false },
            effective: { traits: [], rules: [], negative: [], omitted: 0, omittedIds: [] },
          };
        case "proposal_list":
          return b.proposals.map((p) => ({ ...p }));
        case "proposal_resolve": {
          const r = (a as { req: { proposal_id: string; resolution: ProposalDto["resolution"]; final_text: string | null; change_hash: string | null } }).req;
          const p = b.proposals.find((x) => x.proposalId === r.proposal_id)!;
          if (r.resolution !== "dismissed" && !(r.change_hash && hashes().has(r.change_hash))) {
            throw { code: "refused", message: "the named change is not stored for this document" };
          }
          Object.assign(p, { resolution: r.resolution, resolvedMs: 1, finalText: r.final_text, acceptedChangeHash: r.change_hash, resolvedTx: ++commitSeq });
          return { commitSeq: ++commitSeq };
        }
        case "agent_session":
          return { ...b.session, mutedRecipes: [...b.session.mutedRecipes] };
        case "agent_set_mode":
          b.session = { ...b.session, mode: (a as { mode: AgentMode }).mode };
          return { ...b.session };
        case "agent_set_recipe_muted": {
          const r = a as { recipe: RecipeName; muted: boolean };
          const set = new Set(b.session.mutedRecipes);
          if (r.muted) set.add(r.recipe);
          else set.delete(r.recipe);
          b.session = { ...b.session, mutedRecipes: [...set] };
          return { ...b.session };
        }
        case "agent_pass":
          return b.pass();
        case "agent_whole_work":
          return b.sweep();
        case "agent_cancel":
          return true;
        default:
          throw new Error(`unexpected invoke command: ${cmd}`);
      }
    }) as InvokeFn,
  };
  return b;
}

const heads = (br: Bridge) => [...A.getHeads(br.doc())];

/** The clock is faked (with `setInterval`) so "the author has been still for six seconds" is something a test can say. */
async function mountApp(br = bridge()) {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "Date"] });
  const storage = createTauriStorage(br.invoke);
  const host = document.createElement("div");
  document.body.appendChild(host);
  const root = createRoot(host);
  await act(async () => root.render(createElement(App, { storage })));
  const view = await waitForEditor(host);
  await flush();
  const type = async (text: string, at = view.state.doc.length) => {
    await act(async () => view.dispatch({ changes: { from: at, insert: text } }));
    await flush();
  };
  const advance = async (ms: number) => {
    await act(async () => {
      vi.advanceTimersByTime(ms);
    });
    await flush();
  };
  const ids = () => nodeDotLines(view.state).map((d) => d.id);
  const text = (i: number) => view.state.doc.lineAt(nodeDotLines(view.state)[i]!.from).text;
  const card = (over: Partial<ProposalDto> = {}): ProposalDto => ({
    proposalId: "p_aaaaaaaaaaaa",
    threadId: null,
    docId: DOC_ID,
    nodeId: ids()[0]!,
    agentPubkey: AGENT_A,
    baseHeads: heads(br),
    beforeText: text(0),
    proposedText: "Setting up the referent again would help here.",
    createdMs: 100,
    resolution: null,
    resolvedMs: null,
    finalText: null,
    acceptedChangeHash: null,
    resolvedTx: null,
    supersededBy: null,
    kind: "comment",
    trigger: { recipe: "cut_check", nodeId: ids()[0]!, burstId: 12, origin: "active" } satisfies CardTrigger,
    rationale: "A reader may still need the setup.",
    evidence: { lineageIds: [], burstIds: [12] },
    ...over,
  });
  return { br, host, view, type, advance, ids, text, card, unmount: async () => { await act(async () => root.unmount()); host.remove(); } };
}

const SECOND = "the second paragraph stays put";
const ids = (host: HTMLElement, ...tid: string[]) => tid.map((t) => q(host, t) !== null);

// ---------------------------------------------------------------------------------------------------------------------

describe("the mode selector", () => {
  it("renders the three modes with their honest descriptions, Summoned selected, and says nothing about promises until one is Active", async () => {
    const app = await mountApp();
    const radios = all(app.host, "modebar")[0]!.querySelectorAll<HTMLElement>("[role=radio]");
    expect([...radios].map((r) => r.dataset["testid"])).toEqual(MODE_ORDER.map((m) => `mode-${m}`));
    for (const id of MODE_ORDER) {
      expect(q(app.host, `mode-desc-${id}`)!.textContent).toBe(MODES[id].description);
      expect(q(app.host, `mode-${id}`)!.textContent).toContain(MODES[id].label);
    }
    expect(q(app.host, "mode-summoned")!.getAttribute("aria-checked")).toBe("true");
    expect(q(app.host, "mode-active_drafting")!.getAttribute("aria-checked")).toBe("false");
    expect(q(app.host, "mode-promises")).toBeNull();

    await click(q(app.host, "mode-active_drafting"));
    expect(app.br.args<{ docId: string; mode: string }>("agent_set_mode")).toEqual([{ docId: DOC_ID, mode: "active_drafting" }]);
    expect(q(app.host, "mode-active_drafting")!.getAttribute("aria-checked")).toBe("true");
    expect(q(app.host, "modebar")!.dataset["mode"]).toBe("active_drafting");
    expect(q(app.host, "mode-promises")!.textContent).toMatch(/never edits your text/);
    await app.unmount();
  });

  it("reads Rust's session on mount, so a remounted pane shows what the author chose", async () => {
    const br = bridge();
    br.session = { mode: "active_revising", mutedRecipes: ["voice_drift"], busy: false, sessionStartMs: 1 };
    const app = await mountApp(br);
    expect(q(app.host, "mode-active_revising")!.getAttribute("aria-checked")).toBe("true");
    expect(q(app.host, "mode-muted")!.textContent).toContain("voice drift muted");
    await app.unmount();
  });

  it("in the browser build there is no agent: the modes are disabled and the reason is said", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    await act(async () => root.render(createElement(App, { storage: createMemoryStorage() })));
    await waitForEditor(host);
    await flush();
    expect(q(host, "mode-unavailable")!.textContent).toMatch(/desktop app/);
    for (const id of MODE_ORDER) expect(q(host, `mode-${id}`)!.hasAttribute("disabled")).toBe(true);
    expect(q(host, "mode-summoned")!.getAttribute("aria-checked")).toBe("true");
    expect(q(host, "sweep-start")!.hasAttribute("disabled")).toBe(true);
    await act(async () => root.unmount());
    host.remove();
  });
});

describe("when the pane asks the agent for a pass", () => {
  it("never in Summoned: two minutes of idle document, no pass", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    await app.advance(120_000);
    expect(app.br.count("agent_pass")).toBe(0);
    await app.unmount();
  });

  it("in an Active mode, once the author has been still, and not while they are typing; then at most one per fifteen seconds", async () => {
    const app = await mountApp();
    await click(q(app.host, "mode-active_revising"));
    await app.type(`the quick fox\n\n${SECOND}`);
    await app.advance(5_000);
    expect(app.br.count("agent_pass"), "five seconds after a keystroke is still typing").toBe(0);
    await app.advance(5_000);
    expect(app.br.count("agent_pass")).toBe(1);
    await app.advance(5_000);
    expect(app.br.count("agent_pass"), "too soon after the last").toBe(1);
    await app.advance(20_000);
    expect(app.br.count("agent_pass")).toBe(2);

    // The pass carries the paragraphs as they are NOW, who wrote them, and the heads they were read at.
    const req = app.br.args<{ req: { doc_id: string; paragraphs: { node_id: string; text: string; origin: string }[]; base_heads: string[]; replaying: boolean } }>("agent_pass")[0]!.req;
    expect(req.doc_id).toBe(DOC_ID);
    expect(req.paragraphs.map((p) => [p.text, p.origin])).toEqual([["the quick fox", "human"], [SECOND, "human"]]);
    expect(req.base_heads).toEqual(heads(app.br));
    expect(req.replaying).toBe(false);
    await app.unmount();
  });

  it("a card the pass made appears in the margin, and the pass's own words say why when it did nothing", async () => {
    const app = await mountApp();
    app.br.pass = () => ({ skipped: { code: "disabled", message: "AI is off: the Main Writing Agent is not enabled in Settings." }, held: [], fired: 0, turn: null, stopped: null });
    await click(q(app.host, "mode-active_drafting"));
    await app.type("the quick fox");
    await app.advance(10_000);
    expect(q(app.host, "mode-note")!.textContent).toMatch(/AI is off/);
    expect(all(app.host, "margin-card")).toHaveLength(0);

    app.br.proposals.push(app.card());
    app.br.pass = () => ({ skipped: null, held: [], fired: 1, turn: { recipe: "cut_check", nodeId: app.ids()[0]!, triggerKey: "burst:12", outcome: "card", proposalId: "p_aaaaaaaaaaaa", reason: null, attempts: 1 }, stopped: null });
    await app.advance(30_000);
    expect(all(app.host, "margin-card")).toHaveLength(1);
    expect(q(app.host, "mode-note")!.textContent).toBe("Left a cut check note.");
    await app.unmount();
  });

  it("replay: no pass is asked however long it lasts, switching modes is still allowed, and the margin stays read-only", async () => {
    const app = await mountApp();
    await click(q(app.host, "mode-active_revising"));
    await app.type("the quick fox");
    app.br.proposals.push(app.card());
    await app.advance(10_000);
    const before = app.br.count("agent_pass");
    expect(before).toBeGreaterThan(0);

    await click(q(app.host, "keystroke-1")); // enter replay
    expect(app.view.state.readOnly).toBe(true);
    expect(q(app.host, "mode-replay")!.textContent).toMatch(/Replaying history/);
    await app.advance(120_000);
    expect(app.br.count("agent_pass"), "nothing is asked while replaying").toBe(before);

    // Switching modes mid-replay is allowed, takes effect, and still produces nothing.
    expect(q(app.host, "mode-active_drafting")!.hasAttribute("disabled")).toBe(false);
    await click(q(app.host, "mode-active_drafting"));
    expect(app.br.args<{ mode: string }>("agent_set_mode").map((x) => x.mode)).toEqual(["active_revising", "active_drafting"]);
    await app.advance(60_000);
    expect(app.br.count("agent_pass")).toBe(before);

    // The card that exists is readable and has no control at all — not even the mute.
    expect(all(app.host, "margin-card")).toHaveLength(1);
    expect(ids(app.host, "margin-dismiss", "margin-mute", "margin-accept")).toEqual([false, false, false]);

    await click(q(app.host, "return-frontier"));
    expect(ids(app.host, "margin-dismiss", "margin-mute")).toEqual([true, true]);
    await app.advance(30_000);
    expect(app.br.count("agent_pass"), "back in the present, it asks again").toBeGreaterThan(before);
    await app.unmount();
  });
});

describe("a card from the margin agent", () => {
  it("shows its recipe, the row that fired it, what it noticed, and why; a comment can be dismissed and muted, never accepted", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.card());
    await click(q(app.host, "mode-active_revising"));
    await app.advance(10_000);

    expect(all(app.host, "margin-card")).toHaveLength(1);
    expect(q(app.host, "margin-trigger")!.textContent).toBe("cut check · ¶1 · burst 12 · Active mode");
    expect(q(app.host, "margin-noticed")!.textContent).toMatch(/large passage was cut/);
    expect(q(app.host, "margin-rationale")!.textContent).toBe("A reader may still need the setup.");
    expect(q(app.host, "margin-comment-body")!.textContent).toBe("Setting up the referent again would help here.");
    expect(all(app.host, "margin-card")[0]!.textContent).toContain("margin agent");
    expect(q(app.host, "margin-state")!.textContent).toBe("Note");
    expect(ids(app.host, "margin-accept", "margin-modify", "margin-dismiss", "margin-mute")).toEqual([false, false, true, true]);
    expect(q(app.host, "margin-mute")!.textContent).toBe("Mute cut check here");
    await app.unmount();
  });

  it("a comment never goes stale (there is nothing to apply), but an edit card from the same agent does", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.card(), app.card({ proposalId: "p_bbbbbbbbbbbb", kind: "edit", proposedText: "the slow fox", trigger: { recipe: "stall_bridge", nodeId: app.ids()[0]!, burstId: 3, origin: "active" } }));
    await click(q(app.host, "mode-active_revising"));
    await app.advance(10_000);
    expect(all(app.host, "margin-card").map((c) => c.dataset["state"])).toEqual(["pending", "pending"]);

    await app.type(" and more"); // the document moved on
    await app.advance(1_000);
    const states = Object.fromEntries(all(app.host, "margin-card").map((c) => [c.querySelector("[data-testid=margin-trigger]")!.textContent!.split(" · ")[0], c.dataset["state"]]));
    expect(states).toEqual({ "cut check": "pending", "stall bridge": "stale" });
    // The stale edit has Recompute (and the mute); the comment still has Dismiss (and the mute).
    const stale = all(app.host, "margin-card").find((c) => c.dataset["state"] === "stale")!;
    expect([...stale.querySelectorAll("button")].map((x) => x.dataset["testid"])).toEqual(["margin-recompute", "margin-mute"]);
    await app.unmount();
  });

  it("the mute is one click: it names the recipe, the card says so, the mode bar lists it, and one click brings it back", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.card());
    await click(q(app.host, "mode-active_revising"));
    await app.advance(10_000);

    await click(q(app.host, "margin-mute"));
    expect(app.br.args<{ docId: string; recipe: string; muted: boolean }>("agent_set_recipe_muted")).toEqual([{ docId: DOC_ID, recipe: "cut_check", muted: true }]);
    expect(q(app.host, "mode-muted")!.textContent).toContain("cut check muted");
    expect(q(app.host, "margin-muted-note")!.textContent).toMatch(/cut check is muted for this document this session/);
    expect(q(app.host, "margin-mute"), "no second mute on a muted recipe").toBeNull();
    expect(q(app.host, "margin-dismiss"), "the card itself is still there to dismiss").not.toBeNull();

    await click(q(app.host, "mode-unmute-cut_check"));
    expect(app.br.args<{ muted: boolean }>("agent_set_recipe_muted").map((x) => x.muted)).toEqual([true, false]);
    expect(q(app.host, "mode-muted")).toBeNull();
    expect(q(app.host, "margin-mute")).not.toBeNull();
    await app.unmount();
  });

  it("dismissing a comment writes no document change", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.card());
    await click(q(app.host, "mode-active_revising"));
    await app.advance(10_000);
    const changes = app.br.changes.length;
    await click(q(app.host, "margin-dismiss"));
    const req = app.br.args<{ req: { resolution: string; change_hash: string | null } }>("proposal_resolve")[0]!.req;
    expect(req).toMatchObject({ resolution: "dismissed", change_hash: null });
    expect(app.br.changes.length).toBe(changes);
    expect(all(app.host, "margin-card").filter((c) => c.dataset["history"] === "false")).toHaveLength(0);
    await app.unmount();
  });

  it("an inline edit from the agent is accepted by slice A's path: ONE human-authored change, no agent author", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.card({ kind: "edit", proposedText: "the slow fox", trigger: { recipe: "stall_bridge", nodeId: app.ids()[0]!, burstId: 3, origin: "active" }, rationale: "A bridge." }));
    await click(q(app.host, "mode-active_revising"));
    await app.advance(10_000);
    expect(ids(app.host, "margin-accept", "margin-modify", "margin-dismiss", "margin-mute")).toEqual([true, true, true, true]);
    expect(q(app.host, "margin-trigger")!.textContent).toBe("stall bridge · ¶1 · burst 3 · Active mode");

    const changes = app.br.changes.length;
    await click(q(app.host, "margin-accept"));
    expect(app.view.state.doc.toString()).toBe(`the slow fox\n\n${SECOND}`);
    expect(app.br.changes.length).toBe(changes + 1);
    expect(new Set(app.br.metas.map((m) => m.author))).toEqual(new Set([HUMAN_A]));
    assertNoAgentAuthors(app.br.doc(), [HUMAN_A]);
    expect(ids(app.host, "margin-mute"), "a resolved card offers no mute").toEqual([false]);
    await app.unmount();
  });
});

describe("Whole-Work Upgrade", () => {
  it("is a manual Summoned action: it sends the document as it is now, and says what it made", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.sweep = () => doneSweep({ cards: 2, turns: [] });
    expect(q(app.host, "sweep-hint")!.textContent).toMatch(/up to five notes/);
    expect(app.br.count("agent_whole_work"), "never automatic").toBe(0);

    await click(q(app.host, "sweep-start"));
    const call = app.br.args<{ req: { paragraphs: { text: string }[]; base_heads: string[]; replaying: boolean }; profile: string }>("agent_whole_work");
    expect(call).toHaveLength(1);
    expect(call[0]!.profile).toBe("active_revising");
    expect(call[0]!.req.paragraphs.map((p) => p.text)).toEqual(["the quick fox", SECOND]);
    expect(call[0]!.req.base_heads).toEqual(heads(app.br));
    expect(q(app.host, "sweep-note")!.textContent).toBe("Done: 2 notes.");
    await app.advance(120_000);
    expect(app.br.count("agent_whole_work"), "still only the one the author asked for").toBe(1);
    await app.unmount();
  });

  it("uses the profile the author chose, and is off in an Active mode (with the reason) and while replaying", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    const select = q(app.host, "sweep-profile") as HTMLSelectElement;
    await act(async () => {
      select.value = "active_drafting";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await click(q(app.host, "sweep-start"));
    expect(app.br.args<{ profile: string }>("agent_whole_work")[0]!.profile).toBe("active_drafting");

    await click(q(app.host, "mode-active_revising"));
    expect(q(app.host, "sweep-start")!.hasAttribute("disabled")).toBe(true);
    expect(q(app.host, "sweep-hint")!.textContent).toMatch(/Summoned-mode action/);
    await click(q(app.host, "mode-summoned"));
    expect(q(app.host, "sweep-start")!.hasAttribute("disabled")).toBe(false);
    await click(q(app.host, "keystroke-1"));
    expect(q(app.host, "sweep-start")!.hasAttribute("disabled")).toBe(true);
    expect(q(app.host, "sweep-hint")!.textContent).toMatch(/Replaying history/);
    await app.unmount();
  });

  it("is cancellable mid-sweep without waiting behind the sweep, leaves the cards in place, and never blocks typing", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.card());
    const running = deferred<AgentSweepResult>();
    app.br.sweep = () => running.promise;
    await click(q(app.host, "sweep-start"));
    expect(q(app.host, "sweep-cancel")).not.toBeNull();
    expect(q(app.host, "sweep-start")).toBeNull();
    expect(q(app.host, "sweep-hint")!.textContent).toMatch(/Sweeping/);

    // The sweep is in flight. The author keeps typing: the write is NOT queued behind it.
    const changesBefore = app.br.changes.length;
    await app.type(" and typing continues");
    expect(app.br.changes.length, "typing is persisted while the sweep is still running").toBe(changesBefore + 1);

    await click(q(app.host, "sweep-cancel"));
    expect(app.br.count("agent_cancel"), "cancel reached Rust while the sweep was still running").toBe(1);
    running.resolve({ skipped: null, turns: [], cards: 1, cancelled: true, capped: false, held: [], stopped: null });
    await flush();
    expect(q(app.host, "sweep-note")!.textContent).toBe("Cancelled. 1 note made so far, and left in place.");
    expect(q(app.host, "sweep-start")).not.toBeNull();
    await app.advance(10_000);
    expect(all(app.host, "margin-card"), "the card already made is still there").toHaveLength(1);
    await app.unmount();
  });
});

describe("the desktop adapter keeps the agent off the write chain", () => {
  const META: ChangeMeta = { doc_id: DOC_ID, hash: "c".repeat(64), actor: "22".repeat(16), seq: 1, author: HUMAN_A, am_time_s: 1, deps: [], ingested_ms: 1, heads: [], texts: [] };
  const BATCH: EventsBatch = { doc_id: DOC_ID, rows: [], births: [], ends: [] };

  it("a model call in flight does not hold up append_change, append_events, or agent_cancel", async () => {
    const never = new Promise<never>(() => undefined);
    const order: string[] = [];
    const s = createTauriStorage((async (cmd: string) => {
      order.push(cmd);
      if (cmd === "agent_pass" || cmd === "agent_whole_work") return never;
      if (cmd === "agent_cancel") return true;
      return { commitSeq: order.length };
    }) as InvokeFn);
    const snapshot = { doc_id: DOC_ID, paragraphs: [], base_heads: ["a".repeat(64)], replaying: false };
    void s.agentPass(snapshot);
    void s.agentWholeWork(snapshot, "active_revising");
    await expect(s.appendChanges(new Uint8Array([1]), META)).resolves.toMatchObject({ kind: "durable" });
    await expect(s.appendEvents(BATCH)).resolves.toMatchObject({ kind: "durable" });
    await expect(s.agentCancel(DOC_ID)).resolves.toBe(true);
    expect(order).toEqual(["agent_pass", "agent_whole_work", "append_change", "append_events", "agent_cancel"]);
  });

  it("answers that are not the contract are refused rather than trusted", async () => {
    const wrong = createTauriStorage((async () => ({ nonsense: true })) as InvokeFn);
    await expect(wrong.agentSession(DOC_ID)).rejects.toThrow(/agent session/);
    await expect(wrong.agentPass({ doc_id: DOC_ID, paragraphs: [], base_heads: ["a".repeat(64)], replaying: false })).rejects.toThrow(/pass report/);
    await expect(wrong.agentWholeWork({ doc_id: DOC_ID, paragraphs: [], base_heads: ["a".repeat(64)], replaying: false }, "active_revising")).rejects.toThrow(/sweep report/);
    await expect(wrong.agentCancel(DOC_ID)).rejects.toThrow(/boolean/);
  });
});
