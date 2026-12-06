-- 0002_commit_seq: the write queue's commit counter, made durable (S5).
--
-- `DurableAck.commit_seq` used to restart at 1 on every launch. It is now bumped INSIDE each write
-- transaction (same fsync, no extra I/O round trip) and read back after COMMIT, so the number in an ack
-- is "this was the Nth commit this database has ever made" and keeps counting across relaunches.
-- A rolled-back job rolls the bump back with it, so the sequence has no gaps.
CREATE TABLE store_meta (
  k TEXT PRIMARY KEY,
  v INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
INSERT INTO store_meta (k, v) VALUES ('commit_seq', 0);
