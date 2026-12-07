//! The margin's persistence (Phase 4 slice A): `proposals`, `threads`, `thread_messages` (all of `0001_init.sql`;
//! **no migration** — what recompute needs lives in existing columns, see below).
//!
//! Private, local, never in the CRDT. Pure SQL over a `Connection` / `Transaction`, like `store::taste`.
//!
//! ## What is enforced here, and what cannot be
//!
//! Rust never parses Automerge, so it cannot see the document's current heads or a paragraph's text. What it *can*
//! verify, from rows the webview already persisted, is checked in the writer's own transaction ([`resolve`]):
//!
//! * the change an Accept/Modify names exists in `am_changes` for this document;
//! * its `author` is the **human** key (so an agent-authored write cannot be recorded as an acceptance);
//! * its dependencies (`am_change_deps`) equal the proposal's `base_heads` — i.e. it was built on exactly the text
//!   the proposal was computed against, so a stale apply that slipped past the webview is refused, not recorded;
//! * the webview's attested `observed_node_text` equals `before_text` (the second staleness condition; this one is
//!   an attestation, because only the webview can read the paragraph).
//!
//! The webview does the *real* check-then-apply inside one Automerge change callback; this is the second belt.
//!
//! ## No migration
//!
//! * the author's ask (needed to *recompute*) is the first message of the proposal's `thread_id` thread — a proposal
//!   requested from the margin is a comment that got an answer;
//! * "this stale row was recomputed" is derived: a later proposal on the same thread (or, with no thread, the same
//!   node) supersedes it ([`list`] fills `superseded_by`).
//!
//! Nothing here deletes. A resolved or stale proposal stays a row.

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::Serialize;

use super::events::{append, NewEvent};
use super::wire::hex_encode;
use super::Result;
use crate::core::proposals::{
    check_applied_change, l1_payload, normalise_heads, staleness, validate_new, validate_paragraph_text, validate_resolution,
    AppliedChange, ProposalError, Resolution, Staleness, MAX_MESSAGE_CHARS,
};
use crate::core::recipes::{CardKind, Evidence, Trigger};

// ---------------------------------------------------------------------------------------------------------------------
// proposals

/// What a proposal is right now. `Stale` is computed from the caller's observation of the document; it is never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalState {
    Pending,
    Stale(Staleness),
    Accepted,
    Modified,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalOut {
    pub proposal_id: String,
    pub thread_id: Option<String>,
    pub doc_id: String,
    pub node_id: String,
    pub agent_pubkey: String,
    pub base_heads: Vec<String>,
    pub before_text: String,
    pub proposed_text: String,
    pub created_ms: i64,
    pub resolution: Option<String>,
    pub resolved_ms: Option<i64>,
    pub final_text: Option<String>,
    pub accepted_change_hash: Option<String>,
    pub resolved_tx: Option<i64>,
    /// The later proposal that replaced this one (a recompute), if any. Derived, never stored.
    pub superseded_by: Option<String>,
    /// `edit` (Accept / Modify / Dismiss) or `comment` (Dismiss only: `proposed_text` is its body, `before_text` the
    /// paragraph it is about). 0005.
    pub kind: String,
    /// What fired the margin agent to write this; `None` = the author asked for it (slice A). 0005.
    pub trigger: Option<Trigger>,
    pub rationale: Option<String>,
    pub evidence: Option<Evidence>,
}

/// The state of `p` given what the caller sees of the document now. A resolved proposal is never stale.
pub fn state_of(p: &ProposalOut, current_heads: &[String], node_text: Option<&str>) -> ProposalState {
    match p.resolution.as_deref().and_then(Resolution::from_sql) {
        Some(Resolution::Accepted) => ProposalState::Accepted,
        Some(Resolution::Modified) => ProposalState::Modified,
        Some(Resolution::Dismissed) => ProposalState::Dismissed,
        None => match staleness(&p.base_heads, &p.before_text, current_heads, node_text) {
            Some(why) => ProposalState::Stale(why),
            None => ProposalState::Pending,
        },
    }
}

