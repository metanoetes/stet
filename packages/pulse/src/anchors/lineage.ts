// Node rows and lineage walks. Pure: plain records in, plain records out (no Automerge here).
//
// `nodeRows` is the shape of the `nodes` table row the Layer 1 deriver writes (S5), minus `doc_id`, `born_tx` and
// `end_tx`, which come from the L1 event the deriver appends for the change. `origin` and `carriers` are the two
// directions of the Ghost View contract:
//   origin(x)   : x, its parent, its parent's parent ...  -> where x's text came FROM (history before a split/move).
//   carriers(x) : the LIVE paragraphs that carry x's text now -> where x's text went TO.
// Ghost View goes blank on a paragraph exactly when one of these comes back empty although text survives.
import type { NodeId } from "../automerge/doc";

export type EndKind = "deleted" | "merged";

/** An anchor with the Automerge `ImmutableString`s unwrapped. */
export interface AnchorRecord {
  born: string;
  parent?: NodeId;
  end?: { kind: EndKind; into?: NodeId };
}

export interface NodeRow {
  node_id: NodeId;
  born_kind: string;
  parent_id: NodeId | null;
  end_kind: EndKind | null;
  merged_into: NodeId | null;
}

export function nodeRows(anchors: Readonly<Record<string, AnchorRecord>>): NodeRow[] {
  return Object.entries(anchors)
    .map(([id, a]) => ({
      node_id: id as NodeId,
      born_kind: a.born,
      parent_id: a.parent ?? null,
      end_kind: a.end?.kind ?? null,
      merged_into: a.end?.kind === "merged" ? (a.end.into ?? null) : null,
    }))
    .sort((x, y) => (x.node_id < y.node_id ? -1 : 1));
}

const byId = (rows: readonly NodeRow[]) => new Map(rows.map((r) => [r.node_id, r]));

/** `id` and its ancestors by `parent_id`, nearest first. Stops at a missing row or a cycle. */
export function origin(rows: readonly NodeRow[], id: NodeId): NodeId[] {
  const m = byId(rows);
  const out: NodeId[] = [];
  const seen = new Set<NodeId>();
  for (let cur: NodeId | null = id; cur && !seen.has(cur) && m.has(cur); cur = m.get(cur)!.parent_id) {
    seen.add(cur);
    out.push(cur);
  }
  return out;
}

/** The live nodes that carry `id`'s text now: itself if alive, its `merged_into` target, and every split/move descendant. */
export function carriers(rows: readonly NodeRow[], id: NodeId): NodeId[] {
  const m = byId(rows);
  const children = new Map<NodeId, NodeId[]>();
  for (const r of rows) if (r.parent_id) children.set(r.parent_id, [...(children.get(r.parent_id) ?? []), r.node_id]);
  const out = new Set<NodeId>();
  const seen = new Set<NodeId>();
  const walk = (x: NodeId) => {
    if (seen.has(x)) return;
    seen.add(x);
    const r = m.get(x);
    if (!r) return;
    if (r.end_kind === null) out.add(x);
    if (r.merged_into) walk(r.merged_into);
    for (const c of children.get(x) ?? []) walk(c);
  };
  walk(id);
  return [...out].sort();
}
