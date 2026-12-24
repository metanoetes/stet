// CodeMirror 6 <-> Automerge binding for StetDoc.body.
//
// This is the approved vendored boundary (SPEC §6.2 / DECISIONS #1): the adapter carried over from the
// legacy `src/automerge/cmBinding.ts`. That file was written for Stet and was then checked against
// @automerge/automerge-codemirror@0.2.0 (MIT) — see docs/binding-provenance.md. Do NOT add the
// @automerge/automerge-codemirror dependency: this file is the single CM6 <-> Automerge boundary.
//
// What it does differently from 0.2.0 by design (the reasons PROPOSAL gave for vendoring):
//   - imports the SLIM entry, so there is one automerge instance / one WASM;
//   - `onChange` runs INSIDE the same change() as the text splice, so anchor ops are atomic with the edit;
//   - local edits made while remote changes are not yet pulled use changeAt(), so CM positions stay valid;
//   - remote patches are composed into ONE CM transaction; `put` on `body` triggers a full resync.
//   - WP1 adaptation: initial loads and pulls are annotated Transaction.addToHistory.of(false), so a
//     reset/pull never becomes an undo step of a local edit.
import * as A from "@automerge/automerge/slim";
import { Annotation, ChangeSet, StateEffect, Transaction } from "@codemirror/state";
import type { EditorState, TransactionSpec } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { BODY } from "./doc";
import type { StetDoc } from "./doc";

/** The binding owns reads and writes of `ref.doc`; S4's session owns the box. */
export interface DocRef {
  doc: A.Doc<StetDoc>;
}

/** The slice of an EditorView the binding needs. Lets the sync logic run heads-off (no DOM). */
export interface CmPort {
  readonly state: EditorState;
  dispatch(spec: TransactionSpec): void;
}

export interface SyncOptions {
  /**
   * Runs inside the SAME change() as the text splice. `d` is the mutable doc with the edit already applied
   * (cursors taken from it see post-edit text). `patches` describe the edit in post-edit coordinates;
   * `tr.startState` is the pre-edit CM state (the pre-edit paragraph map comes from there).
   * Throwing aborts the change, leaving CM ahead of Automerge: treat it as fatal and resync.
   */
  onChange?: (d: StetDoc, patches: A.Patch[], tr: Transaction) => void;
  /**
   * S5: runs AFTER the change landed (`ref.doc` replaced, `synced` advanced), still inside the same `onTransaction`
   * call, with no await or timer in between. `before` is the doc the change was made on; `patches` are the same
   * body patches `onChange` saw. This is where persistence observes a local change; the editor never waits on it.
   */
  onLocalChange?: (before: A.Doc<StetDoc>, tr: Transaction, patches: A.Patch[]) => void;
}

/** Marks a CM transaction that came FROM Automerge, so it is not written back. */
export const fromAutomerge = Annotation.define<boolean>();

const HI = /[\ud800-\udbff]/;
const LO = /[\udc00-\udfff]/;

/**
 * Automerge text snaps an index that falls between the halves of a surrogate pair (measured in S3: splice(…, 2, 1)
 * on "a𝒳b" deleted "b", and splice(…, 1, 1) deleted the whole 𝒳), so a CM edit that splits a pair would land
 * on the wrong characters. CM's own commands never split a pair; if one arrives anyway, refuse before touching the doc.
 */
function assertPairSafe(tr: Transaction): void {
  const before = tr.startState.doc;
  const splits = (pos: number) => pos > 0 && pos < before.length && HI.test(before.sliceString(pos - 1, pos)) && LO.test(before.sliceString(pos, pos + 1));
  tr.changes.iterChanges((fromA, toA, _fromB, _toB, inserted) => {
    const text = inserted.toString();
    if (splits(fromA) || splits(toA) || /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/.test(text)) {
      throw new Error(`refusing a CodeMirror edit that splits a surrogate pair (range ${fromA}-${toA}); Automerge would apply it to different characters`);
    }
  });
}

const sameHeads = (a: A.Heads, b: A.Heads) => a.length === b.length && [...a].sort().join() === [...b].sort().join();

export class Sync {
  /** The heads the CM document corresponds to. Local edits are applied at these heads. */
  synced: A.Heads;
  private active = true;

  constructor(
    private readonly ref: DocRef,
    private readonly port: CmPort,
    private readonly opts: SyncOptions = {},
  ) {
    this.synced = A.getHeads(ref.doc);
    this.resetFromDoc();
  }

