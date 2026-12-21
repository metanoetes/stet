# Threads are a two-level DAG — Phase 4 spec (margin)

> **Superseded — 2026-12-20.** The DSH-first model is a strict causal `posts.parent_post_id` tree plus
> a separate associative `post_edges` graph. This two-level thread DAG describes the pre-core-first
> implementation only and is not the current data model. See `SPEC.md` §3.

Status: **decided 2026-12-07**, historical for the margin thread model. Supersedes the flat
`thread_messages` list of Phase 4 slice A (`docs/PHASE4-NOTES.md` §A) and nothing else.

## 1. The shape

A thread is anchored to one paragraph (`threads.node_id`) and holds **two levels of message**:

| level | what it is | how it is stored |
|---|---|---|
| 0 | the thread itself, anchored to the paragraph | `threads` row |
| 1 | **top-level messages**: comments on the paragraph. No causal parent | `thread_messages` + no causal edge |
| 2 | **one reply level**: messages that answer one or more level-1 messages | `thread_messages` + causal edges |

A level-2 message may not parent anything. That is the whole of "two levels": rendering is one
indent, no recursion, and there is no collapse-inside-collapse to design. Relaxing it later means
dropping one trigger, not a rewrite.

Edges live in `thread_edges(child_msg_id, parent_msg_id, kind)`. Two families, and the difference
is load-bearing:

- **Causal** (`reply`, `merge`) — define the level. `reply` is exactly one parent. `merge` is two
  or more, and means this message was written *from* those: the author synthesised two branches of
  the conversation into one reply. Merges are why the structure is a DAG and not a tree.
- **Associative** (`contradicts`, `echoes`, `tag`) — say one message relates to another without
  claiming descent. They never affect level, order or nesting; the UI shows them as a flair.

The schematic shape is the familiar one: indented replies you can collapse, with a merge badge on
the reply that has several parents, and backlink flairs for the associative edges.

## 2. What the database refuses (not the renderer, not the prompt)

In `0006_thread_dag.sql`, as triggers:

1. **append-only** — an edge is never updated or deleted.
2. **same thread** — both endpoints must belong to the same `thread_id`. A cross-thread edge is a
   reference the UI cannot resolve, so it cannot exist.
3. **two levels** — a message whose id appears as a causal *child* may not appear as a causal
   *parent*. Depth 2 is the cap, enforced at insert.
4. **one family per child** — a message's causal edges are all `reply` or all `merge`, never both.
5. **`reply` is one parent** — a second `reply` edge to the same child is refused.

What SQLite cannot do (and the store layer does): `merge` needs **two or more** parents, and no
duplicate parent. A per-row trigger cannot see the final count inside a transaction, so those are
checked in `store::proposals::thread_reply_to` before the edges are written, and the trigger remains
the second belt for a caller that writes SQL directly.

## 3. API

```rust
// one level-1 message (unchanged): a comment on the paragraph
thread_reply(tx, msg_id, thread_id, body, author, now_ms)

// a level-2 message
thread_reply_to(tx, msg_id, thread_id, body, author, now_ms, parents, "reply" | "merge")

// an associative edge (store only; no command yet — see §6)
thread_link(tx, child_msg_id, parent_msg_id, "contradicts" | "echoes" | "tag", now_ms)
```

The `thread_reply` **command** gains two optional arguments, `parents: string[]` and
`kind: "reply" | "merge"`, so no new command and no new ACL surface is introduced:

- `parents` absent or empty → a level-1 message, exactly as slice A had it;
- one parent + `reply` → a reply to that message;
- two or more parents + `merge` → one reply synthesised from them.

`threads_list` returns `edges` beside `messages`, so the webview builds the tree from rows it
already reads; there is no second query and no second connection.

## 4. The view-model (pure, TypeScript)

`src/core/proposals/thread.ts`:

```ts
buildThreadTree(messages, edges) -> { roots: ThreadNode[], orphans: MessageDto[] }
ThreadNode = { msg, replies: ThreadNode[], mergedFrom: MessageDto[], links: LinkEdge[] }
```

- a message with no causal parent is a root, in creation order (as slice A listed them);
- a message with causal parents hangs under the **first** parent (they are all level 1 by §2.3),
  with every parent listed in `mergedFrom`;
- edges naming a message the thread does not have are dropped, and an edge whose parent is not
  itself a root is dropped — the builder trusts stored rows but never renders an impossible shape;
- a message no root reaches is reported as an orphan rather than hidden. It cannot happen under the
  triggers; if it ever does, the margin should say so instead of losing a comment.

No cycle walk is needed: a cycle requires depth 2, which §2.3 refuses. The builder still visits each
message at most once, so a hand-written database cannot hang the renderer.

## 5. The UI

- level-1 messages as a list; each has a `[-]` collapse control and its replies indented one level;
- a merge reply shows a pill: `merged from 3 replies`, and the parents' first line on hover;
- associative edges show as quiet flairs on the reply's header (`contradicts`, `echoes`, `tag`);
- "Reply" on a message opens the reply box **for that message**; the thread's own reply box still
  writes a level-1 message. Both use the same handler;
- the margin is still read-only in replay, and no control here touches the document.

## 6. Deliberately not in this slice

- **No `thread_link` command.** Section 2's associative kinds exist in the schema and in the store
  layer, with tests, but nothing in the UI can create one yet. Adding a command means new ACL files
  and a settings-free entry point; it earns that when a feature needs it (a "contradicts this"
  action, or the agent citing a message). Until then the repertoire is reply and merge.
- **No editing or deleting messages.** Same as slice A: a comment is a row that stays.
- **No agent-authored edges.** The AI may not write threads at all in this slice; when the agent
  lane answers in a thread, the edge rules above apply to it unchanged.
- **No cross-thread links.** A comment on paragraph 3 cannot reply to a comment on paragraph 9. If
  that is ever wanted it is a new edge scope with its own anchor problem, not a flag.

## 7. Exit criteria when this slice is built

- `store::proposals::*`: reply nests and lists its edge; merge takes two parents and is one message;
  a reply to a reply is refused (`ThreadDepth`); mixed causal kinds are refused (`ThreadKindMismatch`);
  a cross-thread edge is refused (`ThreadCrossed`); a merge with one parent is refused; a duplicate
  parent is refused; edges are append-only (UPDATE and DELETE both abort); an associative link
  creates no nesting; `threads_list` returns every edge of the thread.
- `core/proposals/thread.test.ts`: roots in creation order; a merge lists all parents and appears
  once; an edge to an unknown message is dropped; a non-root parent is dropped; an unreachable
  message is reported as an orphan, not hidden; a hand-made cycle terminates.
- `app/margin.test.ts`: a thread with replies renders one indent level, the merge pill names its
  parent count, collapsing a level-1 message hides only its own replies, and Reply on a message
  sends that message's id as `parents`.
