// @vitest-environment jsdom
// Phase 4 slice A, the part that can corrupt text: applying a proposal. Driven through a REAL EditorView over a REAL
// Automerge doc, like lineage.test.ts. One test per resolution that touches the document, each asserting the change is
// human-authored, the marks are right and `assertNoAgentAuthors` passes; plus both staleness conditions and the proof
// that check and apply cannot be separated.
import * as A from "@automerge/automerge/slim";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import type { DocRef } from "../automerge/cmBinding";
import { ensureReady } from "../automerge/init";
import { AGENT, HUMAN_A, docWith } from "../automerge/testkit";
import { assertNoAgentAuthors } from "../core/attribution/invariant";
import { aiSpans, provenanceSpans } from "../core/attribution/marks";
import { paraEntriesOf } from "../core/events/derive";
import type { StetDoc } from "../core/schema/doc";
import { createEditor } from "./createEditor";
import type { EditorHandle } from "./createEditor";
import type { ApplyInput } from "./proposals";
import { seededMint } from "./testkit";
import type { LocalChange } from "./session";
import { describeChange } from "./persist";
// The source as text, so one test can assert the mechanism is where the header says it is.
import proposalsSource from "./proposals.ts?raw";

beforeAll(ensureReady);
beforeAll(() => {
  const rect = { x: 0, y: 0, top: 0, left: 0, right: 0, bottom: 0, width: 0, height: 0, toJSON() {} };
  Range.prototype.getBoundingClientRect = () => rect as DOMRect;
  Range.prototype.getClientRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: function* () {} }) as unknown as DOMRectList;
});

const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;
const headsOf = (d: A.Doc<StetDoc>) => [...A.getHeads(d)];

let open: EditorHandle[] = [];
afterEach(() => {
  open.forEach((e) => e.dispose());
  open = [];
});

const PID = "p_abcdefghijkl";

/** An editor over `text`, recording every local change the way the persistence hook sees it. */
function rig(text: string) {
  const ref: DocRef = { doc: docWith(text, HUMAN_A) };
  const parent = document.createElement("div");
  document.body.appendChild(parent);
  const seen: LocalChange[] = [];
  const ed = createEditor({ parent, doc: ref, config: { mint: seededMint(7), now: () => 1_000 }, onLocalChange: (c) => void seen.push(c) });
  open.push(ed);
  seen.length = 0; // the load's repair change is not what these tests are about
  const para = (i: number) => ed.session.paragraphs()[i]!;
  const textOf = (i: number) => ref.doc.body.slice(para(i).start, para(i).end);
  /** What a proposal for paragraph `i` would be computed against, taken now. */
  const proposalFor = (i: number, text: string, over: Partial<ApplyInput> = {}): ApplyInput => ({
    proposalId: PID,
    nodeId: para(i).id,
    baseHeads: headsOf(ref.doc),
    beforeText: textOf(i),
    text,
    modified: false,
    ...over,
  });
  return { ref, ed, seen, para, textOf, proposalFor };
}

const SECOND = "the second paragraph stays put";

