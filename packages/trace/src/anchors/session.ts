// The editing session: wires the paragraph field to the Automerge binding.
//
//   local edit : CM tr -> field plans it -> Sync.onTransaction -> A.change { splice; onChange(writeOps(plan.ops)) }
//                One transaction, one Automerge change. No timer, no second write.
//   remote     : ref.doc = merge(...); session.pull() -> binding applies the text -> reconcile()
//   reconcile  : resolveAnchors over the doc's own anchors; settles merges/orphans/repairs it finds, in ONE change.
//
// `session` is the only writer of `ref.doc` besides the binding (S3 note: "own the box").
import * as A from "@automerge/automerge/slim";
import type { EditorState, Transaction } from "@codemirror/state";
import type { CmPort, DocRef, Sync, SyncOptions } from "../automerge/cmBinding";
import { readWitnesses } from "../automerge/doc";
import type { StetDoc } from "../automerge/doc";
import { resolveAnchors } from "./resolve";
import type { AnchorOp, ParaEntry } from "./plan";
import { paraConfig, paraField, setParas } from "./paraField";
import { writeOps } from "./write";

export interface Bound {
  sync: Sync;
  pull(): boolean;
  detach(): void;
}

/**
 * One local Automerge change, as the persistence layer needs it (S5). Produced in the same turn as the change,
 * after it is in `ref.doc`: `before` is the doc it was made on, `after` the settled document, `patches` the body
 * edits in post-edit coordinates (empty for an anchor-only change), `tr` the CodeMirror transaction when an edit
 * caused it and null when `reconcile()` did.
 */
export interface LocalChange {
  before: A.Doc<StetDoc>;
  after: A.Doc<StetDoc>;
  patches: readonly A.Patch[];
  tr: Transaction | null;
}

export interface SessionDeps {
  ref: DocRef;
  port: CmPort;
  /** `attach(ref, view, opts)` for a real view; `new Sync(ref, port, opts)` heads-off. */
  bind: (opts: SyncOptions) => Bound;
  /** S5: observes every local change (edits AND reconcile changes). Called synchronously; must not throw into the editor. */
  onLocalChange?: (c: LocalChange) => void;
}

export interface Session {
  readonly ref: DocRef;
  readonly sync: Sync;
  /** The live map the field holds right now. */
  paragraphs(): readonly ParaEntry[];
  /** Merge-aware pull: apply remote text, then settle anchors. Returns whether the editor text changed. */
  pull(): boolean;
  /** Re-derive identity from the document's anchors (after load or a remote merge). */
  reconcile(): void;
  /** Ops `onChange` could not apply. Always empty unless something is wrong; tests assert it. */
  readonly anomalies: AnchorOp[];
  detach(): void;
}

export function createSession(deps: SessionDeps): Session {
  const { ref, port } = deps;
  const anomalies: AnchorOp[] = [];

  const onChange = (d: StetDoc, _patches: A.Patch[], tr: Transaction) => {
    const plan = tr.state.field(paraField, false)?.plan;
    if (!plan) return;
    anomalies.push(...writeOps(d, plan.ops));
    const cfg = tr.state.facet(paraConfig);
    const now = cfg.now();
    if (plan.cutRecord) cfg.register.record(plan.cutRecord.text, plan.cutRecord.nodeId, now);
    else if (plan.cutBlocks && plan.cutBlocks.length > 0) cfg.register.recordBlocks(plan.cutBlocks, now);
    for (const o of plan.ops) {
      if (o.op === "born" && o.born === "move" && o.parent !== null) {
        cfg.register.consume(o.parent);
      }
    }
  };

  const bound = deps.bind({
    onChange,
    onLocalChange: (before, tr, patches) => deps.onLocalChange?.({ before, after: ref.doc, patches, tr }),
  });

  const reconcile = () => {
    bound.pull(); // CM text == body from here on
    const text = ref.doc.body;
    const res = resolveAnchors(text, readWitnesses(ref.doc));
    const mint = (port.state as EditorState).facet(paraConfig).mint;

    const ids = res.blocks.map((b) => b.id);
    const born: { id: ReturnType<typeof mint>; at: number }[] = [];
    for (const j of res.repair) {
      const id = mint();
      ids[j] = id;
      born.push({ id, at: res.blocks[j]!.witness });
    }

    const ops: AnchorOp[] = [
      ...res.merged.map((m): AnchorOp => ({ op: "end", id: m.id, kind: "merged", into: m.into })),
      ...res.orphans.map((id): AnchorOp => ({ op: "end", id, kind: "deleted" })),
      ...born.map((b): AnchorOp => ({ op: "born", id: b.id, born: "repair", parent: null, at: b.at })),
      ...res.refresh.map((id): AnchorOp => ({ op: "witness", id, at: res.blocks[ids.indexOf(id)]!.witness })),
    ];
    if (ops.length > 0) {
      // An anchor-only local change. It is persisted like any other (S4 note: a document that predates anchors
      // hits this exactly once, on load), so the hook sees it with no CodeMirror transaction and no body patches.
      const before = ref.doc;
      ref.doc = A.change(before, (d) => void anomalies.push(...writeOps(d, ops)));
      deps.onLocalChange?.({ before, after: ref.doc, patches: [], tr: null });
      bound.pull(); // moves `synced` past our own anchor-only change; no text to apply
    }

    const paras: ParaEntry[] = res.blocks.map((b, j) => ({ id: ids[j]!, start: b.start, end: b.end, witness: b.witness }));
    port.dispatch({ effects: setParas.of(paras) });
  };

  reconcile();

  return {
    ref,
    sync: bound.sync,
    paragraphs: () => port.state.field(paraField).paras,
    pull: () => {
      const changed = bound.pull();
      reconcile();
      return changed;
    },
    reconcile,
    anomalies,
    detach: () => bound.detach(),
  };
}
