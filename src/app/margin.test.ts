// @vitest-environment jsdom
// The margin, end to end (Phase 4 slice A): the whole app over a fake Tauri bridge, a real EditorView and a real
// Automerge document. The bridge keeps proposals and threads in memory and records every command, but it is NOT where
// the rules live: Accept / Modify apply through the editor (one human-authored change), the bridge only stores what the
// webview sends and refuses a resolution that names a change it has not seen (as the Rust store does).
import * as A from "@automerge/automerge/slim";
import { EditorView } from "@codemirror/view";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { DOC_ID, HUMAN_A } from "../automerge/testkit";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import { provenanceSpans } from "../core/attribution/marks";
import type { ProposalDto, ThreadDto } from "../core/proposals/state";
import type { StetDoc } from "../core/schema/doc";
import { nodeDotLines } from "../editor/gutter";
import { encodeDocFrame } from "../storage/frame";
import { createMemoryStorage } from "../storage/memory";
import type { EventsBatch } from "../storage/port";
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

/** Let the adapter's serialised invoke chain drain: several reads and writes queue behind one another. */
async function flush(): Promise<void> {
  await act(async () => {
    for (let round = 0; round < 4; round++) {
      for (let i = 0; i < 40; i++) await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0)); // only setInterval is faked in these tests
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
const typeInto = async (el: HTMLElement | null, value: string) => {
  expect(el, "field to type into").not.toBeNull();
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(el, value);
    el!.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

// ---------------------------------------------------------------------------------------------------------------------

interface Bridge {
  invoke: InvokeFn;
  changes: Uint8Array[];
  batches: EventsBatch[];
  commands: string[];
  calls: { cmd: string; args: unknown }[];
  /** The `x-stet-meta` header of each `append_change`, as Rust would receive it. */
  metas: { author?: string | null }[];
  proposals: ProposalDto[];
  threads: ThreadDto[];
  /** The document as the store would rebuild it from the stored changes. */
  doc(): A.Doc<StetDoc>;
}

function bridge(): Bridge {
  let commitSeq = 0;
  let ids = 0;
  // Digits map to DISTINCT letters: replacing every digit with "b" made id 1 and id 2 the same string, so a
  // thread and its messages (or two messages) shared an id — which the real minter never does.
  const mint = (p: string) => `${p}${String(++ids).padStart(12, "a").replace(/\d/g, (d) => "abcdefghij"[Number(d)]!)}`;
  const hashes = () => new Set(b.changes.map((c) => A.decodeChange(c).hash));
  const b: Bridge = {
    changes: [],
    batches: [],
    commands: [],
    calls: [],
    metas: [],
    proposals: [],
    threads: [],
    doc: () => A.applyChanges(A.init<StetDoc>(), b.changes)[0],
    invoke: (async (cmd: string, args?: unknown, options?: { headers?: Record<string, string> }) => {
      b.commands.push(cmd);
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
          b.batches.push((args as { batch: EventsBatch }).batch);
          return { commitSeq: ++commitSeq };
        case "l2_bursts":
        case "lineage_index":
        case "lineage_paragraph_map":
          return [];
        case "model_configs":
          return [];
        case "taste_profile":
          return {
            traits: [],
            rules: [],
            settings: { docId: DOC_ID, docScope: "global", globalResetAtMs: null, docResetAtMs: null, vaultOnly: false },
            effective: { traits: [], rules: [], negative: [], omitted: 0, omittedIds: [] },
          };
        case "proposal_list":
          return b.proposals.map((p) => ({ ...p })); // IPC always answers fresh objects
        case "thread_list":
          return b.threads.map((t) => ({ ...t, messages: [...t.messages], edges: [...t.edges] }));
        case "proposal_resolve": {
          const r = (a as { req: { proposal_id: string; resolution: ProposalDto["resolution"]; final_text: string | null; change_hash: string | null } }).req;
          const p = b.proposals.find((x) => x.proposalId === r.proposal_id)!;
          if (r.resolution !== "dismissed" && !(r.change_hash && hashes().has(r.change_hash))) {
            throw { code: "refused", message: "the named change is not stored for this document" };
          }
          Object.assign(p, { resolution: r.resolution, resolvedMs: 1, finalText: r.final_text, acceptedChangeHash: r.change_hash, resolvedTx: ++commitSeq });
          return { commitSeq: ++commitSeq };
        }
        case "proposal_recompute": {
          const r = (a as { req: { proposal_id: string; node_id: string; base_heads: string[]; before_text: string } }).req;
          const old = b.proposals.find((x) => x.proposalId === r.proposal_id)!;
          const neu: ProposalDto = {
            ...old,
            proposalId: mint("p_"),
            nodeId: r.node_id,
            baseHeads: r.base_heads,
            beforeText: r.before_text,
            proposedText: `${r.before_text} (recomputed)`,
            createdMs: old.createdMs + 1,
            supersededBy: null,
          };
          old.supersededBy = neu.proposalId;
          b.proposals.push(neu);
          return neu;
        }
        case "proposal_request": {
          const r = (a as { req: { node_id: string; base_heads: string[]; before_text: string; instruction: string } }).req;
          const t: ThreadDto = {
            threadId: mint("t_"),
            docId: DOC_ID,
            nodeId: r.node_id,
            status: "open",
            createdMs: 10,
            messages: [{ msgId: mint("m_"), authorPubkey: HUMAN_A, body: r.instruction, createdMs: 10 }],
            edges: [],
          };
          b.threads.push(t);
          const p: ProposalDto = {
            proposalId: mint("p_"),
            threadId: t.threadId,
            docId: DOC_ID,
            nodeId: r.node_id,
            agentPubkey: AGENT_A,
            baseHeads: r.base_heads,
            beforeText: r.before_text,
            proposedText: "A REWRITTEN PARAGRAPH",
            createdMs: 11,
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
          };
          b.proposals.push(p);
          return p;
        }
        case "thread_create": {
          const t: ThreadDto = {
            threadId: mint("t_"),
            docId: DOC_ID,
            nodeId: (a as { nodeId: string }).nodeId,
            status: "open",
            createdMs: 10,
            messages: [{ msgId: mint("m_"), authorPubkey: HUMAN_A, body: (a as { body: string }).body, createdMs: 10 }],
            edges: [],
          };
          b.threads.push(t);
          return { id: t.threadId, commitSeq: ++commitSeq };
        }
        case "thread_reply": {
          const args = a as { threadId: string; body: string; parents?: string[]; kind?: "reply" | "merge" };
          const t = b.threads.find((x) => x.threadId === args.threadId)!;
          const id = mint("m_");
          t.messages.push({ msgId: id, authorPubkey: HUMAN_A, body: args.body, createdMs: 20 });
          for (const p of args.parents ?? []) {
            t.edges.push({ childMsgId: id, parentMsgId: p, kind: args.kind ?? "reply" });
          }
          return { id, commitSeq: ++commitSeq };
        }
        case "thread_set_status": {
          b.threads.find((x) => x.threadId === (a as { threadId: string }).threadId)!.status = (a as { status: "open" | "resolved" }).status;
          return { commitSeq: ++commitSeq };
        }
        default:
          throw new Error(`unexpected invoke command: ${cmd}`);
      }
    }) as InvokeFn,
  };
  return b;
}

const heads = (br: Bridge) => [...A.getHeads(br.doc())];

async function mountApp(br = bridge()) {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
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
  /** The pane polls the margin on its slow timer: this is "the agent's proposal arrived out of band". */
  const poll = async () => {
    await act(async () => {
      vi.advanceTimersByTime(10_000);
    });
    await flush();
  };
  const ids = () => nodeDotLines(view.state).map((d) => d.id);
  const text = (i: number) => {
    const d = nodeDotLines(view.state)[i]!;
    return view.state.doc.lineAt(d.from).text;
  };
  const dto = (over: Partial<ProposalDto> = {}): ProposalDto => ({
    proposalId: "p_aaaaaaaaaaaa",
    threadId: null,
    docId: DOC_ID,
    nodeId: ids()[0]!,
    agentPubkey: AGENT_A,
    baseHeads: heads(br),
    beforeText: text(0),
    proposedText: "the slow fox",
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
  });
  return { br, host, root, view, type, poll, ids, text, dto, unmount: async () => { await act(async () => root.unmount()); host.remove(); } };
}

const SECOND = "the second paragraph stays put";
const stateOf = (host: HTMLElement) => all(host, "margin-card").map((c) => c.dataset["state"]);
const controlIds = (host: HTMLElement) =>
  [...host.querySelectorAll<HTMLElement>("[data-testid=margin-card] button, [data-testid=margin-card] [data-testid^=margin-]")]
    .map((e) => e.dataset["testid"])
    .filter((t): t is string => !!t && ["margin-accept", "margin-modify", "margin-dismiss", "margin-recompute"].includes(t));

describe("the empty margin", () => {
  it("says there are no notes, offers a way to make one, and takes no focus", async () => {
    const app = await mountApp();
    expect(q(app.host, "margin")).not.toBeNull();
    expect(q(app.host, "margin-empty")!.textContent).toContain("No notes yet.");
    expect(all(app.host, "margin-card")).toHaveLength(0);
    expect(document.activeElement === document.body || !q(app.host, "margin")!.contains(document.activeElement)).toBe(true);
    await app.unmount();
  });

  it("in the browser build it says nothing is stored and disables the compose box", async () => {
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    await act(async () => root.render(createElement(App, { storage: createMemoryStorage() })));
    await waitForEditor(host);
    await flush();
    expect(q(host, "margin-unavailable")!.textContent).toMatch(/browser build stores nothing/);
    expect(q(host, "margin-compose-text")!.hasAttribute("disabled")).toBe(true);
    expect(q(host, "margin-empty")).not.toBeNull();
    await act(async () => root.unmount());
    host.remove();
  });
});

describe("accept", () => {
  it("applies ONE human-authored change, marks it, records it by its hash, and the card says accepted", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.dto());
    await app.poll();

    expect(stateOf(app.host)).toEqual(["pending"]);
    expect(controlIds(app.host)).toEqual(["margin-accept", "margin-modify", "margin-dismiss"]);
    expect(q(app.host, "margin-anchor-text")!.textContent).toBe("the quick fox");
    expect(q(app.host, "margin-where")!.textContent).toBe("¶1");

    const changesBefore = app.br.changes.length;
    await click(q(app.host, "margin-accept"));

    // The document: verbatim, exactly one more change, human-authored, no agent author anywhere.
    expect(app.view.state.doc.toString()).toBe(`the slow fox\n\n${SECOND}`);
    expect(app.br.changes.length).toBe(changesBefore + 1);
    const doc = app.br.doc();
    expect(doc.body).toBe(`the slow fox\n\n${SECOND}`);
    expect(() => assertNoAgentAuthors(doc, [HUMAN_A])).not.toThrow();
    const last = A.decodeChange(app.br.changes.at(-1)!);
    expect(A.getChangesMetaSince(doc, []).find((m) => m.hash === last.hash)!.author).toBe(HUMAN_A);
    // What Rust receives for EVERY stored change names the human as author. (Rust refuses an acceptance whose change it
    // cannot show was human-authored; `decodeChange` carries no author, so this is a regression guard for `describeChange`.)
    expect(app.br.metas.length).toBe(app.br.changes.length);
    expect(app.br.metas.map((m) => m.author)).toEqual(app.br.changes.map(() => HUMAN_A));
    expect(provenanceSpans(doc)).toEqual([{ start: 0, end: 12, proposal: "p_aaaaaaaaaaaa", modified: false }]);

    // The record names that very change.
    const resolve = app.br.calls.find((c) => c.cmd === "proposal_resolve")!.args as { req: Record<string, unknown> };
    expect(resolve.req).toMatchObject({ proposal_id: "p_aaaaaaaaaaaa", resolution: "accepted", final_text: null, change_hash: last.hash, observed_node_text: "the quick fox" });
    expect(app.br.proposals[0]!.resolution).toBe("accepted");

    // The card is history now: hidden by default, and when shown it has no controls.
    expect(all(app.host, "margin-card")).toHaveLength(0);
    await click(q(app.host, "margin-history-toggle"));
    expect(stateOf(app.host)).toEqual(["accepted"]);
    expect(controlIds(app.host)).toEqual([]);
    expect(q(app.host, "margin-state")!.textContent).toBe("Accepted as proposed");
    // And the editor shows the provenance underline.
    expect(app.host.querySelectorAll(".cm-ai-span").length).toBeGreaterThan(0);
    await app.unmount();
  });
});

