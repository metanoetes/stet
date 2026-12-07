-- 0006_thread_dag: the margin's threads become a two-level DAG (docs/thread-dag.md).
--
-- Slice A's threads were a flat list: a thread and its messages, in creation order. What was missing is
-- *descent*: which comment answers which, and which reply was synthesised from two of them. That is an edge,
-- and an edge is the only thing this migration adds.
--
-- Level 0 is the thread (it keeps its paragraph anchor). Level 1 is a top-level comment: a message with no
-- causal edge. Level 2 is a reply: a message with `reply` (one parent) or `merge` (two or more) edges. Nothing
-- may sit below level 2 — a capped depth means the renderer is one indent and there is no collapse-in-collapse.
--
-- The associative kinds (`contradicts`, `echoes`, `tag`) are links, not descent: they never change level,
-- order, or nesting. No command writes them yet (docs/thread-dag.md §6); the schema holds them so adding one
-- later is not a second migration.
--
-- What SQLite cannot check is checked in `store::proposals::thread_reply_to` before the edges are written:
-- a merge needs TWO OR MORE parents and no parent is named twice. A per-row trigger cannot see a final count
-- inside a transaction, so those two stay application rules with the triggers below as the second belt.
CREATE TABLE thread_edges (
  child_msg_id  TEXT NOT NULL REFERENCES thread_messages(msg_id),
  parent_msg_id TEXT NOT NULL REFERENCES thread_messages(msg_id),
  kind          TEXT NOT NULL CHECK (kind IN ('reply','merge','contradicts','echoes','tag')),
  created_ms    INTEGER NOT NULL,
  PRIMARY KEY (child_msg_id, parent_msg_id, kind),
  CHECK (child_msg_id <> parent_msg_id)
) STRICT;

CREATE INDEX thread_edges_parent ON thread_edges(parent_msg_id, kind);
CREATE INDEX thread_edges_child  ON thread_edges(child_msg_id, kind);

-- An edge is a fact about what was written. It is never rewritten.
CREATE TRIGGER thread_edges_no_update BEFORE UPDATE ON thread_edges BEGIN
  SELECT RAISE(ABORT, 'thread_edges is append-only');
END;
CREATE TRIGGER thread_edges_no_delete BEFORE DELETE ON thread_edges BEGIN
  SELECT RAISE(ABORT, 'thread_edges is append-only');
END;

-- §2.2 both endpoints in one thread. A cross-thread edge is a reference the margin cannot resolve.
CREATE TRIGGER thread_edges_same_thread BEFORE INSERT ON thread_edges
BEGIN
  SELECT RAISE(ABORT, 'thread_edges: both messages must be in the same thread')
  WHERE (SELECT thread_id FROM thread_messages WHERE msg_id = NEW.child_msg_id)
     IS NOT (SELECT thread_id FROM thread_messages WHERE msg_id = NEW.parent_msg_id);
END;

-- §2.3 two levels. A message that already has a causal parent may not become a causal parent itself, and a
-- message's causal edges must be one family: a reply is not also a merge. (ON CONFLICT would bypass a BEFORE
-- trigger's intent, so the primary key makes a duplicate edge an error rather than a silent no-op.)
CREATE TRIGGER thread_edges_two_levels BEFORE INSERT ON thread_edges
WHEN NEW.kind IN ('reply','merge')
BEGIN
  SELECT RAISE(ABORT, 'thread_edges: a reply may not answer a reply (two levels)')
  WHERE EXISTS (
    SELECT 1 FROM thread_edges e
     WHERE e.child_msg_id = NEW.parent_msg_id AND e.kind IN ('reply','merge')
  );
  SELECT RAISE(ABORT, 'thread_edges: one message is a reply or a merge, never both')
  WHERE EXISTS (
    SELECT 1 FROM thread_edges e
     WHERE e.child_msg_id = NEW.child_msg_id AND e.kind IN ('reply','merge') AND e.kind <> NEW.kind
  );
END;

-- §2.5 a reply has exactly one parent.
CREATE TRIGGER thread_edges_reply_is_one BEFORE INSERT ON thread_edges
WHEN NEW.kind = 'reply'
BEGIN
  SELECT RAISE(ABORT, 'thread_edges: a reply has exactly one parent')
  WHERE EXISTS (SELECT 1 FROM thread_edges e WHERE e.child_msg_id = NEW.child_msg_id AND e.kind = 'reply');
END;