describe("accept", () => {
  it("proposals::accept_is_one_human_authored_change_with_the_ai_mark", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const before = changeCount(r.ref.doc);
    const id = r.para(0).id;
    const res = r.ed.applyProposal(r.proposalFor(0, "the slow fox"));

    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(changeCount(r.ref.doc)).toBe(before + 1);
    expect(r.ref.doc.body).toBe(`the slow fox\n\n${SECOND}`);
    expect(r.ed.view.state.doc.toString()).toBe(r.ref.doc.body); // CodeMirror followed
    expect(r.ed.session.sync.inSync()).toBe(true);

    // Human-authored: the change's author is the human key, and the invariant holds over the whole history.
    const meta = A.getChangesMetaSince(r.ref.doc, []).at(-1)!;
    expect(meta.author).toBe(HUMAN_A);
    expect(meta.hash).toBe(res.changeHash);
    expect(() => assertNoAgentAuthors(r.ref.doc, [HUMAN_A])).not.toThrow();
    expect(() => assertNoAgentAuthors(r.ref.doc, [AGENT])).toThrow(); // and the check is not vacuous

    // The two scalar marks: `ai` = the proposal id over the paragraph, `ai_modified` absent.
    const p = r.para(0);
    expect(aiSpans(r.ref.doc)).toEqual([{ start: p.start, end: p.end, proposal: PID }]);
    expect(provenanceSpans(r.ref.doc)).toEqual([{ start: p.start, end: p.end, proposal: PID, modified: false }]);
    expect(A.marks(r.ref.doc, ["body"]).some((m) => m.name === "ai_modified")).toBe(false);

    // Identity survives, nothing else moved, nothing needed a second change.
    expect(p.id).toBe(id);
    expect(r.textOf(1)).toBe(SECOND);
    expect(r.ed.session.anomalies).toEqual([]);
    r.ed.session.reconcile();
    expect(changeCount(r.ref.doc)).toBe(before + 1);

    // Persistence saw exactly one local change, with the body patches the deriver needs.
    expect(r.seen).toHaveLength(1);
    expect(r.seen[0]!.tr).toBeNull();
    expect(r.seen[0]!.patches.length).toBeGreaterThan(0);
    expect(res.observedNodeText).toBe("the quick fox");
  });

  it("proposals::accept_applies_text_verbatim_when_the_first_letter_changes_and_keeps_the_paragraph", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const id = r.para(0).id;
    const before = changeCount(r.ref.doc);
    const res = r.ed.applyProposal(r.proposalFor(0, "A slow fox"));
    expect(res.ok).toBe(true);
    expect(r.textOf(0)).toBe("A slow fox");
    expect(r.para(0).id).toBe(id); // the witness character died with "t"; the same change re-pointed it
    expect(paraEntriesOf(r.ref.doc).map((p) => p.id)).toContain(id);
    r.ed.session.reconcile();
    expect(changeCount(r.ref.doc)).toBe(before + 1);
    expect(r.ed.session.anomalies).toEqual([]);
  });

  it("applies to a later paragraph at the right offset", () => {
    const r = rig(`first\n\nthe quick fox\n\nlast`);
    const res = r.ed.applyProposal(r.proposalFor(1, "the quick brown fox"));
    expect(res.ok).toBe(true);
    expect(r.ref.doc.body).toBe("first\n\nthe quick brown fox\n\nlast");
    expect(provenanceSpans(r.ref.doc)).toEqual([{ start: 7, end: 26, proposal: PID, modified: false }]);
  });
});

describe("what the store is told about the change", () => {
  it("describeChange names the human as author (decodeChange carries none; Rust refuses an acceptance it cannot attribute)", () => {
    const r = rig("the quick fox");
    const input = r.proposalFor(0, "the slow fox"); // its baseHeads are the heads right now
    const res = r.ed.applyProposal(input);
    expect(res.ok).toBe(true);
    const sent = r.seen.map((c) => describeChange(c, 1));
    expect(sent).toHaveLength(1);
    expect(sent[0]!.meta.author).toBe(HUMAN_A);
    expect(sent[0]!.meta.hash).toBe((res as { changeHash: string }).changeHash);
    // Built on exactly the proposal's base heads: what the store compares with `am_change_deps`.
    expect([...sent[0]!.meta.deps].sort()).toEqual([...input.baseHeads].sort());
    // And the typed edits before it carry it too (the pre-existing path, previously always null).
    r.ed.view.dispatch({ changes: { from: 0, insert: "so " } });
    expect(describeChange(r.seen.at(-1)!, 2).meta.author).toBe(HUMAN_A);
  });
});

describe("modify", () => {
  it("proposals::modify_applies_final_text_with_ai_and_ai_modified", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const before = changeCount(r.ref.doc);
    const proposed = "the slow fox";
    const final = "the sluggish fox";
    // The document receives `final_text`, not `proposed_text`.
    const res = r.ed.applyProposal(r.proposalFor(0, final, { modified: true }));
    expect(res.ok).toBe(true);
    expect(changeCount(r.ref.doc)).toBe(before + 1);
    expect(r.ref.doc.body).toBe(`${final}\n\n${SECOND}`);
    expect(r.ref.doc.body).not.toContain(proposed);
    const meta = A.getChangesMetaSince(r.ref.doc, []).at(-1)!;
    expect(meta.author).toBe(HUMAN_A);
    expect(() => assertNoAgentAuthors(r.ref.doc, [HUMAN_A])).not.toThrow();

    const p = r.para(0);
    const names = A.marks(r.ref.doc, ["body"]).map((m) => [m.name, m.value, m.start, m.end]);
    expect(names).toContainEqual(["ai", PID, p.start, p.end]);
    expect(names).toContainEqual(["ai_modified", "1", p.start, p.end]);
    expect(provenanceSpans(r.ref.doc)).toEqual([{ start: p.start, end: p.end, proposal: PID, modified: true }]);
  });
});

