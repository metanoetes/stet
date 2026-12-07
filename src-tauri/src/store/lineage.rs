//! Layer 3 persistence: the `l3_jobs` queue and the `l3_lineage` rows (`0001_init.sql`).
//!
//! Plain SQL over a `Connection` / `Transaction`, like `store::bursts`. The worker (`workers::l3`) reads over a
//! `query_only` reader and writes through the `WriteQueue`, one short transaction per state change, so no
//! transaction is ever open while a model is being called.
//!
//! Job state machine (the table's `CHECK` allows only these four states, and this slice adds no migration):
//!
//! ```text
//!   (enqueue) -> queued -> running -> done
//!                  ^          |-----> failed   (retry-eligible while attempts < max, then permanent)
//!                  |          '-----> queued   (the provider was unreachable: no attempt is charged)
//!                  '-- recover_interrupted (a `running` row left behind by a crash)
//! ```
//!
//! `attempts` counts model attempts that were the JOB's fault (a timeout, a malformed reply). An unreachable or
//! rejecting provider is not the job's fault, so it re-queues without charging one.
//!
//! `taste_scope = 'excluded'` (Phase 3 ruling) is honoured wherever a job could start: at enqueue (no row at all),
//! at selection, and again per job just before the model call. The column lands in B2's migration; until then every
//! gate below is a no-op, decided by looking at the schema rather than assuming it.

use rusqlite::{params, Connection, Transaction};

use super::bursts::query_bursts;
use super::{Result, StoreError};
use crate::core::burst::{Burst, CloseReason, OpType};
use crate::core::lineage::{EditEvidence, LineageNode};

/// Longest `last_error` stored, in characters. Parse errors quote model output, which is unbounded.
pub const MAX_ERROR_CHARS: usize = 2_000;

/// `docs.taste_scope`, once B2's migration has added it.
pub fn docs_have_taste_scope(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('docs') WHERE name = 'taste_scope')", [], |r| r.get(0))?)
}

/// The SQL that keeps excluded documents out of `doc_col`'s query. Empty until the column exists. The value is
/// compared literally, so a NULL (not yet backfilled) or any other scope is NOT excluded.
fn not_excluded(has_scope: bool, doc_col: &str) -> String {
    if has_scope {
        format!(" AND NOT EXISTS (SELECT 1 FROM docs d WHERE d.doc_id = {doc_col} AND d.taste_scope = 'excluded')")
    } else {
        String::new()
    }
}

/// Is this document excluded from the taste profile (and so from extraction)? False before the column exists.
/// Does `doc_id` get no model work? Two independent reasons, and either one is enough: the profile's scope is
/// `excluded` (Phase 3 ruling), or the document is **vault-only** (0007) — the author's promise that nothing in it
/// leaves the app. A queued `l3_jobs` row is left in place rather than deleted, so flipping the flag back off resumes
/// the work instead of losing it.
pub fn doc_is_excluded(conn: &Connection, doc_id: &str) -> Result<bool> {
    if docs_have_taste_scope(conn)?
        && conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM docs WHERE doc_id = ?1 AND taste_scope = 'excluded')",
            [doc_id],
            |r| r.get(0),
        )?
    {
        return Ok(true);
    }
    Ok(super::policy::vault_only(conn, doc_id)?)
}

// ------------------------------------------------------------------------------------------------
// enqueue

/// Is there a closed burst with no job yet (in a document that may be extracted)? A read, so an idle pass costs
/// no write and does not advance `commit_seq`.
pub fn has_unjobbed_bursts(conn: &Connection) -> Result<bool> {
    let excl = not_excluded(docs_have_taste_scope(conn)?, "b.doc_id");
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM l2_bursts b WHERE NOT EXISTS (
             SELECT 1 FROM l3_jobs j WHERE j.doc_id = b.doc_id AND j.tx_first = b.tx_first AND j.tx_last = b.tx_last){excl})"
    );
    Ok(conn.query_row(&sql, [], |r| r.get(0))?)
}

