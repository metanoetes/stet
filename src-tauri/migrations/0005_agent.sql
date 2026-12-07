-- 0005_agent: Phase 4 slice B. What the margin agent needs and no existing column can hold.
--
-- Slice A recorded why it needed nothing (`docs/PHASE4-NOTES.md` §A): a proposal was always an edit the author asked
-- for. An Active-mode card is neither: it is initiated by the app, it can be a comment with no text to apply, and it
-- must name the friction that fired it. Three facts have nowhere to live, and one log is missing:
--
--  * `kind`          'edit' (an inline-edit proposal: Accept / Modify / Dismiss) or 'comment' (Dismiss only). For a
--                    comment, `proposed_text` carries the comment body and `before_text` the paragraph it is about;
--                    Rust refuses Accept / Modify on it, so a comment can never reach the document.
--  * `trigger_json`  NULL = the author asked for it (slice A). Otherwise {recipe, node_id, burst_id | lineage_id,
--                    origin: 'active' | 'whole_work'}: the card names its trigger, and cooldowns are *derived* from
--                    these rows, so a reload cannot reset them.
--  * `rationale`, `evidence_json`  the validated card's one-line why and the ids it cites.
--  * `agent_turns`   one row per model turn the runner took (or refused to take twice): a card, a NO_OP (with the
--                    model's reason), or a failure (with the validator's). It is also the dedup key: a trigger that
--                    was already answered is never asked about again, so a NO_OP is not re-bought every tick.
--
-- Nothing is rebuilt: four ALTER ... ADD COLUMN (proved possible in 0004) and one new table. `agent_turns` is
-- append-only by trigger, like the other logs.
ALTER TABLE proposals ADD COLUMN kind TEXT NOT NULL DEFAULT 'edit' CHECK (kind IN ('edit','comment'));
ALTER TABLE proposals ADD COLUMN trigger_json TEXT;
ALTER TABLE proposals ADD COLUMN rationale TEXT;
ALTER TABLE proposals ADD COLUMN evidence_json TEXT;

CREATE TABLE agent_turns (
  turn_id     INTEGER PRIMARY KEY,
  doc_id      TEXT NOT NULL REFERENCES docs(doc_id),
  node_id     TEXT NOT NULL REFERENCES nodes(node_id),
  recipe      TEXT NOT NULL CHECK (recipe IN ('undo_fork','cut_check','voice_drift','loop_breaker','stall_bridge')),
  trigger_key TEXT NOT NULL CHECK (length(trigger_key) > 0),   -- 'burst:12' | 'lineage:lin_…'
  origin      TEXT NOT NULL CHECK (origin IN ('active','whole_work')),
  state       TEXT NOT NULL CHECK (state IN ('card','no_op','failed')),
  reason      TEXT NOT NULL DEFAULT '',                         -- the NO_OP reason, or why the validator refused
  proposal_id TEXT REFERENCES proposals(proposal_id),
  attempts    INTEGER NOT NULL CHECK (attempts BETWEEN 1 AND 2),
  created_ms  INTEGER NOT NULL,
  CHECK ((state = 'card') = (proposal_id IS NOT NULL)),
  UNIQUE (doc_id, node_id, recipe, trigger_key)
) STRICT;
CREATE INDEX agent_turns_doc ON agent_turns(doc_id, created_ms);
CREATE TRIGGER agent_turns_no_update BEFORE UPDATE ON agent_turns BEGIN SELECT RAISE(ABORT,'agent_turns is append-only'); END;
CREATE TRIGGER agent_turns_no_delete BEFORE DELETE ON agent_turns BEGIN SELECT RAISE(ABORT,'agent_turns is append-only'); END;