describe("staleness refuses, and nothing is written", () => {
  it("proposals::accept_refuses_stale_heads", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const input = r.proposalFor(0, "the slow fox"); // computed now
    // The author keeps typing in ANOTHER paragraph: the heads move, this paragraph's text does not.
    r.ed.view.dispatch({ changes: { from: r.para(1).end, insert: "!" } });
    const bodyAfterTyping = r.ref.doc.body;
    const count = changeCount(r.ref.doc);
    r.seen.length = 0;

    const res = r.ed.applyProposal(input);
    expect(res).toMatchObject({ ok: false, reason: "heads_changed" });
    expect(r.ref.doc.body).toBe(bodyAfterTyping);
    expect(changeCount(r.ref.doc)).toBe(count);
    expect(A.marks(r.ref.doc, ["body"])).toEqual([]);
    expect(r.seen).toEqual([]); // nothing reached persistence
  });

  it("proposals::accept_refuses_moved_node", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    // Heads equal (the proposal says it was computed against right now) but the paragraph is not what it read.
    const input = r.proposalFor(0, "the slow fox", { beforeText: "the quick fox, as it used to read" });
    const count = changeCount(r.ref.doc);
    const res = r.ed.applyProposal(input);
    expect(res).toMatchObject({ ok: false, reason: "node_text_changed" });
    expect(r.ref.doc.body).toBe(`the quick fox\n\n${SECOND}`);
    expect(changeCount(r.ref.doc)).toBe(count);
  });

  it("a paragraph that was split after the proposal is refused, not applied to half of it", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const input = r.proposalFor(0, "the slow fox");
    r.ed.view.dispatch({ selection: { anchor: 9 } });
    r.ed.view.dispatch({ changes: { from: 9, insert: "\n\n" } }); // "the quick" | " fox"
    const body = r.ref.doc.body;
    expect(r.ed.applyProposal(input)).toMatchObject({ ok: false });
    expect(r.ref.doc.body).toBe(body);
  });

  it("a paragraph that is gone is refused", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const input = r.proposalFor(1, "something else", { baseHeads: [] });
    expect(r.ed.applyProposal({ ...input, baseHeads: headsOf(r.ref.doc), nodeId: "n_zzzzzzzzzzzz" })).toMatchObject({ ok: false, reason: "node_text_changed" });
  });
});

describe("check and apply are one change", () => {
  it("proposals::check_and_apply_are_one_change", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const input = r.proposalFor(0, "the slow fox");
    const count = changeCount(r.ref.doc);
    r.seen.length = 0;
    let interleaved: A.Doc<StetDoc> | null = null;

    // A change lands in `ref.doc` AFTER the check passed and BEFORE the splice: the race a split check would lose.
    const res = r.ed.applyProposal(input, {
      betweenCheckAndApply: () => {
        // A different document VALUE (what a remote merge or a second writer produces), not the one being changed.
        interleaved = A.change(A.clone(r.ref.doc), (d) => void A.splice(d, ["body"], d.body.length, 0, " (typed in between)"));
        r.ref.doc = interleaved;
      },
    });

    expect(res).toMatchObject({ ok: false, reason: "raced" });
    // The interleaved change survives; the proposal's change was discarded, not installed over it.
    expect(r.ref.doc).toBe(interleaved);
    expect(r.ref.doc.body).toBe(`the quick fox\n\n${SECOND} (typed in between)`);
    expect(changeCount(r.ref.doc)).toBe(count + 1); // only the interleaved one
    expect(A.marks(r.ref.doc, ["body"])).toEqual([]);
    expect(r.seen).toEqual([]); // the discarded change was never handed to persistence
  });

  it("the check and the splice share one A.change callback, with no await between them", () => {
    const src = proposalsSource;
    const callback = src.slice(src.indexOf("A.change(base"));
    const head = callback.indexOf("A.getHeads(base)");
    const text = callback.indexOf("current !== input.beforeText");
    const splice = callback.indexOf("A.splice(d");
    const install = src.indexOf("ref.doc = after");
    expect(head).toBeGreaterThan(0);
    expect(text).toBeGreaterThan(head);
    expect(splice).toBeGreaterThan(text); // check first, then apply, in this order, in this closure
    expect(install).toBeGreaterThan(src.indexOf("ref.doc !== base")); // and the install is guarded by identity
    // Nothing in the module can yield: no await, no promise, no timer.
    const code = src.split("\n").filter((l) => !l.trim().startsWith("//")).join("\n");
    expect(code).not.toMatch(/\bawait\b|\basync\b|setTimeout|queueMicrotask|\.then\(/);
  });

  it("applyProposal is synchronous: it returns a result, never a promise", () => {
    const r = rig("the quick fox");
    const res = r.ed.applyProposal(r.proposalFor(0, "the slow fox")) as unknown;
    expect(res).not.toBeInstanceOf(Promise);
    expect((res as { ok: boolean }).ok).toBe(true);
  });
});

