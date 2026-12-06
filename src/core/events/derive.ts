// patchesToL1Events: the Layer 1 rows (and the node births/ends) for ONE Automerge change. Pure.
//
// Pure means: same (doc, patches, ctx) -> same rows, every time. No clock (`tMs` is a parameter), no DOM, no Tauri,
// no network. It reads the Automerge document (deterministic for a given doc) and never writes it.
//
// WHY THIS IS THE REBUILD PATH TOO. `am_changes` is primary; `l1_events` change rows and `nodes` are derived
// (PROPOSAL §2). So the same function must run from the bytes alone: replay change N onto doc N-1, diff the two
// states into the same body patches the editor binding produces, and call it with the pre-edit state. The test
// `rebuild_equals_incremental` asserts the two paths agree row for row. The ONE fact the bytes cannot carry is the
// CodeMirror user event (`input.paste`, `delete.cut`): an in-paragraph paste is `insert` on rebuild and `paste`
// incrementally. Everything else is identical, and a paste that creates a block is `paste` on both, because the
// anchor it mints carries `born: 'paste'` / `'move'` in the bytes.
//
// The inputs, in order:
//   doc      the POST-edit document: doc_id, anchors after the change, and (unless `changeHash` is given) the hash
//            of the last local change.
//   patches  the body edits the binding applied, in post-edit coordinates: for each CodeMirror range a `del` (if it
//            deleted) and/or a `splice` (if it inserted) at the same index, ranges ascending. Anchors/marks are skipped.
//   ctx.nodeMap  the PRE-edit node state as plain data: text, paragraph entries, anchors.
//   ctx.postMap  optional: the editor's own post-edit paragraph map. Given, classification uses the editor's text
//            and ids (correct even while a remote change is merged but not pulled, when `doc.body` != editor text);
//            absent, it is derived from `doc` (the rebuild path has no editor).
import * as A from "@automerge/automerge/slim";
import { classifyTransition } from "../nodes/classify";
import type { Edit, PreEntry, Verdict } from "../nodes/classify";
import type { AnchorRecord, EndKind } from "../nodes/lineage";
import type { Born, ParaEntry } from "../nodes/plan";
import { resolveAnchors } from "../nodes/resolve";
import { plainAnchors, readWitnesses } from "../schema/doc";
import type { NodeId, StetDoc } from "../schema/doc";

/** The `l1_events.op_type` values Phase 1 produces. `accept`/`modify`/`dismiss` are Phase 4 and not representable here. */
export type OpType = "insert" | "delete" | "replace" | "paste" | "cut" | "split" | "merge";
export const PHASE1_OP_TYPES: readonly OpType[] = ["insert", "delete", "replace", "paste", "cut", "split", "merge"];

/** One `l1_events` row (snake_case, the SQL columns; the Rust boundary deserializes it as is). */
export interface L1Row {
  kind: "change";
  change_hash: string;
  /** The CodeMirror range this row describes. Stable for the same patch set; may skip numbers when a range touches no node. */
  ord: number;
  t_ms: number;
  actor_pubkey: string;
  node_id: NodeId;
  op_type: OpType;
  chars_ins: number;
  chars_del: number;
  inserted: string;
  deleted: string;
}

/** A node first seen in this change. `born_row` indexes `rows` (null: no row of this change is its origin). */
export interface NodeBirth {
  node_id: NodeId;
  born_kind: Born;
  parent_id: NodeId | null;
  born_row: number | null;
}

/** A node whose `end` was set by this change. `end_row` indexes `rows`. */
export interface NodeEnd {
  node_id: NodeId;
  end_kind: EndKind;
  merged_into: NodeId | null;
  end_row: number | null;
}

/** Everything one change contributes to the derived tables; what `Storage.appendEvents` takes. */
export interface EventsBatch {
  doc_id: string;
  rows: L1Row[];
  births: NodeBirth[];
  ends: NodeEnd[];
}

export interface PreEditState {
  /** The pre-edit editor text (== the pre-edit `doc.body` unless a remote change is pending). */
  text: string;
  paras: readonly PreEntry[];
  /** The pre-edit anchors, plain. */
  anchors: Readonly<Record<string, AnchorRecord>>;
}

export interface PostEditState {
  text: string;
  paras: readonly ParaEntry[];
}