  /** Replace the whole CM doc with `body` (initial load, or recovery). */
  resetFromDoc(): void {
    const body = this.ref.doc.body;
    const cur = this.port.state.doc.toString();
    this.synced = A.getHeads(this.ref.doc);
    if (cur === body) return;
    this.port.dispatch({
      changes: { from: 0, to: this.port.state.doc.length, insert: body },
      annotations: [fromAutomerge.of(true), Transaction.addToHistory.of(false)],
    });
  }

  detach(): void {
    this.active = false;
  }

  /** CM text equals Automerge `body`, byte for byte. The fuzz tests assert this after every step. */
  inSync(): boolean {
    return this.port.state.doc.toString() === this.ref.doc.body;
  }

  /** CM -> Automerge. Call for every transaction the editor applies (attach() wires this to updateListener). */
  onTransaction(tr: Transaction): void {
    if (!this.active || !tr.docChanged || tr.annotation(fromAutomerge)) return;
    assertPairSafe(tr);

    const before = this.ref.doc;
    const patches: A.Patch[] = [];
    const edit = (d: StetDoc) => {
      // Changes arrive in ascending order; applying them sequentially, each at its post-edit index fromB, is exact.
      tr.changes.iterChanges((fromA, toA, fromB, _toB, inserted) => {
        const del = toA - fromA;
        const text = inserted.toString();
        A.splice(d, BODY, fromB, del, text);
        if (del > 0) patches.push({ action: "del", path: ["body", fromB], length: del });
        if (text.length > 0) patches.push({ action: "splice", path: ["body", fromB], value: text });
      });
      this.opts.onChange?.(d, patches, tr);
    };

    if (sameHeads(A.getHeads(before), this.synced)) {
      this.ref.doc = A.change(before, edit);
      this.synced = A.getHeads(this.ref.doc);
    } else {
      // Remote changes are merged but not yet pulled: the CM positions refer to `synced`, not to the heads.
      const r = A.changeAt(before, this.synced, edit);
      this.ref.doc = r.newDoc;
      if (r.newHeads) this.synced = r.newHeads;
    }
    // Last, and only after the change is in `ref.doc`: the persistence hook reads the settled document.
    this.opts.onLocalChange?.(before, tr, patches);
  }

  /**
   * Automerge -> CM. Call after merging remote changes into ref.doc. Not callable from inside an update listener.
   * Returns true if the editor changed.
   */
  pull(): boolean {
    const doc = this.ref.doc;
    const heads = A.getHeads(doc);
    if (sameHeads(heads, this.synced)) return false;
    const patches = A.diff(doc, this.synced, heads);
    this.synced = heads;

    if (patches.some((p) => p.action === "put" && p.path.length === 1 && p.path[0] === "body")) {
      // `body` was replaced as an object (someone assigned a string): positions are meaningless, resync whole.
      const before = this.port.state.doc.toString();
      this.resetFromDoc();
      return before !== this.port.state.doc.toString();
    }

    let cs = ChangeSet.empty(this.port.state.doc.length);
    for (const p of patches) {
      if (p.path[0] !== "body" || p.path.length !== 2) continue; // marks, anchors, other fields: not text
      const at = p.path[1] as number;
      if (p.action === "splice") cs = cs.compose(ChangeSet.of({ from: at, insert: p.value }, cs.newLength));
      else if (p.action === "del") cs = cs.compose(ChangeSet.of({ from: at, to: at + (p.length ?? 1) }, cs.newLength));
    }
    if (cs.empty) return false;
    this.port.dispatch({ changes: cs, annotations: [fromAutomerge.of(true), Transaction.addToHistory.of(false)] });
    return true;
  }
}

export interface Attachment {
  sync: Sync;
  pull(): boolean;
  detach(): void;
}

/**
 * Bind a live EditorView to `ref.doc`. The view's text is replaced by `body` first.
 * `ref` is a box ({ doc }) because Automerge docs are immutable values and every change yields a new one.
 */
export function attach(ref: DocRef, view: EditorView, opts: SyncOptions = {}): Attachment {
  const port: CmPort = { get state() { return view.state; }, dispatch: (spec) => view.dispatch(spec) };
  const holder: { sync: Sync | null } = { sync: null };
  view.dispatch({
    effects: StateEffect.appendConfig.of(
      EditorView.updateListener.of((u) => {
        for (const tr of u.transactions) holder.sync?.onTransaction(tr);
      }),
    ),
  });
  const sync = new Sync(ref, port, opts);
  holder.sync = sync;
  return { sync, pull: () => sync.pull(), detach: () => sync.detach() };
}