describe("other refusals", () => {
  it("is refused while the editor is replaying (acceptance is deliberate)", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const input = r.proposalFor(0, "the slow fox");
    const past = A.clone(r.ref.doc);
    r.ed.enterReplay(past);
    const count = changeCount(r.ref.doc);
    expect(r.ed.applyProposal(input)).toMatchObject({ ok: false, reason: "replaying" });
    r.ed.exitReplay();
    expect(changeCount(r.ref.doc)).toBe(count);
    expect(r.ref.doc.body).toBe(`the quick fox\n\n${SECOND}`);
    // Once back at the frontier the same input applies.
    expect(r.ed.applyProposal(input).ok).toBe(true);
  });

  it("refuses text that is not exactly one new paragraph", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    const count = changeCount(r.ref.doc);
    for (const text of ["two\n\nparagraphs", "the quick fox", "   ", "trailing blank\n", "\nleading blank"]) {
      const res = r.ed.applyProposal(r.proposalFor(0, text));
      expect(res.ok, text).toBe(false);
      if (!res.ok) expect(res.reason, text).toBe("invalid_text");
    }
    expect(changeCount(r.ref.doc)).toBe(count);
    expect(r.ref.doc.body).toBe(`the quick fox\n\n${SECOND}`);
  });

  it("refuses a replacement that would restructure the document (an opened fence swallows what follows)", () => {
    const r = rig("alpha\n\nbeta\n\n```\ncode\n```");
    const body = r.ref.doc.body;
    const count = changeCount(r.ref.doc);
    const res = r.ed.applyProposal(r.proposalFor(0, "```"));
    expect(res).toMatchObject({ ok: false, reason: "invalid_text" });
    expect(r.ref.doc.body).toBe(body);
    expect(changeCount(r.ref.doc)).toBe(count);
    // A heading in place of a paragraph is still one block of the same extent: allowed.
    expect(r.ed.applyProposal(r.proposalFor(0, "# Alpha")).ok).toBe(true);
  });

  it("does not focus the view (the margin must not steal typing)", () => {
    const r = rig("the quick fox");
    const outside = document.createElement("input");
    document.body.appendChild(outside);
    outside.focus();
    r.ed.applyProposal(r.proposalFor(0, "the slow fox"));
    expect(document.activeElement).toBe(outside);
  });
});

describe("provenance", () => {
  it("the editor underlines accepted AI text and distinguishes a rewritten one", () => {
    const r = rig(`the quick fox\n\n${SECOND}`);
    expect(r.ed.view.dom.querySelectorAll(".cm-ai-span").length).toBe(0);
    r.ed.applyProposal(r.proposalFor(0, "the slow fox"));
    expect(r.ed.view.dom.querySelectorAll(".cm-ai-span").length).toBeGreaterThan(0);
    expect(r.ed.view.dom.querySelectorAll(".cm-ai-span--modified").length).toBe(0);
    r.ed.applyProposal({ ...r.proposalFor(1, `${SECOND}, mostly`, { proposalId: "p_zzzzzzzzzzzz", modified: true }) });
    expect(r.ed.view.dom.querySelectorAll(".cm-ai-span--modified").length).toBeGreaterThan(0);
  });
});
