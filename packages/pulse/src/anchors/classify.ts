// classifyTransition: what happened to each paragraph in ONE edit. Pure.
//
// WHY THIS RUNS AT EDIT TIME. "Deleted" and "merged" can not be told apart from document state afterwards:
// the index API hides tombstones, so the witness of a deleted paragraph resolves onto its neighbour and looks
// exactly like a merge (measured in the S3 spike, verdict 2). Only the pre-edit paragraph map plus the edit
// ranges still know which characters died. The verdict is written to `anchor.end` and is authoritative from then on.
//
// THE MODEL: SURVIVING INK. A pre-edit paragraph P "lives on" in every post-edit block that contains at least one
// of its non-whitespace characters that the edit did not delete. From that one idea:
//   - ink in no block                 -> deleted        (select-all + Delete; cut)
//   - ink only in P's home block      -> kept
//   - ink in several blocks           -> split          (the home block keeps the id; the others are tails)
//   - home block also holds an earlier paragraph's ink -> merged into that paragraph (Backspace at a paragraph start)
// P's HOME block is the block holding P's witness character if it survived, else the earliest block with P's ink.
//
// REWRITE. If one edit deletes ALL of P's ink and inserts new ink right there (type over a selected paragraph,
// paste over it), P's text was replaced, not removed. P keeps its id (`kept`, `rewrite: true`) and takes the
// block the inserted text opened, provided no surviving paragraph already owns that block. A selection that is
// deleted with nothing inserted is `deleted`. This is a judgement call, recorded in docs/PHASE1-NOTES.md.
import type { NodeId } from "../automerge/doc";
import { firstInk, splitParagraphs } from "./split";
import type { Block } from "./split";

export interface PreEntry {
  id: NodeId;
  start: number;
  end: number;
  /** Index of the witness character in the pre-edit text. */
  witness: number;
}

export interface PreState {
  text: string;
  paras: readonly PreEntry[];
}

/** One ChangeSet range: pre-edit [fromA, toA) became post-edit [fromB, toB). Ascending and non-overlapping. */
export interface Edit {
  fromA: number;
  toA: number;
  fromB: number;
  toB: number;
}

export type Verdict =
  | { kind: "kept"; id: NodeId; block: number; rewrite: boolean }
  | { kind: "split"; id: NodeId; block: number; tails: number[] }
  | { kind: "deleted"; id: NodeId }
  | { kind: "merged"; id: NodeId; into: NodeId };

export interface FreshBlock {
  block: number;
  /** The paragraph whose ink also sits in this block (a split tail), else null (nothing came from the old text). */
  parent: NodeId | null;
}

export interface Transition {
  /** The post-edit blocks. */
  blocks: Block[];
  /** One per pre-edit paragraph, in order. */
  verdicts: Verdict[];
  /** Per post-edit block: the surviving paragraph that owns it, or null (see `fresh`). */
  owners: (NodeId | null)[];
  /** The blocks nobody owns: they need a new id. */
  fresh: FreshBlock[];
  /** Per post-edit block: where its witness character is (carried over, or the block's first character). */
  witness: number[];
  /** Owners whose witness character died: their `anchor.at` must be rewritten to `witness[block]`. */
  refresh: NodeId[];
}

/** Where pre-edit index `i` lands, or -1 if the edit deleted that character. */
export function mapIndex(edits: readonly Edit[], i: number): number {
  let delta = 0;
  for (const e of edits) {
    if (e.fromA > i) break;
    if (i < e.toA) return -1;
    delta += e.toB - e.fromB - (e.toA - e.fromA);
  }
  return i + delta;
}

const isInk = (c: number) => c !== 32 && c !== 9 && c !== 10 && c !== 13;

function blockAt(blocks: readonly Block[], pos: number): number {
  let lo = 0;
  let hi = blocks.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const b = blocks[mid]!;
    if (pos < b.start) hi = mid - 1;
    else if (pos >= b.end) lo = mid + 1;
    else return mid;
  }
  return -1;
}

interface Info {
  /** Post blocks holding some of P's surviving ink, ascending. */
  blocks: number[];
  /** The block P calls home, or -1 (no surviving ink). */
  home: number;
  witnessSurvived: boolean;
  witnessAt: number;
  /** Set when P was rewritten: the block the inserted text opened. */
  adopted: number;
}

