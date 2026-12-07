-- 0010_tool_calls: one row per card the MCP surface accepted, keyed by the caller's idempotency key.
--
-- A model (or a retrying transport) can send the same card twice: the same evidence, the same paragraph, the same
-- proposed text. Without a key, the second one is a second row — two cards the author must dismiss separately, and a
-- budget spent twice. `idempotency_key` is the caller's promise that this is the same request; the row is the store's
-- answer (`docs/HERMES_BRIDGE.md` §3, refusal `duplicate`).
--
-- The key is scoped to the document, not global: two documents may legitimately use the same recipe-and-burst key (the
-- plan's key is `sha256(doc_id|node_id|recipe|tx_last)` — scoping again is harmless and makes a cross-document collision
-- impossible).
--
-- `result_id` is what the first call produced (a `proposal_id` or a `msg_id`), so a duplicate answers with the same id
-- rather than a refusal the caller has to interpret. Nothing here is updated or deleted: a key is spent once.
CREATE TABLE tool_calls (
  doc_id          TEXT NOT NULL REFERENCES docs(doc_id),
  idempotency_key TEXT NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 200),
  result_id       TEXT NOT NULL CHECK (length(result_id) > 0),
  created_ms      INTEGER NOT NULL,
  PRIMARY KEY (doc_id, idempotency_key)
) STRICT;

CREATE TRIGGER tool_calls_no_update BEFORE UPDATE ON tool_calls BEGIN
  SELECT RAISE(ABORT, 'tool_calls is append-only');
END;
CREATE TRIGGER tool_calls_no_delete BEFORE DELETE ON tool_calls BEGIN
  SELECT RAISE(ABORT, 'tool_calls is append-only');
END;