pub struct NewProposal {
    pub proposal_id: String,
    pub thread_id: Option<String>,
    pub doc_id: String,
    pub node_id: String,
    pub agent_pubkey: [u8; 32],
    pub base_heads: Vec<String>,
    pub before_text: String,
    pub proposed_text: String,
    pub created_ms: i64,
}

fn valid_heads(heads: &[String]) -> bool {
    !heads.is_empty() && heads.iter().all(|h| h.len() == 64 && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
}

/// Insert a pending proposal. This is the ONE way a proposal comes to exist (the model-backed `workers::propose` and
/// 4B's tool call both end here). Refuses a node of another document, a thread of another document, empty or
/// malformed heads, a multi-paragraph or identical text. Never touches the document: nothing here can.
pub fn insert(tx: &Transaction<'_>, p: &NewProposal) -> Result<()> {
    validate_new(&p.before_text, &p.proposed_text, "")?;
    if !valid_heads(&p.base_heads) {
        return Err(ProposalError::Invalid("base_heads must be a non-empty list of 64-hex change hashes").into());
    }
    let node_doc: Option<String> =
        tx.query_row("SELECT doc_id FROM nodes WHERE node_id = ?1", [&p.node_id], |r| r.get(0)).optional()?;
    if node_doc.as_deref() != Some(p.doc_id.as_str()) {
        return Err(ProposalError::Invalid("the node is not a paragraph of this document").into());
    }
    if let Some(t) = &p.thread_id {
        let thread_doc: Option<String> =
            tx.query_row("SELECT doc_id FROM threads WHERE thread_id = ?1", [t], |r| r.get(0)).optional()?;
        if thread_doc.as_deref() != Some(p.doc_id.as_str()) {
            return Err(ProposalError::Invalid("the thread is not a thread of this document").into());
        }
    }
    let heads_json = serde_json::to_string(&normalise_heads(&p.base_heads)).expect("heads serialise");
    tx.execute(
        "INSERT INTO proposals (proposal_id, thread_id, doc_id, node_id, agent_pubkey, base_heads, before_text,
                                proposed_text, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            p.proposal_id,
            p.thread_id,
            p.doc_id,
            p.node_id,
            &p.agent_pubkey[..],
            heads_json,
            p.before_text,
            p.proposed_text,
            p.created_ms
        ],
    )?;
    Ok(())
}

/// What an agent-initiated card is, ready to store (`workers::agent` builds it from a *validated* `core::recipes::Card`).
pub struct NewCard {
    pub proposal_id: String,
    pub doc_id: String,
    pub node_id: String,
    pub agent_pubkey: [u8; 32],
    pub base_heads: Vec<String>,
    /// The paragraph as the agent read it.
    pub before_text: String,
    pub kind: CardKind,
    /// `Comment`: the comment's body. `InlineEdit`: the replacement paragraph (`diff.to`).
    pub text: String,
    pub rationale: String,
    pub evidence: Evidence,
    pub trigger: Trigger,
    pub created_ms: i64,
}