export function classifyTransition(pre: PreState, post: { text: string; blocks?: Block[] }, edits: readonly Edit[]): Transition {
  const blocks = post.blocks ?? splitParagraphs(post.text);
  const paras = pre.paras;

  const info: Info[] = paras.map((p) => {
    const inf: Info = { blocks: [], home: -1, witnessSurvived: false, witnessAt: -1, adopted: -1 };
    const wInside = p.witness >= p.start && p.witness < p.end;

    // Fast path: no edit touches P (inclusive of its edges), so all of its ink survives. If a post block has exactly
    // P's shifted extent, nothing structural changed around it and that block is its home. Otherwise fall through.
    if (!edits.some((e) => e.fromA <= p.end && e.toA >= p.start)) {
      let shift = 0;
      for (const e of edits) if (e.toA < p.start) shift += e.toB - e.fromB - (e.toA - e.fromA);
      const j = blockAt(blocks, p.start + shift);
      const b = blocks[j];
      if (b && b.start === p.start + shift && b.end === p.end + shift) {
        inf.blocks = [j];
        inf.home = j;
        inf.witnessSurvived = wInside;
        inf.witnessAt = wInside ? p.witness + shift : -1;
        return inf;
      }
    }

    // Slow path: walk P's ink and see where each surviving character landed.
    const seen: number[] = [];
    for (let i = p.start; i < p.end; i++) {
      if (!isInk(pre.text.charCodeAt(i))) continue;
      const m = mapIndex(edits, i);
      if (m < 0) continue;
      const j = blockAt(blocks, m);
      if (j < 0) continue;
      if (seen[seen.length - 1] !== j) seen.push(j);
      if (i === p.witness) {
        inf.witnessSurvived = true;
        inf.witnessAt = m;
      }
    }
    inf.blocks = seen;
    if (seen.length > 0) {
      const wb = inf.witnessSurvived ? blockAt(blocks, inf.witnessAt) : -1;
      inf.home = wb >= 0 && seen.includes(wb) ? wb : seen[0]!;
      if (wb < 0 || !seen.includes(wb)) inf.witnessSurvived = false;
    }
    return inf;
  });

  // Owner of each block: the earliest paragraph whose home it is.
  const owners: (NodeId | null)[] = blocks.map(() => null);
  const ownerIdx: number[] = blocks.map(() => -1);
  paras.forEach((p, k) => {
    const h = info[k]!.home;
    if (h >= 0 && ownerIdx[h] === -1) {
      ownerIdx[h] = k;
      owners[h] = p.id;
    }
  });

  // Rewrite: P lost all of its ink to ONE edit that inserted ink at the same place.
  paras.forEach((p, k) => {
    const inf = info[k]!;
    if (inf.home >= 0) return;
    const a = firstInk(pre.text, p.start, p.end);
    let z = p.end - 1;
    while (z > a && !isInk(pre.text.charCodeAt(z))) z--;
    if (!isInk(pre.text.charCodeAt(a))) return;
    const e = edits.find((x) => x.fromA <= a && x.toA > z);
    if (!e) return;
    const ins = post.text.slice(e.fromB, e.toB);
    const q = ins.search(/[^ \t\r\n]/);
    if (q < 0) return;
    const j = blockAt(blocks, e.fromB + q);
    if (j < 0 || ownerIdx[j] !== -1) return;
    inf.adopted = j;
    ownerIdx[j] = k;
    owners[j] = p.id;
  });

  // Blocks nobody owns: a split tail if some paragraph's ink is in them, else brand new.
  const fresh: FreshBlock[] = [];
  blocks.forEach((_, j) => {
    if (owners[j] !== null) return;
    const k = paras.findIndex((_p, kk) => info[kk]!.blocks.includes(j));
    fresh.push({ block: j, parent: k >= 0 ? paras[k]!.id : null });
  });

  const witness = blocks.map((b) => firstInk(post.text, b.start, b.end));
  const refresh: NodeId[] = [];
  const verdicts: Verdict[] = paras.map((p, k) => {
    const inf = info[k]!;
    if (inf.adopted >= 0) {
      refresh.push(p.id);
      return { kind: "kept", id: p.id, block: inf.adopted, rewrite: true };
    }
    if (inf.home < 0) return { kind: "deleted", id: p.id };
    if (ownerIdx[inf.home] !== k) return { kind: "merged", id: p.id, into: owners[inf.home]! };
    if (inf.witnessSurvived) witness[inf.home] = inf.witnessAt;
    else refresh.push(p.id);
    const tails = fresh.filter((f) => f.parent === p.id).map((f) => f.block);
    return tails.length > 0 ? { kind: "split", id: p.id, block: inf.home, tails } : { kind: "kept", id: p.id, block: inf.home, rewrite: false };
  });

  return { blocks, verdicts, owners, fresh, witness, refresh };
}