describe("stale", () => {
  it("shows 'stale' with exactly one action, Recompute; no auto-rebase; recompute adds a NEW proposal and keeps the old row", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.dto());
    await app.poll();
    expect(stateOf(app.host)).toEqual(["pending"]);

    // The author keeps typing (anywhere): the heads move, so the card turns stale at once, without a reload.
    await app.type(" And more.");
    expect(stateOf(app.host)).toEqual(["stale"]);
    expect(q(app.host, "margin-state")!.textContent).toBe("stale");
    expect(q(app.host, "margin-stale-reason")!.textContent).toMatch(/can no longer be applied safely/);
    expect(controlIds(app.host)).toEqual(["margin-recompute"]);

    // Nothing can apply it: the stale card has no Accept, and the document is as the author left it.
    const bodyBefore = app.view.state.doc.toString();
    const changesBefore = app.br.changes.length;
    expect(q(app.host, "margin-accept")).toBeNull();

    await click(q(app.host, "margin-recompute"));
    const rec = app.br.calls.find((c) => c.cmd === "proposal_recompute")!.args as { req: Record<string, unknown> };
    expect(rec.req).toMatchObject({ proposal_id: "p_aaaaaaaaaaaa", node_id: app.ids()[0], before_text: "the quick fox", base_heads: heads(app.br) });
    expect(app.view.state.doc.toString()).toBe(bodyBefore); // recompute never writes the document
    expect(app.br.changes.length).toBe(changesBefore);

    // Two rows exist; the stale one is history (and has no Recompute left), the new one is fresh and actionable.
    expect(app.br.proposals).toHaveLength(2);
    expect(app.br.proposals[0]!.resolution).toBeNull();
    expect(stateOf(app.host)).toEqual(["pending"]);
    expect(controlIds(app.host)).toEqual(["margin-accept", "margin-modify", "margin-dismiss"]);
    await click(q(app.host, "margin-history-toggle"));
    expect(stateOf(app.host).sort()).toEqual(["pending", "superseded"]);
    await app.unmount();
  });

  it("a stale accept is refused by the editor itself even if the card were stale-blind: nothing is applied", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    const p = app.dto();
    app.br.proposals.push(p);
    await app.poll();
    // Move the heads, then act on the OLD (pre-render) card: the click lands after the doc moved but before the re-render
    // could hide the button. Simulated by typing and clicking in one act.
    const accept = q(app.host, "margin-accept")!;
    await act(async () => {
      app.view.dispatch({ changes: { from: app.view.state.doc.length, insert: "!" } });
      accept.click();
    });
    await flush();
    expect(app.view.state.doc.toString()).toBe(`the quick fox\n\n${SECOND}!`);
    expect(app.br.calls.some((c) => c.cmd === "proposal_resolve")).toBe(false);
    expect(app.br.proposals[0]!.resolution).toBeNull();
    expect(stateOf(app.host)).toEqual(["stale"]);
    await app.unmount();
  });
});