/// Insert an agent-initiated card: a proposal row whose `kind`, `trigger_json`, `rationale` and `evidence_json` are set.
/// Same refusals as [`insert`] (node and heads), plus: the card's trigger must name the node it is anchored to, a
/// comment's body must be one non-empty paragraph, and an edit must really change the paragraph. Never touches the
/// document.
pub fn insert_card(tx: &Transaction<'_>, c: &NewCard) -> Result<()> {
    if c.trigger.node_id != c.node_id {
        return Err(ProposalError::Invalid("the card is not anchored to the paragraph its trigger named").into());
    }
    if c.rationale.trim().is_empty() {
        return Err(ProposalError::Invalid("a card needs a one-line rationale").into());
    }
    match c.kind {
        CardKind::InlineEdit => validate_new(&c.before_text, &c.text, "")?,
        CardKind::Comment => validate_paragraph_text(&c.text)?,
    }
    if !valid_heads(&c.base_heads) {
        return Err(ProposalError::Invalid("base_heads must be a non-empty list of 64-hex change hashes").into());
    }
    let node_doc: Option<String> =
        tx.query_row("SELECT doc_id FROM nodes WHERE node_id = ?1", [&c.node_id], |r| r.get(0)).optional()?;
    if node_doc.as_deref() != Some(c.doc_id.as_str()) {
        return Err(ProposalError::Invalid("the node is not a paragraph of this document").into());
    }
    let heads_json = serde_json::to_string(&normalise_heads(&c.base_heads)).expect("heads serialise");
    tx.execute(
        "INSERT INTO proposals (proposal_id, thread_id, doc_id, node_id, agent_pubkey, base_heads, before_text,
                                proposed_text, created_ms, kind, trigger_json, rationale, evidence_json)
         VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            c.proposal_id,
            c.doc_id,
            c.node_id,
            &c.agent_pubkey[..],
            heads_json,
            c.before_text,
            c.text,
            c.created_ms,
            match c.kind {
                CardKind::Comment => "comment",
                CardKind::InlineEdit => "edit",
            },
            serde_json::to_string(&c.trigger).expect("a trigger serialises"),
            c.rationale,
            serde_json::to_string(&c.evidence).expect("evidence serialises"),
        ],
    )?;
    Ok(())
}

const PROPOSAL_COLUMNS: &str = "proposal_id, thread_id, doc_id, node_id, agent_pubkey, base_heads, before_text, proposed_text,
    created_ms, resolution, resolved_ms, final_text, accepted_change_hash, resolved_tx, kind, trigger_json, rationale,
    evidence_json";

fn json_column<T: serde::de::DeserializeOwned>(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<Option<T>> {
    let raw: Option<String> = r.get(i)?;
    raw.map(|s| {
        serde_json::from_str(&s)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, format!("column {i} is not the JSON it should be: {e}").into()))
    })
    .transpose()
}

fn row_to_out(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProposalOut> {
    let agent: Vec<u8> = r.get(4)?;
    let heads_json: String = r.get(5)?;
    let base_heads: Vec<String> = serde_json::from_str(&heads_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, format!("base_heads is not a JSON list: {e}").into())
    })?;
    let hash: Option<Vec<u8>> = r.get(12)?;
    Ok(ProposalOut {
        proposal_id: r.get(0)?,
        thread_id: r.get(1)?,
        doc_id: r.get(2)?,
        node_id: r.get(3)?,
        agent_pubkey: hex_encode(&agent),
        base_heads,
        before_text: r.get(6)?,
        proposed_text: r.get(7)?,
        created_ms: r.get(8)?,
        resolution: r.get(9)?,
        resolved_ms: r.get(10)?,
        final_text: r.get(11)?,
        accepted_change_hash: hash.map(|h| hex_encode(&h)),
        resolved_tx: r.get(13)?,
        superseded_by: None,
        kind: r.get(14)?,
        trigger: json_column(r, 15)?,
        rationale: r.get(16)?,
        evidence: json_column(r, 17)?,
    })
}

pub fn load(conn: &Connection, proposal_id: &str) -> Result<Option<ProposalOut>> {
    Ok(conn
        .query_row(&format!("SELECT {PROPOSAL_COLUMNS} FROM proposals WHERE proposal_id = ?1"), [proposal_id], row_to_out)
        .optional()?)
}

/// Every proposal of `doc_id`, oldest first, with `superseded_by` filled in. Includes resolved and stale ones: history.
pub fn list(conn: &Connection, doc_id: &str) -> Result<Vec<ProposalOut>> {
    let mut stmt =
        conn.prepare(&format!("SELECT {PROPOSAL_COLUMNS} FROM proposals WHERE doc_id = ?1 ORDER BY created_ms ASC, rowid ASC"))?;
    let mut rows = stmt.query_map([doc_id], row_to_out)?.collect::<rusqlite::Result<Vec<_>>>()?;
    for i in 0..rows.len() {
        let later = rows[i + 1..].iter().rev().find(|q| match (&rows[i].thread_id, &q.thread_id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => rows[i].node_id == q.node_id,
            _ => false,
        });
        rows[i].superseded_by = later.map(|q| q.proposal_id.clone());
    }
    Ok(rows)
}