/// Create a `queued` job for up to `limit` bursts that have none, high-friction first and then oldest first.
///
/// Idempotent by construction (`NOT EXISTS` on the job's `(doc_id, tx_first, tx_last)` range, which is also how
/// `l3_jobs` deliberately refers to a burst: no foreign key, so it survives an `l2_bursts` rebuild). The exclusion
/// gate is re-evaluated INSIDE this transaction, so a document excluded a moment ago never gets a row.
pub fn enqueue_missing_jobs(tx: &Transaction<'_>, limit: usize) -> Result<usize> {
    let excl = not_excluded(docs_have_taste_scope(tx)?, "b.doc_id");
    let sql = format!(
        "INSERT INTO l3_jobs (doc_id, tx_first, tx_last, state, attempts)
         SELECT b.doc_id, b.tx_first, b.tx_last, 'queued', 0 FROM l2_bursts b
         WHERE NOT EXISTS (SELECT 1 FROM l3_jobs j
                           WHERE j.doc_id = b.doc_id AND j.tx_first = b.tx_first AND j.tx_last = b.tx_last){excl}
         ORDER BY b.high_friction DESC, b.tx_first ASC, b.burst_id ASC
         LIMIT ?1"
    );
    Ok(tx.execute(&sql, [limit as i64])?)
}

// ------------------------------------------------------------------------------------------------
// selection

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRow {
    pub job_id: i64,
    pub doc_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub state: String,
    pub attempts: i64,
}

fn job_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow { job_id: r.get(0)?, doc_id: r.get(1)?, tx_first: r.get(2)?, tx_last: r.get(3)?, state: r.get(4)?, attempts: r.get(5)? })
}

const JOB_COLUMNS: &str = "j.job_id, j.doc_id, j.tx_first, j.tx_last, j.state, j.attempts";

/// Up to `limit` jobs that may run now: every `queued` job, then `failed` ones with fewer than `max_attempts`
/// attempts. Within `queued`, high-friction bursts first (joined from `l2_bursts` by range start), then `tx_first`.
/// Jobs for excluded documents are not returned.
pub fn runnable_jobs(conn: &Connection, max_attempts: u32, limit: usize) -> Result<Vec<JobRow>> {
    let excl = not_excluded(docs_have_taste_scope(conn)?, "j.doc_id");
    let sql = format!(
        "SELECT {JOB_COLUMNS}
         FROM l3_jobs j LEFT JOIN l2_bursts b ON b.doc_id = j.doc_id AND b.tx_first = j.tx_first
         WHERE (j.state = 'queued' OR (j.state = 'failed' AND j.attempts < ?1)){excl}
         ORDER BY (j.state = 'queued') DESC, COALESCE(b.high_friction, 0) DESC, j.tx_first ASC, j.job_id ASC
         LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![max_attempts as i64, limit as i64], job_from_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn load_job(conn: &Connection, job_id: i64) -> Result<Option<(JobRow, Option<String>)>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            &format!("SELECT {JOB_COLUMNS}, j.last_error FROM l3_jobs j WHERE j.job_id = ?1"),
            [job_id],
            |r| Ok((job_from_row(r)?, r.get::<_, Option<String>>(6)?)),
        )
        .optional()?)
}

/// The closed burst a job refers to, rebuilt as the pure `Burst`. `None` if `l2_bursts` no longer has that range.
pub fn load_burst(conn: &Connection, job: &JobRow) -> Result<Option<Burst>> {
    let stored = query_bursts(conn, &job.doc_id, Some(job.tx_first), Some(job.tx_first))?;
    let Some(s) = stored.into_iter().find(|b| b.tx_first == job.tx_first && b.tx_last == job.tx_last) else {
        return Ok(None);
    };
    let close_reason = CloseReason::from_sql(&s.close_reason)
        .ok_or_else(|| StoreError::Integrity(format!("unknown l2_bursts.close_reason {:?} at tx_first={}", s.close_reason, s.tx_first)))?;
    Ok(Some(Burst {
        node_id: s.node_id,
        tx_first: s.tx_first,
        tx_last: s.tx_last,
        t_start_ms: s.t_start_ms,
        t_end_ms: s.t_end_ms,
        close_reason,
        chars_ins: s.chars_ins,
        chars_del: s.chars_del,
        del_ins_ratio: s.del_ins_ratio,
        rewrite_count: s.rewrite_count,
        stall_ms: s.stall_ms,
        high_friction: s.high_friction,
        config_json: s.config_json,
    }))
}

