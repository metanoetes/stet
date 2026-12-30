// Anchor lineage types shared by Automerge doc helpers.
import type { NodeId } from "../automerge/doc";

export type EndKind = "deleted" | "merged";

/** An anchor with the Automerge `ImmutableString`s unwrapped. */
export interface AnchorRecord {
  born: string;
  parent?: NodeId;
  end?: { kind: EndKind; into?: NodeId };
}