pub struct ResolveIn<'a> {
    pub proposal_id: &'a str,
    pub resolution: Resolution,
    pub final_text: Option<&'a str>,
    /// Accept / Modify: the human's Automerge change that carries the text. Dismiss: `None`.
    pub change_hash: Option<[u8; 32]>,
    /// Accept / Modify: the paragraph's text the webview read inside the change callback, just before applying.
    pub observed_node_text: Option<&'a str>,
    pub now_ms: i64,
}

fn load_change(tx: &Transaction<'_>, hash: &[u8; 32]) -> Result<Option<AppliedChange>> {
    let row: Option<(String, Option<Vec<u8>>)> = tx
        .query_row("SELECT doc_id, author FROM am_changes WHERE hash = ?1", [&hash[..]], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((doc_id, author)) = row else { return Ok(None) };
    let mut stmt = tx.prepare("SELECT dep_hash FROM am_change_deps WHERE hash = ?1")?;
    let deps = stmt
        .query_map([&hash[..]], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .iter()
        .map(|d| hex_encode(d))
        .collect();
    Ok(Some(AppliedChange { doc_id, author: author.and_then(|a| a.try_into().ok()), deps }))
}

/// Resolve a pending proposal, atomically (the caller runs this in one writer transaction).
///
/// Order of refusals, all before anything is written: not found → already resolved → shape of the resolution →
/// (Accept/Modify) the paragraph attestation → the stored change (exists, this document's, human, built on
/// `base_heads`). On success: one `proposal_resolved` L1 row (`accept` / `modify` / `dismiss`, carrying the texts
/// Layer 3 reads), then the proposal row. A refusal rolls back; the proposal stays pending.
///
/// Dismiss writes **no** document change and needs no staleness check: it records the author turning something down.
pub fn resolve(tx: &Transaction<'_>, req: &ResolveIn<'_>, human_pubkey: &[u8; 32]) -> Result<i64> {
    let p = load(tx, req.proposal_id)?.ok_or_else(|| ProposalError::NotFound(req.proposal_id.to_owned()))?;
    if let Some(done) = p.resolution.as_deref().and_then(Resolution::from_sql) {
        return Err(ProposalError::AlreadyResolved(done.as_sql()).into());
    }
    // A comment has no replacement text. Refused here, in the writer's transaction, so no webview and no future caller
    // can route a margin comment into the document by calling Accept on it.
    if p.kind == "comment" && req.resolution.touches_document() {
        return Err(ProposalError::CommentHasNoText.into());
    }
    let final_text = validate_resolution(req.resolution, &p.proposed_text, req.final_text)?;

    let change = match (req.resolution.touches_document(), req.change_hash) {
        (true, Some(h)) => {
            if req.observed_node_text != Some(p.before_text.as_str()) {
                return Err(ProposalError::Stale(Staleness::NodeTextChanged).into());
            }
            let applied = load_change(tx, &h)?.ok_or(ProposalError::ChangeMissing)?;
            check_applied_change(&applied, &p.doc_id, human_pubkey, &p.base_heads)?;
            Some(h)
        }
        (true, None) => return Err(ProposalError::NeedsChange(req.resolution.op_type()).into()),
        (false, Some(_)) => return Err(ProposalError::DismissHasNoChange.into()),
        (false, None) => None,
    };

    let (inserted, deleted) = l1_payload(req.resolution, &p.before_text, &p.proposed_text, final_text.as_deref());
    let tx_id = append(
        tx,
        &NewEvent {
            doc_id: &p.doc_id,
            kind: "proposal_resolved",
            change_hash: None,
            ord: 0,
            t_ms: req.now_ms,
            actor_pubkey: *human_pubkey,
            node_id: &p.node_id,
            op_type: req.resolution.op_type(),
            chars_ins: 0,
            chars_del: 0,
            inserted: &inserted,
            deleted: &deleted,
        },
    )?;
    let changed = tx.execute(
        "UPDATE proposals SET resolution = ?2, resolved_ms = ?3, final_text = ?4, accepted_change_hash = ?5, resolved_tx = ?6
         WHERE proposal_id = ?1 AND resolution IS NULL",
        params![req.proposal_id, req.resolution.as_sql(), req.now_ms, final_text, change.as_ref().map(|h| &h[..]), tx_id],
    )?;
    if changed != 1 {
        return Err(ProposalError::AlreadyResolved("concurrently").into());
    }
    Ok(tx_id)
}

// ---------------------------------------------------------------------------------------------------------------------
// threads

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageOut {
    pub msg_id: String,
    pub author_pubkey: String,
    pub body: String,
    pub created_ms: i64,
}

/// One edge of the two-level DAG (`docs/thread-dag.md` §1). `reply`/`merge` are causal and make the level;
/// `contradicts`/`echoes`/`tag` are associative and never nest anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeOut {
    pub child_msg_id: String,
    pub parent_msg_id: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadOut {
    pub thread_id: String,
    pub doc_id: String,
    pub node_id: String,
    pub status: String,
    pub created_ms: i64,
    pub messages: Vec<MessageOut>,
    /// Every edge of every message in this thread, in creation order. Empty for a flat thread.
    pub edges: Vec<EdgeOut>,
}

fn check_body(body: &str) -> Result<()> {
    if body.trim().is_empty() {
        return Err(ProposalError::Invalid("a comment cannot be empty").into());
    }
    if body.chars().count() > MAX_MESSAGE_CHARS {
        return Err(ProposalError::InstructionTooLong.into());
    }
    Ok(())
}

pub struct NewThread<'a> {
    pub thread_id: &'a str,
    pub msg_id: &'a str,
    pub doc_id: &'a str,
    pub node_id: &'a str,
    pub body: &'a str,
    pub author: [u8; 32],
    pub now_ms: i64,
}

/// A thread and its first message, together. The node must be a paragraph of this document.
pub fn thread_create(tx: &Transaction<'_>, t: &NewThread<'_>) -> Result<()> {
    check_body(t.body)?;
    let node_doc: Option<String> =
        tx.query_row("SELECT doc_id FROM nodes WHERE node_id = ?1", [t.node_id], |r| r.get(0)).optional()?;
    if node_doc.as_deref() != Some(t.doc_id) {
        return Err(ProposalError::Invalid("the node is not a paragraph of this document").into());
    }
    tx.execute(
        "INSERT INTO threads (thread_id, doc_id, node_id, status, created_ms) VALUES (?1, ?2, ?3, 'open', ?4)",
        params![t.thread_id, t.doc_id, t.node_id, t.now_ms],
    )?;
    insert_message(tx, t.msg_id, t.thread_id, &t.author, t.body, t.now_ms)
}

fn insert_message(tx: &Transaction<'_>, msg_id: &str, thread_id: &str, author: &[u8; 32], body: &str, now_ms: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO thread_messages (msg_id, thread_id, author_pubkey, body, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![msg_id, thread_id, &author[..], body, now_ms],
    )?;
    Ok(())
}

