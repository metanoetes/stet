// Where does a margin card's paragraph live NOW? Pure.
//
// A card is anchored to a `node_id`. Paragraphs split, merge and die, and the card must still land in the right place,
// or say honestly that it cannot. The answer comes from the document's own anchors (`Anchor.end`), which are
// authoritative once written (docs/margin-and-modes.md §1):
//
//   alive                      -> the card sits on that paragraph.
//   split                      -> the ORIGINAL node id stays on whichever half kept it (the new half is a child, not
//                                 the card's home). The card follows the id. The author can move it.
//   merged into S              -> the card follows to the survivor S (a chain of merges is followed).
//   deleted                    -> the paragraph is gone: the card says so and is not attached to a neighbour. It is
//                                 never silently re-anchored to a paragraph that merely sits where it used to.
//   no anchor / alive in the doc but not in the text -> `unknown`: we do not guess.
import type { AnchorRecord } from "../nodes/lineage";

export type Home =
  | { status: "live"; nodeId: string; /** The merge hops taken, in order (empty when the card never moved). */ via: string[] }
  | { status: "deleted" }
  | { status: "unknown" };

const MAX_HOPS = 64;

export function resolveHome(
  nodeId: string,
  anchors: Readonly<Record<string, AnchorRecord>>,
  liveIds: ReadonlySet<string>,
): Home {
  let cur = nodeId;
  const via: string[] = [];
  for (let hop = 0; hop <= MAX_HOPS; hop++) {
    const rec = anchors[cur];
    if (!rec) return { status: "unknown" };
    if (!rec.end) return liveIds.has(cur) ? { status: "live", nodeId: cur, via } : { status: "unknown" };
    if (rec.end.kind === "deleted") return { status: "deleted" };
    if (!rec.end.into) return { status: "unknown" };
    cur = rec.end.into;
    via.push(cur);
  }
  return { status: "unknown" }; // a cycle in bad data terminates here instead of looping
}