/// The Layer 1 text behind a burst: every `change` / `proposal_resolved` row in its range, in order. `focus` rows
/// carry no text and are left out.
pub fn load_edit_evidence(conn: &Connection, job: &JobRow) -> Result<Vec<EditEvidence>> {
    let mut stmt = conn.prepare(
        "SELECT tx_id, node_id, op_type, t_ms, inserted, deleted
         FROM l1_events
         WHERE doc_id = ?1 AND tx_id BETWEEN ?2 AND ?3 AND kind IN ('change', 'proposal_resolved')
         ORDER BY tx_id ASC",
    )?;
    let rows = stmt.query_map(params![job.doc_id, job.tx_first, job.tx_last], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (tx_id, node_id, op_raw, t_ms, inserted, deleted) = row?;
        let op_type = OpType::from_sql(&op_raw)
            .ok_or_else(|| StoreError::Integrity(format!("unknown l1_events.op_type {op_raw:?} at tx_id={tx_id}")))?;
        out.push(EditEvidence { tx_id, node_id, op_type, t_ms, inserted, deleted });
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// state transitions (each is one short write transaction on the queue)

fn bound_error(e: &str) -> String {
    e.chars().take(MAX_ERROR_CHARS).collect()
}

fn expect_one(n: usize, what: &str, job_id: i64) -> Result<()> {
    if n == 1 {
        Ok(())
    } else {
        Err(StoreError::Integrity(format!("l3_jobs {what} touched {n} rows for job {job_id}")))
    }
}

/// `queued`/`failed` -> `running`. Refuses (Integrity) a job in any other state, so a job can never be run twice at once.
pub fn mark_running(tx: &Transaction<'_>, job_id: i64) -> Result<()> {
    let n = tx.execute("UPDATE l3_jobs SET state = 'running' WHERE job_id = ?1 AND state IN ('queued', 'failed')", [job_id])?;
    expect_one(n, "mark_running", job_id)
}

/// `running` -> `done`, and the lineage rows, in ONE transaction: a job is `done` exactly when its rows exist.
///
/// `lineage_id` is minted here (`lin_<tx_first>_<tx_last>_<n>` of the JOB's range), not taken from the model:
/// `l3_lineage.lineage_id` is a global primary key and a model reuses `lin_1` in every reply. `note`, when the reply
/// was partly refused, is kept in `last_error` so a done job with dropped nodes says so.
pub fn finish_done(
    tx: &Transaction<'_>,
    job: &JobRow,
    nodes: &[LineageNode],
    model_id: &str,
    now_ms: i64,
    note: Option<&str>,
) -> Result<usize> {
    let n = tx.execute(
        "UPDATE l3_jobs SET state = 'done', attempts = attempts + 1, last_error = ?2 WHERE job_id = ?1 AND state = 'running'",
        params![job.job_id, note.map(bound_error)],
    )?;
    expect_one(n, "finish_done", job.job_id)?;
    for (i, node) in nodes.iter().enumerate() {
        tx.execute(
            "INSERT INTO l3_lineage (lineage_id, doc_id, node_id, tx_first, tx_last, classification,
                                     before_state, after_state, inferred_intent, ai_involvement, model_id, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                format!("lin_{}_{}_{}", job.tx_first, job.tx_last, i + 1),
                job.doc_id,
                node.node_id,
                node.tx_range.0,
                node.tx_range.1,
                node.classification.as_str(),
                node.before_state,
                node.after_state,
                node.inferred_intent,
                node.ai_involvement.as_str(),
                model_id,
                now_ms,
            ],
        )?;
    }
    Ok(nodes.len())
}

/// `running` -> `failed`, charging one attempt, with the real error. Retry-eligible while `attempts < max`.
pub fn finish_failed(tx: &Transaction<'_>, job_id: i64, error: &str) -> Result<()> {
    let n = tx.execute(
        "UPDATE l3_jobs SET state = 'failed', attempts = attempts + 1, last_error = ?2 WHERE job_id = ?1 AND state = 'running'",
        params![job_id, bound_error(error)],
    )?;
    expect_one(n, "finish_failed", job_id)
}

/// `running` -> `queued` without charging an attempt: the provider, not the job, was the problem.
pub fn requeue_unattempted(tx: &Transaction<'_>, job_id: i64, error: &str) -> Result<()> {
    let n = tx.execute(
        "UPDATE l3_jobs SET state = 'queued', last_error = ?2 WHERE job_id = ?1 AND state = 'running'",
        params![job_id, bound_error(error)],
    )?;
    expect_one(n, "requeue_unattempted", job_id)
}

/// Is any job still marked `running`? Only a crash can leave one (there is a single worker).
pub fn has_running_jobs(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row("SELECT EXISTS(SELECT 1 FROM l3_jobs WHERE state = 'running')", [], |r| r.get(0))?)
}