fn thread_status(tx: &Transaction<'_>, thread_id: &str) -> Result<String> {
    tx.query_row("SELECT status FROM threads WHERE thread_id = ?1", [thread_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| ProposalError::NotFound(thread_id.to_owned()).into())
}

/// Reply to an **open** thread (a resolved one is reopened first, deliberately, by `thread_set_status`).
/// Level 1 of the thread DAG: a comment on the paragraph, with no causal parent.
pub fn thread_reply(tx: &Transaction<'_>, msg_id: &str, thread_id: &str, body: &str, author: &[u8; 32], now_ms: i64) -> Result<()> {
    check_body(body)?;
    if thread_status(tx, thread_id)? != "open" {
        return Err(ProposalError::Invalid("the thread is resolved; reopen it to reply").into());
    }
    insert_message(tx, msg_id, thread_id, author, body, now_ms)
}

/// The two causal families (`docs/thread-dag.md` §1). Everything else that `thread_edges` accepts is associative.
pub const CAUSAL_KINDS: [&str; 2] = ["reply", "merge"];
pub const ASSOCIATIVE_KINDS: [&str; 3] = ["contradicts", "echoes", "tag"];

fn message_thread(tx: &Transaction<'_>, msg_id: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row("SELECT thread_id FROM thread_messages WHERE msg_id = ?1", [msg_id], |r| r.get(0))
        .optional()?)
}

