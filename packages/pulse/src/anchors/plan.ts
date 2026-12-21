// planTransition: classifyTransition + the decisions that need an id or a clock, as a list of anchor writes.
// Pure: ids come from the injected `mint`, time from `now`, the cut register is only PEEKED (never consumed here).
// The editor applies `ops` inside the same Automerge change as the edit; nothing here touches a document.
import type { NodeId } from "../automerge/doc";
import { classifyTransition } from "./classify";
import type { Edit, PreState, Transition } from "./classify";
import type { LastCutRegister } from "./lastCut";
import { firstInk } from "./split";
import type { Block } from "./split";

export type Born = "init" | "split" | "paste" | "move" | "repair";

/** `at` is an index into the POST-edit text; the writer turns it into a cursor inside the same change. */
export type AnchorOp =
  | { op: "born"; id: NodeId; born: Born; parent: NodeId | null; at: number }
  | { op: "end"; id: NodeId; kind: "deleted" }
  | { op: "end"; id: NodeId; kind: "merged"; into: NodeId }
  | { op: "witness"; id: NodeId; at: number };

/** The live paragraph map: one entry per post-edit block. */
export interface ParaEntry {
  id: NodeId;
  start: number;
  end: number;
  /** Index of the witness character. */
  witness: number;
}

export interface PlanContext {
  mint: () => NodeId;
  /** The edit is a paste (CM userEvent `input.paste`): fresh blocks are `paste`/`move`, not `init`. */
  paste: boolean;
  /** The edit is a cut (CM userEvent `delete.cut`). */
  cut: boolean;
  register: LastCutRegister;
  now: number;
}

export interface Plan {
  transition: Transition;
  paras: ParaEntry[];
  ops: AnchorOp[];
  /** Set for a cut inside one paragraph: the caller records it in the register (with its own `now`). */
  cutRecord: { text: string; nodeId: NodeId } | null;
}

/** The text a cut removed, and the paragraph all of its ink came from; null when it spans paragraphs or is blank. */
function cutOf(pre: PreState, edits: readonly Edit[]): { text: string; nodeId: NodeId } | null {
  if (edits.length !== 1) return null;
  const e = edits[0]!;
  if (e.toA <= e.fromA) return null;
  const a = firstInk(pre.text, e.fromA, e.toA);
  if (!/\S/.test(pre.text.charAt(a))) return null;
  let z = e.toA - 1;
  while (z > a && /\s/.test(pre.text.charAt(z))) z--;
  const p = pre.paras.find((q) => a >= q.start && a < q.end);
  if (!p || z >= p.end) return null;
  return { text: pre.text.slice(e.fromA, e.toA), nodeId: p.id };
}

export function planTransition(pre: PreState, post: { text: string; blocks?: Block[] }, edits: readonly Edit[], ctx: PlanContext): Plan {
  const t = classifyTransition(pre, post, edits);
  const ops: AnchorOp[] = [];

  for (const v of t.verdicts) {
    if (v.kind === "deleted") ops.push({ op: "end", id: v.id, kind: "deleted" });
    else if (v.kind === "merged") ops.push({ op: "end", id: v.id, kind: "merged", into: v.into });
  }
  const ids: NodeId[] = t.owners.map((o) => o as NodeId);
  for (const f of t.fresh) {
    const id = ctx.mint();
    ids[f.block] = id;
    const block = t.blocks[f.block]!;
    let born: Born;
    let parent = f.parent;
    if (f.parent !== null) born = "split";
    else if (ctx.paste) {
      const b = ctx.register.peek(block.text, ctx.now);
      born = b.born;
      if (b.born === "move") parent = b.parent;
    } else born = "init";
    ops.push({ op: "born", id, born, parent, at: t.witness[f.block]! });
  }
  for (const id of t.refresh) {
    const j = t.owners.indexOf(id);
    ops.push({ op: "witness", id, at: t.witness[j]! });
  }

  const paras: ParaEntry[] = t.blocks.map((b, j) => ({ id: ids[j]!, start: b.start, end: b.end, witness: t.witness[j]! }));
  return { transition: t, paras, ops, cutRecord: ctx.cut ? cutOf(pre, edits) : null };
}
