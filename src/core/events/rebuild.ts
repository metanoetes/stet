// The rebuild path: Layer 1 rows from change bytes alone (`am_changes` is primary, the derived tables are not).
//
// Replay one stored change onto the previous state, take Automerge's own diff of the two as the body patches, and
// hand it to the same deriver the editor uses. No CodeMirror, no user events: that is the one thing the bytes cannot
// carry, so an in-paragraph paste rebuilds as `insert` and a cut as `delete` (a paste that creates a block is still
// `paste`, because its anchor says so in the bytes). `t_ms` comes from `am_changes.ingested_ms`, which Rust stores.
//
// Replay in `ingest_ord` order: each change's dependencies are then already present. Remote changes are not a Phase 1
// concern (there is no sync), but when they arrive they go through here too, one change at a time, with their author.
import * as A from "@automerge/automerge/slim";
import { plainAnchors } from "../schema/doc";
import type { StetDoc } from "../schema/doc";
import { patchesToL1Events, preEntriesOf } from "./derive";
import type { EventsBatch } from "./derive";

export interface ReplayedChange {
  before: A.Doc<StetDoc>;
  after: A.Doc<StetDoc>;
  /** The change's effect on `body`, as the editor binding would have phrased it. */
  patches: A.Patch[];
  hash: string;
}

/** Apply ONE change to `before` (which must already contain its dependencies) and describe it. */
export function replayChange(before: A.Doc<StetDoc>, change: Uint8Array): ReplayedChange {
  const hash = A.decodeChange(change).hash;
  const isGenesisBodyInit = before.body === undefined;
  const [after] = A.applyChanges(A.clone(before), [change]);
  const patches = A.diff(after, A.getHeads(before), A.getHeads(after)).filter((p) => {
    if (p.path[0] !== "body") return false;
    // Automerge represents creating `x.body = ""` in the genesis change as `{ action: "put", path: ["body"], value: "" }`.
    // Strip only that initial empty-text allocation when `before.body` did not exist yet; any later `put` on `body`
    // remains in `patches` so `rangesFromPatches` rejects it loudly.
    if (isGenesisBodyInit && p.action === "put" && p.path.length === 1 && (p as { value?: unknown }).value === "") {
      return false;
    }
    return true;
  });
  return { before, after, patches, hash };
}

export function rebuildEvents(r: ReplayedChange, ctx: { actorPubkey: string; tMs: number }): EventsBatch {
  return patchesToL1Events(r.after, r.patches, {
    actorPubkey: ctx.actorPubkey,
    tMs: ctx.tMs,
    nodeMap: { text: r.before.body ?? "", paras: preEntriesOf(r.before), anchors: plainAnchors(r.before) },
    changeHash: r.hash,
  });
}

/** Every change of `doc` in causal order (the set `am_changes` holds for a document), replayed from an empty doc. */
export function rebuildAll(doc: A.Doc<StetDoc>, ctx: { actorPubkey: string; tMs: (i: number) => number }): { batches: EventsBatch[]; final: A.Doc<StetDoc> } {
  const batches: EventsBatch[] = [];
  let d = A.init<StetDoc>();
  A.getAllChanges(doc).forEach((bytes, i) => {
    const r = replayChange(d, bytes);
    batches.push(rebuildEvents(r, { actorPubkey: ctx.actorPubkey, tMs: ctx.tMs(i) }));
    d = r.after;
  });
  return { batches, final: d };
}