describe("modify", () => {
  it("edits in the card with a live diff preview; the document receives final_text with ai + ai_modified", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.dto());
    await app.poll();

    await click(q(app.host, "margin-modify"));
    const field = q(app.host, "margin-modify-text") as HTMLTextAreaElement;
    expect(field.value).toBe("the slow fox");
    // Unchanged from the proposal: nothing to apply, and it says why.
    expect(q(app.host, "margin-apply-modify")!.hasAttribute("disabled")).toBe(true);
    expect(q(app.host, "margin-modify-problem")!.textContent).toMatch(/accept it/);

    // The diff preview is against the ORIGINAL paragraph and follows every edit.
    const preview = () => q(app.host, "margin-diff")!;
    expect([...preview().querySelectorAll("ins")].map((e) => e.textContent!.trim())).toEqual(["slow"]);
    await typeInto(field, "the sluggish fox");
    expect([...preview().querySelectorAll("ins")].map((e) => e.textContent!.trim())).toEqual(["sluggish"]);
    expect([...preview().querySelectorAll("del")].map((e) => e.textContent!.trim())).toEqual(["quick"]);
    await typeInto(field, "the sluggish fox, truly");
    // Every edit re-renders the preview: the new words are in it, as insertions.
    expect([...preview().querySelectorAll("ins")].map((e) => e.textContent).join("")).toContain("truly");
    expect(preview().textContent).toContain("sluggish");

    // A blank line would be two paragraphs: refused in the card, before anything is applied.
    await typeInto(field, "one\n\ntwo");
    expect(q(app.host, "margin-modify-problem")!.textContent).toMatch(/no blank lines/);
    expect(q(app.host, "margin-apply-modify")!.hasAttribute("disabled")).toBe(true);

    await typeInto(field, "the sluggish fox");
    const changesBefore = app.br.changes.length;
    await click(q(app.host, "margin-apply-modify"));

    expect(app.view.state.doc.toString()).toBe(`the sluggish fox\n\n${SECOND}`);
    expect(app.br.changes.length).toBe(changesBefore + 1);
    const doc = app.br.doc();
    expect(() => assertNoAgentAuthors(doc, [HUMAN_A])).not.toThrow();
    expect(provenanceSpans(doc)).toEqual([{ start: 0, end: 16, proposal: "p_aaaaaaaaaaaa", modified: true }]);
    const last = A.decodeChange(app.br.changes.at(-1)!);
    const resolve = app.br.calls.find((c) => c.cmd === "proposal_resolve")!.args as { req: Record<string, unknown> };
    expect(resolve.req).toMatchObject({ resolution: "modified", final_text: "the sluggish fox", change_hash: last.hash });
    // Both diffs remain derivable from the stored row.
    expect(app.br.proposals[0]).toMatchObject({ beforeText: "the quick fox", proposedText: "the slow fox", finalText: "the sluggish fox", resolution: "modified" });
    await click(q(app.host, "margin-history-toggle"));
    expect(q(app.host, "margin-state")!.textContent).toBe("Accepted after you rewrote it");
    expect(all(app.host, "margin-diff")).toHaveLength(2); // what the agent proposed, and what you changed in it
    await app.unmount();
  });

  it("Cancel leaves the document alone", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.dto());
    await app.poll();
    const changesBefore = app.br.changes.length;
    await click(q(app.host, "margin-modify"));
    await typeInto(q(app.host, "margin-modify-text"), "something else");
    await click(q(app.host, "margin-cancel-modify"));
    expect(q(app.host, "margin-modify-text")).toBeNull();
    expect(app.br.changes.length).toBe(changesBefore);
    expect(stateOf(app.host)).toEqual(["pending"]);
    await app.unmount();
  });
});