export interface DeriveContext {
  /** The human author's x-only pubkey, 64 lowercase hex. Validated here: the Rust boundary rejects anything else. */
  actorPubkey: string;
  tMs: number;
  nodeMap: PreEditState;
  postMap?: PostEditState;
  /** The CodeMirror user event of the edit, when it was a paste or a cut. Editor-only; never present on rebuild. */
  userEvent?: "paste" | "cut";
  /** The hash of the change being described. Needed on the rebuild path, where the doc has no "last local change". */
  changeHash?: string;
}

/** One CodeMirror range as the binding applied it: pre-edit [fromA, toA) became post-edit [fromB, toB). */
export interface Range {
  fromA: number;
  toA: number;
  fromB: number;
  toB: number;
  deleted: string;
  inserted: string;
}

export const HEX64 = /^[0-9a-f]{64}$/;

const textOf = (v: unknown): string => (v instanceof Uint8Array ? new TextDecoder().decode(v) : String(v));

/**
 * Reconstruct canonical CodeMirror-style ranges from sequential `body` patches, in ascending pre-edit order.
 *
 * Both producers (`cmBinding` and Automerge's `A.diff` on the rebuild path) emit sequential `del` / `splice` patches
 * whose indices refer to the running text after all earlier patches in the list, though they may differ in order
 * (`del`-before-`splice` vs `splice`-before-`del`, reverse op order, or multi-op chunking). Replaying the patches
 * against a piece table of untouched pre-edit spans (`orig`) and modified spans (`edit`), then coalescing adjacent
 * `edit` pieces, yields the unique canonical decomposition into maximal touched ranges regardless of patch order.
 */
export function rangesFromPatches(patches: readonly A.Patch[]): Range[] {
  type OrigPiece = { kind: "orig"; fromA: number; toA: number };
  type EditPiece = { kind: "edit"; fromA: number; toA: number; ins: string };
  type Piece = OrigPiece | EditPiece;

  let pieces: Piece[] = [{ kind: "orig", fromA: 0, toA: Number.POSITIVE_INFINITY }];

  const lenB = (p: Piece): number => (p.kind === "orig" ? p.toA - p.fromA : p.ins.length);

  const normalize = () => {
    const next: Piece[] = [];
    for (const p of pieces) {
      if (p.kind === "edit" && p.fromA === p.toA && p.ins.length === 0) continue;
      if (p.kind === "orig" && p.fromA === p.toA) continue;
      const prev = next[next.length - 1];
      if (prev && prev.kind === "edit" && p.kind === "edit") {
        prev.toA = p.toA;
        prev.ins += p.ins;
      } else if (prev && prev.kind === "orig" && p.kind === "orig" && prev.toA === p.fromA) {
        prev.toA = p.toA;
      } else {
        next.push(p);
      }
    }
    pieces = next;
  };

  /** Ensure `posB` does not fall strictly inside an `orig` piece, so piece boundaries align with `posB`. */
  const splitOrigAt = (posB: number) => {
    let curB = 0;
    for (let i = 0; i < pieces.length; i++) {
      const p = pieces[i]!;
      const l = lenB(p);
      if (p.kind === "orig" && posB > curB && posB < curB + l) {
        const splitA = p.fromA + (posB - curB);
        pieces.splice(i, 1, { kind: "orig", fromA: p.fromA, toA: splitA }, { kind: "orig", fromA: splitA, toA: p.toA });
        return;
      }
      if (curB >= posB) return;
      curB += l;
    }
  };

  for (const p of patches) {
    if (p.path[0] !== "body") continue; // anchors, marks, other fields: not text
    if (p.action === "put") {
      throw new Error(`cannot derive Layer 1 rows from a 'put' on body (path ${JSON.stringify(p.path)}); body must only be spliced`);
    }
    if (p.path.length !== 2) continue;
    const x = p.path[1] as number;
    const detail = p as { length?: number; value?: unknown };
    if (p.action === "splice") {
      const ins = textOf(detail.value);
      if (ins.length === 0) continue;
      // Prefer merging into a touching `edit` piece first so `del`+`splice` at the same point stay one range.
      let curB = 0;
      let merged = false;
      for (const q of pieces) {
        const l = lenB(q);
        if (q.kind === "edit" && x >= curB && x <= curB + l) {
          const off = x - curB;
          q.ins = q.ins.slice(0, off) + ins + q.ins.slice(off);
          merged = true;
          break;
        }
        curB += l;
      }
      if (!merged) {
        splitOrigAt(x);
        curB = 0;
        for (let i = 0; i < pieces.length; i++) {
          const q = pieces[i]!;
          if (curB === x) {
            pieces.splice(i, 0, { kind: "edit", fromA: q.fromA, toA: q.fromA, ins });
            break;
          }
          curB += lenB(q);
        }
      }
      normalize();
    } else if (p.action === "del") {
      const del = detail.length ?? 1;
      if (del <= 0) continue;
      const endB = x + del;
      splitOrigAt(x);
      splitOrigAt(endB);
      let curB = 0;
      pieces = pieces.map((q): Piece => {
        const l = lenB(q);
        const b0 = curB;
        const b1 = curB + l;
        curB = b1;
        if (b1 <= x || b0 >= endB) return q;
        if (q.kind === "orig") {
          return { kind: "edit", fromA: q.fromA, toA: q.toA, ins: "" };
        }
        const cutStart = Math.max(0, x - b0);
        const cutEnd = Math.min(q.ins.length, endB - b0);
        return { kind: "edit", fromA: q.fromA, toA: q.toA, ins: q.ins.slice(0, cutStart) + q.ins.slice(cutEnd) };
      });
      normalize();
    }
  }

  const out: Range[] = [];
  let curB = 0;
  for (const p of pieces) {
    if (p.kind === "orig") {
      if (Number.isFinite(p.toA)) curB += p.toA - p.fromA;
      continue;
    }
    out.push({ fromA: p.fromA, toA: p.toA, fromB: curB, toB: curB + p.ins.length, deleted: "", inserted: p.ins });
    curB += p.ins.length;
  }
  return out;
}

