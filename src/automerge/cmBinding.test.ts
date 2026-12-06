// @vitest-environment jsdom
// Spike test 7: the CM6 <-> Automerge binding. Heads-off: the sync logic runs against EditorState through a CmPort
// that feeds every transaction to Sync.onTransaction, exactly what attach()'s updateListener does.
// (jsdom only so that 7e can construct a real EditorView; nothing else in this file touches the DOM.)
import * as A from "@automerge/automerge/slim";
import { EditorState } from "@codemirror/state";
import type { TransactionSpec } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { beforeAll, describe, expect, it } from "vitest";
import { initDoc, mintNodeId } from "../core/schema/doc";
import type { StetDoc } from "../core/schema/doc";
import { Sync, attach } from "./cmBinding";
import type { CmPort, DocRef, SyncOptions } from "./cmBinding";
import { ensureReady } from "./init";
import { HUMAN_A, HUMAN_B, DOC_ID, docWith, fork } from "./testkit";

beforeAll(ensureReady);

class HeadlessPort implements CmPort {
  state = EditorState.create({ doc: "" });
  sync!: Sync;
  dispatch(spec: TransactionSpec) {
    const tr = this.state.update(spec);
    this.state = tr.state;
    this.sync.onTransaction(tr);
  }
  get text() {
    return this.state.doc.toString();
  }
}

function bind(ref: DocRef, opts?: SyncOptions) {
  const port = new HeadlessPort();
  // Sync's constructor dispatches the initial load, so the port needs `sync` first: a tiny forwarding stub.
  const early = { onTransaction: () => {} } as unknown as Sync;
  port.sync = early;
  port.sync = new Sync(ref, port, opts);
  return port;
}

const bytes = (s: string) => Array.from(new TextEncoder().encode(s));
const changeCount = (d: A.Doc<StetDoc>) => A.getChangesMetaSince(d, []).length;

describe("7a. round trip: CM text -> automerge -> CM text", () => {
  const SAMPLE = "# Title\n\nFirst para with é, 日本語 and an astral 𝒳 char.\n\n\nSecond para.\n";

  it("is byte-identical, including multi-byte and astral characters", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const p1 = bind(ref);
    p1.dispatch({ changes: { from: 0, insert: SAMPLE } });
    expect(ref.doc.body).toBe(SAMPLE);
    expect(bytes(ref.doc.body)).toEqual(bytes(SAMPLE));

    const p2 = bind(ref); // a second editor attached to the same doc: initial load pulls the body in
    expect(p2.text).toBe(SAMPLE);
    expect(bytes(p2.text)).toEqual(bytes(SAMPLE));
  });

  it("survives save/load: text -> automerge -> bytes -> automerge -> CM", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    bind(ref).dispatch({ changes: { from: 0, insert: SAMPLE } });
    const loaded: DocRef = { doc: A.load<StetDoc>(A.save(ref.doc)) };
    expect(bind(loaded).text).toBe(SAMPLE);
  });

  it("multi-change transactions (delete + insert at several places) land at the right indexes", () => {
    const ref: DocRef = { doc: docWith("hello brave new world") };
    const p = bind(ref);
    p.dispatch({ changes: [{ from: 0, to: 5, insert: "HEY" }, { from: 12, to: 15, insert: "OLD" }, { from: 21, insert: "!" }] });
    expect(p.text).toBe("HEY brave OLD world!");
    expect(ref.doc.body).toBe(p.text);
  });

  it("local edits keep the human author on every change", () => {
    const ref: DocRef = { doc: docWith("x", HUMAN_A) };
    bind(ref).dispatch({ changes: { from: 1, insert: "yz" } });
    expect(A.getChangesMetaSince(ref.doc, []).map((m) => m.author)).toEqual([HUMAN_A, HUMAN_A, HUMAN_A]);
  });
});