pub const INTERRUPTED: &str = "interrupted while running (the app closed or crashed mid-extraction)";

/// Run at worker start: every `running` row is a job whose worker died. The interrupted attempt is charged (so a job
/// that crashes the app every time cannot loop forever) and the job is `queued` again, or `failed` at the limit.
pub fn recover_interrupted(tx: &Transaction<'_>, max_attempts: u32) -> Result<usize> {
    Ok(tx.execute(
        "UPDATE l3_jobs SET attempts = attempts + 1,
                            state = CASE WHEN attempts + 1 >= ?1 THEN 'failed' ELSE 'queued' END,
                            last_error = ?2
         WHERE state = 'running'",
        params![max_attempts as i64, INTERRUPTED],
    )?)
}

// ------------------------------------------------------------------------------------------------
// reading lineage back (Ghost View, taste synthesis)

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLineage {
    pub lineage_id: String,
    pub node_id: String,
    pub tx_first: i64,
    pub tx_last: i64,
    pub classification: String,
    pub before_state: String,
    pub after_state: String,
    pub inferred_intent: String,
    pub ai_involvement: String,
    pub model_id: String,
    pub created_ms: i64,
}

/// The Ghost View query: every lineage row for `node_id` AND for the paragraphs it came from, oldest first.
///
/// The recursive set is the node itself, then each `parent_id` upward (a split child inherits its parent's
/// history), and every node whose `merged_into` is already in the set (a merged paragraph's history flows into the
/// survivor). `UNION` (not `UNION ALL`) de-duplicates, so a cycle in bad data terminates.
pub const GHOST_VIEW_SQL: &str = "
WITH RECURSIVE ancestry(node_id) AS (
    SELECT ?2
  UNION
    SELECT n.parent_id FROM nodes n JOIN ancestry a ON n.node_id = a.node_id WHERE n.parent_id IS NOT NULL
  UNION
    SELECT n.node_id FROM nodes n JOIN ancestry a ON n.merged_into = a.node_id
)
SELECT l.lineage_id, l.node_id, l.tx_first, l.tx_last, l.classification, l.before_state, l.after_state,
       l.inferred_intent, l.ai_involvement, l.model_id, l.created_ms
FROM l3_lineage l
WHERE l.doc_id = ?1 AND l.node_id IN (SELECT node_id FROM ancestry)
ORDER BY l.tx_last ASC, l.tx_first ASC, l.lineage_id ASC";

pub fn lineage_for_node(conn: &Connection, doc_id: &str, node_id: &str) -> Result<Vec<StoredLineage>> {
    let mut stmt = conn.prepare(GHOST_VIEW_SQL)?;
    let rows = stmt.query_map(params![doc_id, node_id], |r| {
        Ok(StoredLineage {
            lineage_id: r.get(0)?,
            node_id: r.get(1)?,
            tx_first: r.get(2)?,
            tx_last: r.get(3)?,
            classification: r.get(4)?,
            before_state: r.get(5)?,
            after_state: r.get(6)?,
            inferred_intent: r.get(7)?,
            ai_involvement: r.get(8)?,
            model_id: r.get(9)?,
            created_ms: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}