/** The live paragraph map of `doc`: one entry per block that has a witness. Safe on an uninitialised `A.init()` doc. */
export function paraEntriesOf(doc: A.Doc<StetDoc>): ParaEntry[] {
  if (typeof doc.body !== "string") return [];
  const out: ParaEntry[] = [];
  for (const b of resolveAnchors(doc.body, readWitnesses(doc)).blocks) {
    if (b.id !== null) out.push({ id: b.id, start: b.start, end: b.end, witness: b.witness });
  }
  return out;
}

/** The pre-edit paragraph entries of `doc` (the rebuild path builds `nodeMap.paras` with this). */
export const preEntriesOf = paraEntriesOf;

function localChangeHash(doc: A.Doc<StetDoc>): string {
  const change = A.getLastLocalChange(doc);
  if (!change) throw new Error("doc has no local change: pass ctx.changeHash when deriving a replayed change");
  return A.decodeChange(change).hash;
}

/** The `op_type` of every row of this change: a structural verdict first (S4's precedence), else the range's own shape. */
function structuralOp(verdicts: readonly Verdict[], births: readonly NodeBirth[], userEvent: DeriveContext["userEvent"]): OpType | null {
  if (verdicts.some((v) => v.kind === "split")) return "split";
  if (verdicts.some((v) => v.kind === "merged")) return "merge";
  if (births.some((b) => b.born_kind === "paste" || b.born_kind === "move") || userEvent === "paste") return "paste";
  if (userEvent === "cut") return "cut";
  return null;
}