describe("dismiss", () => {
  it("writes NO document change: only the record (and, in Rust, the rejection event)", async () => {
    const app = await mountApp();
    await app.type(`the quick fox\n\n${SECOND}`);
    app.br.proposals.push(app.dto());
    await app.poll();
    const changesBefore = app.br.changes.length;
    const batchesBefore = app.br.batches.length;
    const bodyBefore = app.view.state.doc.toString();

    await click(q(app.host, "margin-dismiss"));

    expect(app.br.changes.length).toBe(changesBefore); // not one Automerge change
    expect(app.br.batches.length).toBe(batchesBefore);
    expect(app.view.state.doc.toString()).toBe(bodyBefore);
    expect(A.getChangesMetaSince(app.br.doc(), []).length).toBe(changesBefore);
    const resolve = app.br.calls.find((c) => c.cmd === "proposal_resolve")!.args as { req: Record<string, unknown> };
    expect(resolve.req).toEqual({ proposal_id: "p_aaaaaaaaaaaa", resolution: "dismissed", final_text: null, change_hash: null, observed_node_text: null });
    expect(app.br.proposals[0]!.resolution).toBe("dismissed");
    expect(provenanceSpans(app.br.doc())).toEqual([]);
    await app.unmount();
  });
});

describe("replay", () => {
  it("the margin is read-only: cards show, no card has a control, the compose box is off, and nothing is accepted", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    app.br.proposals.push(app.dto());
    await app.poll();
    expect(controlIds(app.host)).toEqual(["margin-accept", "margin-modify", "margin-dismiss"]);

    await click(q(app.host, "keystroke-1"));
    expect(app.view.state.readOnly).toBe(true);
    expect(q(app.host, "margin")!.dataset["readonly"]).toBe("true");
    expect(q(app.host, "margin-readonly")!.textContent).toMatch(/read-only/);
    expect(all(app.host, "margin-card")).toHaveLength(1); // still readable
    expect(controlIds(app.host)).toEqual([]);
    expect(q(app.host, "margin-compose-text")!.hasAttribute("disabled")).toBe(true);
    expect(q(app.host, "margin-comment")!.hasAttribute("disabled")).toBe(true);
    expect(app.br.calls.some((c) => c.cmd === "proposal_resolve")).toBe(false);

    await click(q(app.host, "return-frontier"));
    expect(controlIds(app.host)).toEqual(["margin-accept", "margin-modify", "margin-dismiss"]);
    await app.unmount();
  });
});

