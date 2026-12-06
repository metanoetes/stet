// The Automerge side of paragraph identity: read anchors out of a doc, write plan ops into a change.
// This is the only editor file that knows the shape of `doc.anchors`.
import * as A from "@automerge/automerge/slim";
import type { AnchorOp, AnchorRecord, EndKind, Witness } from "../core/nodes";
import type { NodeId, StetDoc } from "../core/schema/doc";

const IS = (s: string) => new A.ImmutableString(s);
const BODY: A.Prop[] = ["body"];

/** Live anchors (no `end`) with their cursors resolved to indexes, and whether each cursor's own character still exists. */
export function readWitnesses(doc: A.Doc<StetDoc>): Witness[] {
  const len = doc.body.length;
  const out: Witness[] = [];
  for (const [id, a] of Object.entries(doc.anchors)) {
    if (a.end) continue;
    const cursor = a.at.toString();
    const pos = A.getCursorPosition(doc, BODY, cursor);
    // A cursor string is the op id of its character. If the character at `pos` has a different op id, the witness
    // character was deleted and `pos` is merely where the deletion point resolved.
    const alive = pos < len && A.getCursor(doc, BODY, pos) === cursor;
    out.push({ id: id as NodeId, pos, alive });
  }
  return out;
}

/** `doc.anchors` as plain records (ImmutableStrings unwrapped), the input of `nodeRows`. */
export function plainAnchors(doc: A.Doc<StetDoc>): Record<string, AnchorRecord> {
  const out: Record<string, AnchorRecord> = {};
  for (const [id, a] of Object.entries(doc.anchors)) {
    const rec: AnchorRecord = { born: a.born.toString() };
    if (a.parent) rec.parent = a.parent.toString() as NodeId;
    if (a.end) {
      rec.end = { kind: a.end.kind.toString() as EndKind };
      if (a.end.into) rec.end.into = a.end.into.toString() as NodeId;
    }
    out[id] = rec;
  }
  return out;
}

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