export function patchesToL1Events(doc: A.Doc<StetDoc>, patches: readonly A.Patch[], ctx: DeriveContext): EventsBatch {
  if (!HEX64.test(ctx.actorPubkey)) throw new Error(`actorPubkey must be 64 lowercase hex characters (got ${ctx.actorPubkey.length})`);
  const changeHash = ctx.changeHash ?? localChangeHash(doc);

  const ranges = rangesFromPatches(patches);
  for (const r of ranges) r.deleted = ctx.nodeMap.text.slice(r.fromA, r.toA);

  const post: PostEditState = ctx.postMap ?? { text: doc.body, paras: paraEntriesOf(doc) };
  const edits: Edit[] = ranges.map((r) => ({ fromA: r.fromA, toA: r.toA, fromB: r.fromB, toB: r.toB }));
  const t = classifyTransition({ text: ctx.nodeMap.text, paras: ctx.nodeMap.paras }, { text: post.text }, edits);

  // Node changes: an anchor that appeared, or gained an `end`, between the pre-edit anchors and the document's.
  // Sort by `node_id` and emit births parents-first so the batch is deterministic and FK-safe even without deferred FKs.
  const anchors = plainAnchors(doc);
  const rawBirths: NodeBirth[] = [];
  const ends: NodeEnd[] = [];
  for (const id of Object.keys(anchors).sort()) {
    const a = anchors[id]!;
    const before = ctx.nodeMap.anchors[id];
    if (!before) rawBirths.push({ node_id: id as NodeId, born_kind: a.born as Born, parent_id: a.parent ?? null, born_row: null });
    else if (a.end && !before.end) ends.push({ node_id: id as NodeId, end_kind: a.end.kind, merged_into: a.end.into ?? null, end_row: null });
  }
  const births: NodeBirth[] = [];
  const remaining = [...rawBirths];
  while (remaining.length > 0) {
    const waitingIds = new Set(remaining.map((b) => b.node_id));
    const idx = remaining.findIndex((b) => b.parent_id === null || !waitingIds.has(b.parent_id));
    births.push(remaining.splice(idx >= 0 ? idx : 0, 1)[0]!);
  }

  // Rows: one per range. Attribute deletions/replacements to the first pre-edit paragraph whose interior characters
  // were touched (`[fromA, toA)`), else a pre-edit boundary (`fromA`), else a post-edit block overlapped by the
  // inserted span (`[fromB, toB)`), else a post-edit boundary (`fromB`, e.g. a deleted separator that merged blocks).
  // A range that touches no node either way (whitespace typed into the void) makes no row: there is no node_id for it.
  const structural = structuralOp(t.verdicts, births, ctx.userEvent);
  const pending: { row: L1Row; range: Range }[] = [];
  ranges.forEach((r, i) => {
    const preStrict = r.toA > r.fromA ? ctx.nodeMap.paras.find((p) => p.start < r.toA && r.fromA < p.end) : undefined;
    const preBoundary = preStrict ?? ctx.nodeMap.paras.find((p) => p.start <= r.fromA && r.fromA <= p.end);
    const postStrict =
      preBoundary ? undefined : r.toB > r.fromB ? post.paras.find((p) => p.start < r.toB && r.fromB < p.end) : undefined;
    const postBoundary = preBoundary || postStrict ? undefined : post.paras.find((p) => p.start <= r.fromB && r.fromB <= p.end);
    const node_id = (preBoundary ?? postStrict ?? postBoundary)?.id;
    if (!node_id) return;
    const chars_ins = r.inserted.length;
    const chars_del = r.deleted.length;
    pending.push({
      row: {
        kind: "change",
        change_hash: changeHash,
        ord: i,
        t_ms: ctx.tMs,
        actor_pubkey: ctx.actorPubkey,
        node_id,
        op_type: structural ?? (chars_ins > 0 && chars_del > 0 ? "replace" : chars_ins > 0 ? "insert" : "delete"),
        chars_ins,
        chars_del,
        inserted: r.inserted,
        deleted: r.deleted,
      },
      range: r,
    });
  });
  const rows = pending.map((p) => p.row);

  // `born_row`: the row in the paragraph the node was born from (a split tail's parent, a move's source), else a row
  // whose inserted text overlaps the new block. `end_row`: the row in the ended paragraph, else a row whose deleted
  // text overlaps it. A pure insert has no pre-edit extent; a pure delete has no post-edit extent.
  const touches = (i: number, span: { start: number; end: number }, space: "pre" | "post"): boolean => {
    const r = pending[i]!.range;
    const [a, b] = space === "pre" ? [r.fromA, r.toA] : [r.fromB, r.toB];
    if (b > a) return a <= span.end && b >= span.start;
    return a >= span.start && a <= span.end;
  };
  for (const b of births) {
    const byParent = b.parent_id !== null ? rows.findIndex((r) => r.node_id === b.parent_id) : -1;
    if (byParent >= 0) {
      b.born_row = byParent;
      continue;
    }
    const block = post.paras.find((p) => p.id === b.node_id);
    const i = block ? pending.findIndex((_p, k) => touches(k, block, "post")) : -1;
    b.born_row = i >= 0 ? i : null;
  }
  for (const e of ends) {
    const byId = rows.findIndex((r) => r.node_id === e.node_id);
    if (byId >= 0) {
      e.end_row = byId;
      continue;
    }
    const pre = ctx.nodeMap.paras.find((p) => p.id === e.node_id);
    const i = pre ? pending.findIndex((_p, k) => touches(k, pre, "pre")) : -1;
    e.end_row = i >= 0 ? i : null;
  }

  return { doc_id: doc.doc_id.toString(), rows, births, ends };
}
