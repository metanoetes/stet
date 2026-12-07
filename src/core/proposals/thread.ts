// The thread tree (Phase 4, `docs/thread-dag.md` §4). Pure: rows in, a two-level tree out. No DOM, no clock.
//
// The stored shape is a DAG — a reply may have several parents (a merge). The rendered shape is an indented
// list, so this module is the only place that turns edges into nesting, and it does it defensively:
//
//   - a message with no causal edge is a root, in creation order;
//   - a message with causal parents hangs under the FIRST parent and lists all of them in `mergedFrom`;
//   - an edge that names a message this thread does not have is dropped;
//   - an edge whose parent is itself a reply is dropped: that would be a third level, which `0006` refuses. The
//     message it was hanging from is reported as an ORPHAN rather than promoted to a root — its own row says it
//     answers something, so presenting it as a top-level comment would be a lie about the stored shape;
//   - a message no root reaches is reported as an orphan, never silently dropped: it cannot happen through the
//     triggers, and if it ever does the margin should say so rather than lose a comment.
//
// `state.ts` is the wire; this file is the view-model. Neither knows what React is.
import type { AssociativeEdgeKind, CausalEdgeKind, EdgeDto, MessageDto } from "./state";

export interface LinkEdge {
  kind: AssociativeEdgeKind;
  /** The message this one points at. */
  parent: MessageDto;
}

export interface ThreadNode {
  msg: MessageDto;
  /** Level-2 messages that answer this one, in creation order. */
  replies: ThreadNode[];
  /** Every causal parent of this node when there is more than one (a merge). Empty for a plain reply. */
  mergedFrom: MessageDto[];
  /** Associative edges leaving this message. They never nest anything. */
  links: LinkEdge[];
}

export interface ThreadTree {
  roots: ThreadNode[];
  /** Messages that cannot be placed. Under the triggers this is empty; the margin says so if it is not. */
  orphans: MessageDto[];
}

const isCausal = (k: EdgeDto["kind"]): k is CausalEdgeKind => k === "reply" || k === "merge";
const isAssociative = (k: EdgeDto["kind"]): k is AssociativeEdgeKind => k === "contradicts" || k === "echoes" || k === "tag";

export function buildThreadTree(messages: readonly MessageDto[], edges: readonly EdgeDto[]): ThreadTree {
  const byId = new Map(messages.map((m) => [m.msgId, m]));
  const causal = new Map<string, string[]>(); // child -> parents, in the order the edges were stored
  const links = new Map<string, LinkEdge[]>();

  for (const e of edges) {
    const child = byId.get(e.childMsgId);
    const parent = byId.get(e.parentMsgId);
    if (!child || !parent || child.msgId === parent.msgId) continue;
    if (isCausal(e.kind)) {
      const list = causal.get(e.childMsgId) ?? [];
      if (!list.includes(e.parentMsgId)) list.push(e.parentMsgId);
      causal.set(e.childMsgId, list);
    } else if (isAssociative(e.kind)) {
      const list = links.get(e.childMsgId) ?? [];
      if (!list.some((l) => l.kind === e.kind && l.parent.msgId === parent.msgId)) list.push({ kind: e.kind, parent });
      links.set(e.childMsgId, list);
    }
  }

  // Depth 3 is refused by the schema; a hand-written row that claims it is detached here, not rendered. The set is
  // a snapshot: filtering as we go would make the decision depend on iteration order and could un-detach a cycle.
  const detached = new Set<string>();
  const answersSomething = new Set([...causal.keys()]);
  for (const [child, parents] of [...causal]) {
    const usable = parents.filter((p) => !answersSomething.has(p));
    if (usable.length === 0) {
      causal.delete(child);
      detached.add(child);
    } else if (usable.length !== parents.length) {
      causal.set(child, usable);
    }
  }

  const nodes = new Map<string, ThreadNode>(
    messages.map((m) => [m.msgId, { msg: m, replies: [], mergedFrom: [], links: links.get(m.msgId) ?? [] }]),
  );

  const roots: ThreadNode[] = [];
  const placed = new Set<string>();
  for (const m of messages) {
    if (causal.has(m.msgId) || detached.has(m.msgId)) continue;
    roots.push(nodes.get(m.msgId)!);
    placed.add(m.msgId);
  }

  for (const m of messages) {
    const parents = causal.get(m.msgId);
    if (!parents) continue;
    const home = nodes.get(parents[0]!);
    if (!home) continue;
    const node = nodes.get(m.msgId)!;
    node.mergedFrom = parents.length > 1 ? parents.map((p) => nodes.get(p)!.msg) : [];
    home.replies.push(node);
    placed.add(m.msgId);
  }

  return { roots, orphans: messages.filter((m) => !placed.has(m.msgId)) };
}