describe("7b. onChange runs inside the SAME change as the text splice", () => {
  it("one CM edit + an anchor written by the hook = exactly ONE automerge change", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const id = mintNodeId();
    let seen: A.Patch[] = [];
    const p = bind(ref, {
      onChange: (d, patches) => {
        seen = patches;
        d.anchors[id] = { at: new A.ImmutableString(A.getCursor(d, ["body"], 0)), born: new A.ImmutableString("init") };
      },
    });
    const before = changeCount(ref.doc);
    p.dispatch({ changes: { from: 0, insert: "hello\n\nworld" } });

    expect(changeCount(ref.doc)).toBe(before + 1); // not +2: edit and anchor are atomic
    expect(ref.doc.body).toBe("hello\n\nworld");
    expect(ref.doc.anchors[id]?.born.toString()).toBe("init");
    // the cursor was taken from the post-edit doc inside the change, so it resolves to the new first char
    const pos = A.getCursorPosition(ref.doc, ["body"], ref.doc.anchors[id]!.at.toString());
    expect(ref.doc.body[pos]).toBe("h");
    expect(seen).toEqual([{ action: "splice", path: ["body", 0], value: "hello\n\nworld" }]);
  });

  it("the edit and the anchor are one atomic unit on a peer: its history has the anchor iff it has the text", () => {
    const ref: DocRef = { doc: initDoc(DOC_ID, { author: HUMAN_A }) };
    const id = mintNodeId();
    const p = bind(ref, { onChange: (d) => void (d.anchors[id] = { at: new A.ImmutableString("c"), born: new A.ImmutableString("init") }) });
    const base = A.clone(ref.doc);
    p.dispatch({ changes: { from: 0, insert: "abc" } });
    const lastChange = A.getAllChanges(ref.doc).at(-1)!;
    const peer = A.applyChanges(A.clone(base), [lastChange])[0];
    expect(peer.body).toBe("abc");
    expect(peer.anchors[id]).toBeDefined();
  });

  it("a throwing onChange aborts the change: no half edit reaches the doc", () => {
    const ref: DocRef = { doc: docWith("keep") };
    const p = bind(ref, { onChange: () => { throw new Error("boom"); } });
    const before = changeCount(ref.doc);
    expect(() => p.dispatch({ changes: { from: 4, insert: "!" } })).toThrow("boom");
    expect(ref.doc.body).toBe("keep");
    expect(changeCount(ref.doc)).toBe(before);
    expect(p.sync.inSync()).toBe(false); // CM is ahead: the documented "fatal, resync" state is detectable
  });

  it("deletes are reported as del patches at the post-edit index", () => {
    const ref: DocRef = { doc: docWith("abcdef") };
    let seen: A.Patch[] = [];
    bind(ref, { onChange: (_d, patches) => void (seen = patches) }).dispatch({ changes: { from: 1, to: 4, insert: "X" } });
    expect(seen).toEqual([{ action: "del", path: ["body", 1], length: 3 }, { action: "splice", path: ["body", 1], value: "X" }]);
    expect(ref.doc.body).toBe("aXef");
  });
});

describe("7c. Automerge -> CM (remote)", () => {
  it("pull() applies a peer's edits as one CM transaction and does not echo them back", () => {
    const ref: DocRef = { doc: docWith("one two three") };
    const p = bind(ref);
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => {
      A.splice(d, ["body"], 4, 3, "TWO");
      A.splice(d, ["body"], 0, 0, ">> ");
    });
    ref.doc = A.merge(ref.doc, A.clone(peer));
    const before = changeCount(ref.doc);
    expect(p.sync.pull()).toBe(true);
    expect(p.text).toBe(">> one TWO three");
    expect(p.sync.inSync()).toBe(true);
    expect(changeCount(ref.doc)).toBe(before); // the pull wrote nothing back
    expect(p.sync.pull()).toBe(false); // idempotent
  });

  it("a local edit made BEFORE the pull lands at the right place (changeAt, not a stale index)", () => {
    const ref: DocRef = { doc: docWith("one two three") };
    const p = bind(ref);
    // a peer prepends 10 chars and it is merged, but the editor has not pulled yet
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 0, 0, "0123456789"));
    ref.doc = A.merge(ref.doc, A.clone(peer));
    // the user types at CM index 4 ("one |two") against the OLD text
    p.dispatch({ changes: { from: 4, insert: "[typed]" } });
    expect(p.sync.pull()).toBe(true);
    expect(p.text).toBe("0123456789one [typed]two three");
    expect(ref.doc.body).toBe(p.text);
    expect(A.getAuthors(ref.doc).sort()).toEqual([HUMAN_A, HUMAN_B].sort());
  });

  it("assigning `body` as a whole string (replaces the text object) triggers a full resync, not corruption", () => {
    const ref: DocRef = { doc: docWith("old text") };
    const p = bind(ref);
    const peer = A.change(fork(ref.doc, HUMAN_B), (d) => void (d.body = "brand new"));
    ref.doc = A.merge(ref.doc, A.clone(peer));
    p.sync.pull();
    expect(p.text).toBe(ref.doc.body);
  });
});

