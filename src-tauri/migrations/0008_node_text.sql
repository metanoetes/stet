-- 0008_node_text: the paragraphs' text, projected into the database (D1, `docs/HERMES_BRIDGE.md` §6).
--
-- Rust cannot read the document: `am_changes` are opaque bytes, `am_change_deps` are hashes, and `nodes` has no text
-- column. The MCP tools need the text a paragraph holds — an agent cannot propose an edit to a paragraph it cannot read
-- — and until now only the webview knew it.
--
-- The projection is written by the webview **in the same transaction as the change that produced it**: `append_change`
-- carries the touched paragraphs' text and the heads the text was projected at, and the change row and those upserts
-- commit together. That is what makes a read safe: a reader that sees a `tx_id` also sees the text as of it. A second
-- writer, a later job or a background repair would all let a card be built on text the author has already changed.
--
-- `node_text_state` exists because a change need not touch text at all (an anchor-only change, a settings write). The
-- per-node rows stay valid while the document moves; this row says which frontier the projection as a whole was complete
-- at, so a reader can refuse rather than serve a half-updated projection.
--
-- Nothing here is editable or deletable by the app: an upsert is the only write, and it comes from the writer's own
-- transaction. A paragraph that is deleted keeps its last row (`nodes.end_kind` is the authority on liveness).
CREATE TABLE node_text (
  node_id    TEXT PRIMARY KEY REFERENCES nodes(node_id),
  doc_id     TEXT NOT NULL REFERENCES docs(doc_id),
  text       TEXT NOT NULL,
  -- The Automerge heads this text was projected at, as the webview saw them (JSON array of 64-hex hashes).
  heads_json TEXT NOT NULL,
  updated_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX node_text_doc ON node_text(doc_id);

CREATE TABLE node_text_state (
  doc_id     TEXT PRIMARY KEY REFERENCES docs(doc_id),
  heads_json TEXT NOT NULL,             -- the frontier the projection was last complete at
  updated_ms INTEGER NOT NULL
) STRICT;
