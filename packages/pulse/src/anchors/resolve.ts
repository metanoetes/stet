// resolveAnchors: who owns each paragraph, from document state alone (PROPOSAL §3). Pure.
//
// The caller resolves each anchor's cursor to an index (that needs the Automerge WASM; this file does not) and
// passes the LIVE anchors only (`end` unset). The rules:
//   - one witness in a block            -> that block keeps the id;
//   - several witnesses (a merge)       -> the earliest keeps it, the others are `merged` into it;
//   - none                              -> a repair candidate (`id: null`); minting is the caller's job.
//
// This is the RECONCILE path (load, remote merge). It can not tell deleted from merged, so it never writes
// `deleted`: that is classified at edit time (classify.ts) from the pre-edit map.
import type { NodeId } from "../automerge/doc";
import { firstInk, splitParagraphs } from "./split";
import type { Block } from "./split";

export interface Witness {
  id: NodeId;
  /** The index the anchor's cursor resolves to. */
  pos: number;
  /**
   * Whether the cursor's own character still exists (the caller checks that the cursor at `pos` is the same
   * cursor). A dead witness resolves to wherever the deletion point is, which can be a neighbour's first
   * character; it must never outrank a live one (identity theft by a tombstone).
   */
  alive?: boolean;
}

export interface ResolvedBlock extends Block {
  /** null = no witness: a repair candidate. */
  id: NodeId | null;
  /** Where this block's witness is (or should be written, for a repair candidate). */
  witness: number;
}

export interface Resolution {
  blocks: ResolvedBlock[];
  /** Losers of a multi-witness block. The caller writes `end = { merged, into }`. */
  merged: { id: NodeId; into: NodeId }[];
  /** Indexes into `blocks` that have no witness. */
  repair: number[];
  /** Live anchors whose witness is in no block (their text is gone). */
  orphans: NodeId[];
  /** Winners whose witness character is dead: their `anchor.at` should be re-pointed at `blocks[i].witness`. */
  refresh: NodeId[];
}

/**
 * A witness belongs to a block if it lies in [start, end]. `end` is inclusive on purpose: a witness whose
 * character was deleted at the very end of a paragraph resolves to the line terminator right after it.
 * (The next block can not start at `end`: it needs at least the terminator, so the ranges never overlap.)
 */
function blockOf(blocks: Block[], pos: number): number {
  let lo = 0;
  let hi = blocks.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const b = blocks[mid]!;
    if (pos < b.start) hi = mid - 1;
    else if (pos > b.end) lo = mid + 1;
    else return mid;
  }
  return -1;
}

const rank = (w: Witness) => (w.alive === false ? 1 : 0);
const order = (a: Witness, b: Witness) => rank(a) - rank(b) || a.pos - b.pos || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

export function resolveAnchors(text: string, witnesses: readonly Witness[]): Resolution {
  const blocks = splitParagraphs(text);
  const owned: Witness[][] = blocks.map(() => []);
  const orphans: NodeId[] = [];
  for (const w of witnesses) {
    const j = blockOf(blocks, w.pos);
    if (j < 0) orphans.push(w.id);
    else owned[j]!.push(w);
  }

  const out: ResolvedBlock[] = [];
  const merged: Resolution["merged"] = [];
  const repair: number[] = [];
  const refresh: NodeId[] = [];
  blocks.forEach((b, j) => {
    const ws = owned[j]!.slice().sort(order);
    const win = ws[0];
    if (!win) {
      repair.push(j);
      out.push({ ...b, id: null, witness: firstInk(text, b.start, b.end) });
      return;
    }
    for (const loser of ws.slice(1)) merged.push({ id: loser.id, into: win.id });
    // A live witness stays where it is. A dead one resolved to the deletion point: re-point it at the block's first character.
    if (win.alive === false) refresh.push(win.id);
    out.push({ ...b, id: win.id, witness: win.alive === false ? firstInk(text, b.start, b.end) : win.pos });
  });
  return { blocks: out, merged, repair, orphans, refresh };
}