describe("7d. fuzz: CM text == automerge body after every step of random local + remote edits", () => {
  function rng(seed: number) {
    let s = seed >>> 0;
    return () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 2 ** 32);
  }
  const ALPHA = ["a", "b", " ", "\n", "\n\n", "é", "𝒳", "xyz"];

  for (const seed of [1, 2, 3, 4, 5, 6, 7, 8]) {
    it(`seed ${seed}: 250 interleaved steps`, () => {
      const r = rng(seed);
      const ref: DocRef = { doc: docWith("seed text\n\nsecond paragraph") };
      const p = bind(ref);
      let peer = fork(ref.doc, HUMAN_B);
      const pick = (n: number) => Math.floor(r() * n);
      // CM's own commands move by grapheme/code point, so real edits never land inside a surrogate pair.
      // Automerge snaps such indexes (see the 7f test); the fuzz therefore generates only pair-safe positions.
      const snap = (s: string, i: number) => (i > 0 && i < s.length && /[\udc00-\udfff]/.test(s[i]!) && /[\ud800-\udbff]/.test(s[i - 1]!) ? i - 1 : i);
      for (let step = 0; step < 250; step++) {
        const kind = pick(4);
        const len = p.state.doc.length;
        const text = p.text;
        if (kind === 0) {
          const from = snap(text, pick(len + 1));
          p.dispatch({ changes: { from, insert: ALPHA[pick(ALPHA.length)]! } }); // local insert
        } else if (kind === 1 && len > 0) {
          const from = snap(text, pick(len));
          p.dispatch({ changes: { from, to: snap(text, Math.min(len, from + 1 + pick(4))) } }); // local delete
        } else if (kind === 2) {
          // remote edit on the peer, merged in, NOT yet pulled
          peer = A.change(peer, (d) => {
            const b = d.body;
            const n = b.length;
            const from = snap(b, pick(n + 1));
            if (r() < 0.4 && n > 0) {
              const at = snap(b, from === n ? n - 1 : from);
              A.splice(d, ["body"], at, /[\ud800-\udbff]/.test(b[at]!) ? 2 : 1);
            } else A.splice(d, ["body"], from, 0, ALPHA[pick(ALPHA.length)]!);
          });
          ref.doc = A.merge(ref.doc, A.clone(peer));
        } else {
          p.sync.pull();
          peer = A.merge(A.clone(peer), A.clone(ref.doc)); // peer sees local edits too
          expect(p.sync.inSync()).toBe(true);
        }
      }
      p.sync.pull();
      expect(p.text).toBe(ref.doc.body);
    });
  }
});

describe("7f. surrogate pairs", () => {
  it("Automerge snaps a mid-pair index (premise behind the guard): splice(…,2,1) on 'a𝒳b' deletes 'b'", () => {
    const d = A.change(docWith("a𝒳b"), (x) => A.splice(x, ["body"], 2, 1));
    expect(d.body).toBe("a𝒳");
  });

  it("astral characters round-trip and are addressed in UTF-16 units", () => {
    const ref: DocRef = { doc: docWith("a𝒳b") };
    const p = bind(ref);
    p.dispatch({ changes: { from: 3, insert: "|" } }); // after the pair
    expect(ref.doc.body).toBe("a𝒳|b");
    p.dispatch({ changes: { from: 1, to: 3 } }); // the whole pair
    expect(ref.doc.body).toBe("a|b");
  });

  it("an edit that splits a pair is refused BEFORE the doc is touched", () => {
    const ref: DocRef = { doc: docWith("a𝒳b") };
    const p = bind(ref);
    const before = changeCount(ref.doc);
    expect(() => p.dispatch({ changes: { from: 2, to: 3 } })).toThrow(/surrogate pair/);
    expect(() => p.dispatch({ changes: { from: 0, insert: "\ud835" } })).toThrow(/surrogate pair/);
    expect(ref.doc.body).toBe("a𝒳b");
    expect(changeCount(ref.doc)).toBe(before);
  });
});

describe("7e. attach() with a real EditorView", () => {
  // S3 left this as it.skip (no DOM in the repo). S4 added jsdom (this file's docblock) and runs it: the updateListener
  // wiring is now exercised by a real EditorView, here and, with pull/detach and the full shell, in src/editor/editor.test.ts.
  it("attach(ref, view) wires updateListener and returns pull/detach", () => {
    const ref: DocRef = { doc: docWith("one two") };
    const view = new EditorView({ parent: document.createElement("div") });
    const att = attach(ref, view);
    expect(view.state.doc.toString()).toBe("one two"); // the initial load came through the real view
    view.dispatch({ changes: { from: 7, insert: " three" } }); // ...and a keystroke through the real updateListener
    expect(ref.doc.body).toBe("one two three");
    ref.doc = A.merge(ref.doc, A.clone(A.change(fork(ref.doc, HUMAN_B), (d) => A.splice(d, ["body"], 0, 0, ">> "))));
    expect(att.pull()).toBe(true);
    expect(view.state.doc.toString()).toBe(">> one two three");
    view.destroy();
  });
});