describe("the margin never steals the cursor", () => {
  it("a proposal arriving, a click on Accept and a card update leave focus where the author had it", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    const content = app.host.querySelector<HTMLElement>(".cm-content")!;
    content.focus();
    expect(document.activeElement).toBe(content);

    app.br.proposals.push(app.dto());
    await app.poll();
    expect(all(app.host, "margin-card")).toHaveLength(1);
    expect(document.activeElement).toBe(content);

    // A real click blurs a focused editor via `mousedown`; the margin's buttons swallow it.
    const accept = q(app.host, "margin-accept")!;
    const down = new MouseEvent("mousedown", { bubbles: true, cancelable: true });
    accept.dispatchEvent(down);
    expect(down.defaultPrevented).toBe(true);
    await click(accept);
    expect(document.activeElement).toBe(content);
    await app.unmount();
  });
});

describe("threads", () => {
  it("comment on the cursor's paragraph, reply, resolve", async () => {
    const app = await mountApp();
    await app.type(`first paragraph\n\n${SECOND}`);
    // Cursor in the second paragraph.
    await act(async () => app.view.dispatch({ selection: { anchor: app.view.state.doc.length - 3 } }));
    await flush();
    expect(q(app.host, "margin-compose-text")!.getAttribute("aria-label")).toBe("Comment on ¶2, or ask for an edit");

    await typeInto(q(app.host, "margin-compose-text"), "is this the right word?");
    await click(q(app.host, "margin-comment"));
    const call = app.br.calls.find((c) => c.cmd === "thread_create")!.args as { nodeId: string; body: string };
    expect(call).toMatchObject({ nodeId: app.ids()[1], body: "is this the right word?" });
    expect(stateOf(app.host)).toEqual(["open"]);
    expect(q(app.host, "margin-where")!.textContent).toBe("¶2");
    expect(q(app.host, "margin-anchor-text")!.textContent).toBe(SECOND);

    await typeInto(q(app.host, "margin-reply-text"), "no, 'stays' is better");
    await click(q(app.host, "margin-reply"));
    expect(app.br.threads[0]!.messages.map((m) => m.body)).toEqual(["is this the right word?", "no, 'stays' is better"]);
    await click(q(app.host, "margin-resolve"));
    expect(app.br.threads[0]!.status).toBe("resolved");
    expect(all(app.host, "margin-card")).toHaveLength(0); // resolved threads are history
    await click(q(app.host, "margin-history-toggle"));
    expect(controlIds(app.host)).toEqual([]);
    expect(q(app.host, "margin-reopen")).not.toBeNull();
    // Comments never touch the document.
    expect(app.br.doc().body).toBe(`first paragraph\n\n${SECOND}`);
    await app.unmount();
  });

  it("a reply hangs one level under the comment it answers, and collapse hides only its replies", async () => {
    const app = await mountApp();
    await app.type(`first paragraph\n\n${SECOND}`);
    await act(async () => app.view.dispatch({ selection: { anchor: app.view.state.doc.length - 3 } }));
    await flush();
    await typeInto(q(app.host, "margin-compose-text"), "is this the right word?");
    await click(q(app.host, "margin-comment"));

    const rootId = q(app.host, "margin-thread-node")!.dataset["msgId"]!;
    await click(q(app.host, `margin-reply-to-${rootId}`));
    await typeInto(q(app.host, "margin-reply-to-text"), "it is");
    await click(q(app.host, `margin-send-reply-${rootId}`));

    // The parent travels with the reply: that is the whole difference between a comment and a reply.
    const call = app.br.calls.filter((c) => c.cmd === "thread_reply").at(-1)!.args as { parents?: string[] };
    expect(call.parents).toEqual([rootId]);

    await app.poll();
    expect(all(app.host, "margin-thread-node").map((n) => n.dataset["depth"])).toEqual(["0", "1"]);
    expect(all(app.host, "margin-thread-replies")[0]!.textContent).toContain("it is");

    await click(q(app.host, "margin-thread-collapse"));
    expect(all(app.host, "margin-thread-node")).toHaveLength(1);
    expect(q(app.host, "margin-thread-collapse")!.getAttribute("aria-expanded")).toBe("false");
    // Comments never touch the document, replies included.
    expect(app.br.doc().body).toBe(`first paragraph\n\n${SECOND}`);
    await app.unmount();
  });

  it("draws a merge as one reply with a pill, and a link as a flair, never as nesting", async () => {
    const br = bridge();
    const app = await mountApp(br);
    await app.type(`first paragraph\n\n${SECOND}`);
    br.threads.push({
      threadId: "t_aaaaaaaaaaaa",
      docId: DOC_ID,
      nodeId: app.ids()[1]!,
      status: "open",
      createdMs: 50,
      messages: [
        { msgId: "m_aaaaaaaaaaa1", authorPubkey: HUMAN_A, body: "one reading", createdMs: 50 },
        { msgId: "m_aaaaaaaaaaa2", authorPubkey: HUMAN_A, body: "another reading", createdMs: 51 },
        { msgId: "m_aaaaaaaaaaa3", authorPubkey: HUMAN_A, body: "both, in one sentence", createdMs: 52 },
      ],
      edges: [
        { childMsgId: "m_aaaaaaaaaaa3", parentMsgId: "m_aaaaaaaaaaa1", kind: "merge" },
        { childMsgId: "m_aaaaaaaaaaa3", parentMsgId: "m_aaaaaaaaaaa2", kind: "merge" },
        { childMsgId: "m_aaaaaaaaaaa2", parentMsgId: "m_aaaaaaaaaaa1", kind: "contradicts" },
      ],
    });
    await app.poll();

    // DOM order: the merge hangs inside the FIRST parent, so it is met before the second root.
    expect(all(app.host, "margin-thread-node").map((n) => n.dataset["depth"])).toEqual(["0", "1", "0"]);
    expect(all(app.host, "margin-merge-pill").map((p) => p.textContent)).toEqual(["merged from 2 replies"]);
    expect(all(app.host, "margin-flair").map((f) => f.textContent)).toEqual(["contradicts"]);
    expect(all(app.host, "margin-thread-replies")).toHaveLength(1);
    await app.unmount();
  });

  it("'Ask for an edit' sends the paragraph and the live heads, and the answer is a pending proposal, not an edit", async () => {
    const app = await mountApp();
    await app.type("the quick fox");
    await act(async () => app.view.dispatch({ selection: { anchor: 3 } }));
    await flush();
    const changesBefore = app.br.changes.length;
    await typeInto(q(app.host, "margin-compose-text"), "make it slower");
    await click(q(app.host, "margin-ask"));
    const req = (app.br.calls.find((c) => c.cmd === "proposal_request")!.args as { req: Record<string, unknown> }).req;
    expect(req).toMatchObject({ doc_id: DOC_ID, node_id: app.ids()[0], thread_id: null, instruction: "make it slower", before_text: "the quick fox", base_heads: heads(app.br) });
    expect(app.br.changes.length).toBe(changesBefore); // proposing wrote nothing to the document
    expect(app.view.state.doc.toString()).toBe("the quick fox");
    expect(stateOf(app.host).sort()).toEqual(["open", "pending"]);
    await app.unmount();
  });

  it("an AI that is off answers in words on the compose box, and nothing changes", async () => {
    const br = bridge();
    const real = br.invoke;
    br.invoke = (async (cmd: string, args?: unknown) => {
      if (cmd === "proposal_request") throw { code: "model", message: "AI is off: the Main Writing Agent is not enabled in Settings" };
      return real(cmd, args as never);
    }) as InvokeFn;
    const app = await mountApp(br);
    await app.type("the quick fox");
    await act(async () => app.view.dispatch({ selection: { anchor: 3 } }));
    await flush();
    await typeInto(q(app.host, "margin-compose-text"), "make it slower");
    await click(q(app.host, "margin-ask"));
    expect(q(app.host, "margin-compose-error")!.textContent).toBe("AI is off: the Main Writing Agent is not enabled in Settings");
    expect(all(app.host, "margin-card")).toHaveLength(0);
    await app.unmount();
  });
});
