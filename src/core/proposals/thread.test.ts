// `docs/thread-dag.md` §4 and §7: rows in, two levels out, and nothing rendered that the schema would refuse.
import { describe, expect, it } from "vitest";
import { buildThreadTree } from "./thread";
import type { EdgeDto, MessageDto } from "./state";

const msg = (id: string, body = id, createdMs = 0): MessageDto => ({ msgId: id, authorPubkey: "aa", body, createdMs });
const edge = (child: string, parent: string, kind: EdgeDto["kind"]): EdgeDto => ({ childMsgId: child, parentMsgId: parent, kind });

describe("buildThreadTree", () => {
  it("is flat when there are no edges: every message is a root, in creation order", () => {
    const tree = buildThreadTree([msg("m_1"), msg("m_2"), msg("m_3")], []);
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1", "m_2", "m_3"]);
    expect(tree.roots.every((n) => n.replies.length === 0)).toBe(true);
    expect(tree.orphans).toEqual([]);
  });

  it("hangs a reply under its one parent, keeping creation order inside the parent", () => {
    const tree = buildThreadTree(
      [msg("m_1"), msg("m_2"), msg("m_3"), msg("m_4")],
      [edge("m_3", "m_1", "reply"), edge("m_4", "m_1", "reply")],
    );
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1", "m_2"]);
    const first = tree.roots[0]!;
    expect(first.replies.map((r) => r.msg.msgId)).toEqual(["m_3", "m_4"]);
    expect(first.replies[0]!.mergedFrom).toEqual([]);
  });

  it("renders a merge once, under the first parent, listing every parent", () => {
    const tree = buildThreadTree(
      [msg("m_1"), msg("m_2"), msg("m_3")],
      [edge("m_3", "m_1", "merge"), edge("m_3", "m_2", "merge")],
    );
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1", "m_2"]);
    const merged = tree.roots[0]!.replies;
    expect(merged).toHaveLength(1);
    expect(merged[0]!.msg.msgId).toBe("m_3");
    expect(merged[0]!.mergedFrom.map((m) => m.msgId)).toEqual(["m_1", "m_2"]);
    expect(tree.roots[1]!.replies).toEqual([]);
    expect(tree.orphans).toEqual([]);
  });

  it("drops an edge to a message this thread does not have", () => {
    const tree = buildThreadTree([msg("m_1"), msg("m_2")], [edge("m_2", "m_9", "reply")]);
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1", "m_2"]);
    expect(tree.orphans).toEqual([]);
  });

  it("refuses a third level: the grandchild is an orphan, never a root", () => {
    const tree = buildThreadTree(
      [msg("m_1"), msg("m_2"), msg("m_3")],
      [edge("m_2", "m_1", "reply"), edge("m_3", "m_2", "reply")],
    );
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1"]);
    expect(tree.roots[0]!.replies.map((r) => r.msg.msgId)).toEqual(["m_2"]);
    // m_3 claims to answer a reply. It is not shown as a top-level comment: it is reported.
    expect(tree.orphans.map((m) => m.msgId)).toEqual(["m_3"]);
  });

  it("terminates on a hand-written cycle and reports both ends", () => {
    const tree = buildThreadTree([msg("m_1"), msg("m_2")], [edge("m_1", "m_2", "reply"), edge("m_2", "m_1", "reply")]);
    expect(tree.roots).toEqual([]);
    expect(tree.orphans.map((m) => m.msgId)).toEqual(["m_1", "m_2"]);
  });

  it("keeps an associative link as a flair and never as nesting", () => {
    const tree = buildThreadTree(
      [msg("m_1"), msg("m_2")],
      [edge("m_2", "m_1", "contradicts"), edge("m_2", "m_1", "echoes")],
    );
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1", "m_2"]);
    expect(tree.roots[1]!.links.map((l) => l.kind)).toEqual(["contradicts", "echoes"]);
    expect(tree.roots[1]!.links[0]!.parent.msgId).toBe("m_1");
  });

  it("ignores a self-edge and a duplicate causal parent", () => {
    const tree = buildThreadTree([msg("m_1"), msg("m_2")], [edge("m_1", "m_1", "reply"), edge("m_2", "m_1", "reply"), edge("m_2", "m_1", "reply")]);
    expect(tree.roots.map((n) => n.msg.msgId)).toEqual(["m_1"]);
    expect(tree.roots[0]!.replies).toHaveLength(1);
    expect(tree.roots[0]!.replies[0]!.mergedFrom).toEqual([]);
  });

  it("treats an unknown kind as neither causal nor associative", () => {
    const tree = buildThreadTree(
      [msg("m_1"), msg("m_2")],
      [{ childMsgId: "m_2", parentMsgId: "m_1", kind: "cites" as EdgeDto["kind"] }],
    );
    expect(tree.roots).toHaveLength(2);
    expect(tree.roots[1]!.links).toEqual([]);
  });
});
