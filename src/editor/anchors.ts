// The Automerge side of paragraph identity: read anchors out of a doc, write plan ops into a change.
// This is the only editor file that knows the shape of `doc.anchors`.
//
// S5: the two READERS (`readWitnesses`, `plainAnchors`) moved to `src/core/schema/doc.ts` so `core/events` can
// use them without importing from `editor/**`. They are re-exported here unchanged; the writer stays.
import * as A from "@automerge/automerge/slim";
import type { AnchorOp } from "../core/nodes";
import type { NodeId, StetDoc } from "../core/schema/doc";

export { plainAnchors, readWitnesses } from "../core/schema/doc";

const IS = (s: string) => new A.ImmutableString(s);
const BODY: A.Prop[] = ["body"];

/**
 * Apply plan ops to the mutable doc `d` (the one handed to `onChange`, edit already applied). Returns the ops it
 * could not apply: an `end`/`witness` for an id the document has no anchor for. That should never happen; the
 * session surfaces it rather than throwing, because a throw inside `change()` aborts the user's keystroke.
 */
export function writeOps(d: StetDoc, ops: readonly AnchorOp[]): AnchorOp[] {
  const skipped: AnchorOp[] = [];
  const cursor = (at: number) => IS(A.getCursor(d, BODY, at));
  for (const op of ops) {
    if (op.op === "born") {
      const a: StetDoc["anchors"][NodeId] = { at: cursor(op.at), born: IS(op.born) };
      if (op.parent) a.parent = IS(op.parent);
      d.anchors[op.id] = a;
      continue;
    }
    const a = d.anchors[op.id];
    if (!a) {
      skipped.push(op);
    } else if (op.op === "witness") {
      a.at = cursor(op.at);
    } else if (!a.end) {
      // `end` is set once: an anchor that already ended (a peer got there first) keeps its first verdict.
      a.end = op.kind === "merged" ? { kind: IS("merged"), into: IS(op.into) } : { kind: IS("deleted") };
    }
  }
  return skipped;
}