fn has_causal_edge(tx: &Transaction<'_>, msg_id: &str) -> Result<bool> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM thread_edges WHERE child_msg_id = ?1 AND kind IN ('reply','merge') LIMIT 1",
            [msg_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn insert_edge(tx: &Transaction<'_>, child: &str, parent: &str, kind: &str, now_ms: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO thread_edges (child_msg_id, parent_msg_id, kind, created_ms) VALUES (?1, ?2, ?3, ?4)",
        params![child, parent, kind, now_ms],
    )?;
    Ok(())
}

/// Level 2: a message that answers one (`reply`) or several (`merge`) level-1 messages. The checks run before
/// the row is written, so a refusal leaves no message behind; `0006`'s triggers are the second belt.
pub fn thread_reply_to(
    tx: &Transaction<'_>,
    msg_id: &str,
    thread_id: &str,
    body: &str,
    author: &[u8; 32],
    now_ms: i64,
    parents: &[&str],
    kind: &str,
) -> Result<()> {
    check_body(body)?;
    if !CAUSAL_KINDS.contains(&kind) {
        return Err(ProposalError::Invalid("a threaded reply is 'reply' or 'merge'").into());
    }
    if thread_status(tx, thread_id)? != "open" {
        return Err(ProposalError::Invalid("the thread is resolved; reopen it to reply").into());
    }
    if parents.is_empty() {
        return Err(ProposalError::Invalid("a threaded reply needs at least one parent").into());
    }
    if kind == "reply" && parents.len() != 1 {
        return Err(ProposalError::Invalid("a reply has exactly one parent; use 'merge' to name several").into());
    }
    if kind == "merge" && parents.len() < 2 {
        return Err(ProposalError::Invalid("a merge names two or more parents").into());
    }
    let mut seen: Vec<&str> = Vec::with_capacity(parents.len());
    for p in parents {
        if seen.contains(p) {
            return Err(ProposalError::Invalid("a parent is named twice").into());
        }
        seen.push(p);
        let Some(t) = message_thread(tx, p)? else {
            return Err(ProposalError::NotFound((*p).to_owned()).into());
        };
        if t != thread_id {
            return Err(ProposalError::ThreadCrossed.into());
        }
        if has_causal_edge(tx, p)? {
            return Err(ProposalError::ThreadDepth("a reply may not answer a reply").into());
        }
    }
    insert_message(tx, msg_id, thread_id, author, body, now_ms)?;
    for p in parents {
        insert_edge(tx, msg_id, p, kind, now_ms)?;
    }
    Ok(())
}

/// An associative edge: `contradicts`, `echoes` or `tag`. It says one message relates to another and makes no
/// claim about descent, so it never changes a level or the order of the margin. Returns whether the row was new.
///
/// Store layer only: no command exposes it yet (`docs/thread-dag.md` §6).
pub fn thread_link(tx: &Transaction<'_>, child: &str, parent: &str, kind: &str, now_ms: i64) -> Result<bool> {
    if !ASSOCIATIVE_KINDS.contains(&kind) {
        return Err(ProposalError::Invalid("a link is 'contradicts', 'echoes' or 'tag'").into());
    }
    if child == parent {
        return Err(ProposalError::Invalid("a message cannot link to itself").into());
    }
    let (Some(ct), Some(pt)) = (message_thread(tx, child)?, message_thread(tx, parent)?) else {
        let missing = if message_thread(tx, child)?.is_none() { child } else { parent };
        return Err(ProposalError::NotFound(missing.to_owned()).into());
    };
    if ct != pt {
        return Err(ProposalError::ThreadCrossed.into());
    }
    insert_edge(tx, child, parent, kind, now_ms)?;
    Ok(true)
}

/// `open` | `resolved`. Idempotent: returns whether the row changed.
pub fn thread_set_status(tx: &Transaction<'_>, thread_id: &str, status: &str) -> Result<bool> {
    if status != "open" && status != "resolved" {
        return Err(ProposalError::Invalid("status must be 'open' or 'resolved'").into());
    }
    thread_status(tx, thread_id)?;
    Ok(tx.execute("UPDATE threads SET status = ?2 WHERE thread_id = ?1 AND status <> ?2", params![thread_id, status])? == 1)
}

/// Re-anchor a thread. **This is the only way a thread changes paragraph on its own**: a split leaves the thread on
/// the node that kept its id, and the author moves it to the other half by hand (see `docs/PHASE4-NOTES.md` §A).
/// The target must be a live (not ended) paragraph of the same document.
pub fn thread_move(tx: &Transaction<'_>, thread_id: &str, node_id: &str) -> Result<bool> {
    let doc: String = tx
        .query_row("SELECT doc_id FROM threads WHERE thread_id = ?1", [thread_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| ProposalError::NotFound(thread_id.to_owned()))?;
    let live: Option<(String, Option<String>)> = tx
        .query_row("SELECT doc_id, end_kind FROM nodes WHERE node_id = ?1", [node_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match live {
        Some((d, None)) if d == doc => {}
        _ => return Err(ProposalError::Invalid("a thread can only move to a live paragraph of its own document").into()),
    }
    Ok(tx.execute("UPDATE threads SET node_id = ?2 WHERE thread_id = ?1 AND node_id <> ?2", params![thread_id, node_id])? == 1)
}

/// The document a proposal belongs to. `None` for an unknown id (the caller has a better refusal for that).
pub fn doc_id_of(conn: &Connection, proposal_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT doc_id FROM proposals WHERE proposal_id = ?1", [proposal_id], |r| r.get(0))
        .optional()?)
}

/// Every thread of `doc_id`, oldest first, each with its messages oldest first.
pub fn threads_list(conn: &Connection, doc_id: &str) -> Result<Vec<ThreadOut>> {
    let mut stmt = conn.prepare(
        "SELECT thread_id, doc_id, node_id, status, created_ms FROM threads WHERE doc_id = ?1 ORDER BY created_ms ASC, rowid ASC",
    )?;
    let mut threads = stmt
        .query_map([doc_id], |r| {
            Ok(ThreadOut {
                thread_id: r.get(0)?,
                doc_id: r.get(1)?,
                node_id: r.get(2)?,
                status: r.get(3)?,
                created_ms: r.get(4)?,
                messages: vec![],
                edges: vec![],
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut msgs = conn.prepare(
        "SELECT msg_id, author_pubkey, body, created_ms FROM thread_messages WHERE thread_id = ?1 ORDER BY created_ms ASC, rowid ASC",
    )?;
    // The DAG, in the same read: the webview builds the tree from rows it already has (`docs/thread-dag.md` §3).
    let mut edges = conn.prepare(
        "SELECT e.child_msg_id, e.parent_msg_id, e.kind
           FROM thread_edges e
           JOIN thread_messages m ON m.msg_id = e.child_msg_id
          WHERE m.thread_id = ?1
          ORDER BY e.created_ms ASC, e.rowid ASC",
    )?;
    for t in &mut threads {
        t.messages = msgs
            .query_map([&t.thread_id], |r| {
                let a: Vec<u8> = r.get(1)?;
                Ok(MessageOut { msg_id: r.get(0)?, author_pubkey: hex_encode(&a), body: r.get(2)?, created_ms: r.get(3)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        t.edges = edges
            .query_map([&t.thread_id], |r| Ok(EdgeOut { child_msg_id: r.get(0)?, parent_msg_id: r.get(1)?, kind: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    Ok(threads)
}

/// The author's first message of a thread: what they asked for. `None` for an unknown thread.
pub fn thread_first_message(conn: &Connection, thread_id: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT body FROM thread_messages WHERE thread_id = ?1 ORDER BY created_ms ASC, rowid ASC LIMIT 1",
            [thread_id],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
include!("proposals_tests.rs");
