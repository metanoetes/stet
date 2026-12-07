//! The five MCP tools, as data functions (`docs/HERMES_BRIDGE.md` §2–§3). No socket, no MCP framing, no Tauri: the
//! daemon's IPC handler and `stet-mcp` are the transport that will call these, and every refusal below is decided here so
//! that a transport cannot forget one.
//!
//! **The gate is first in every one of them.** `docs.vault_only` is the author's promise that nothing in a document leaves
//! the app; these four reads are a *new* way for prose to leave it (into `~/.hermes/state.db`), so each refuses before it
//! reads a row. `propose_margin_card` refuses too — a card is a write into a document whose promise is "not even a
//! suggestion comes from outside".
//!
//! **The one invariant the write side keeps:** nothing here can name an Automerge change. A card is a row; the document
//! is written only by a human click (`core::proposals::check_applied_change` is the other belt).
//!
//! Residue, stated rather than hidden: `recipe_not_enabled`, `over_budget` and `duplicate` from §3 are not decided here.
//! The first two need the session and the cooldown rows (`workers::agent` owns them); `duplicate` needs an idempotency
//! table that does not exist yet. The transport must call the runner's gate for the first two before calling
//! [`propose_margin_card`], and idempotency stays unimplemented until a table lands.

use rusqlite::{Connection, Transaction};
use serde::Serialize;

use super::ghost::{self, LineageForNodeOut};
use super::proposals::{self, NewProposal};
use super::taste;
use super::text::{self, Attribution};
use super::wire::BurstDto;
use super::{policy, Result, StoreError};
use crate::core::proposals::{validate_new, normalise_heads, ProposalError};
use crate::core::recipes::Recipe;
use std::collections::BTreeSet;

/// How long after a card the same document gets no second one (§6's global cooldown), and how many unread cards the
/// author tolerates. The runner owns the full rule; these two numbers are the part a tool call can enforce on its own.
const COOLDOWN_MS: i64 = 90_000;
const MAX_UNREAD: i64 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub code: &'static str,
    pub why: String,
}

impl Refusal {
    fn new(code: &'static str, why: impl Into<String>) -> Self {
        Refusal { code, why: why.into() }
    }
}

#[derive(Debug)]
pub enum ToolError {
    Refused(Refusal),
    Store(StoreError),
}

impl From<StoreError> for ToolError {
    fn from(e: StoreError) -> Self {
        ToolError::Store(e)
    }
}

impl From<ProposalError> for ToolError {
    fn from(e: ProposalError) -> Self {
        ToolError::Store(StoreError::Proposal(e))
    }
}

impl From<rusqlite::Error> for ToolError {
    fn from(e: rusqlite::Error) -> Self {
        ToolError::Store(StoreError::Sqlite(e))
    }
}

pub type ToolResult<T> = std::result::Result<T, ToolError>;

/// The author's promise, asked before anything else. `Some` = refuse, with the same sentence the runner uses.
pub fn vault_only_refusal(conn: &Connection, doc_id: &str) -> ToolResult<Option<Refusal>> {
    Ok(if policy::vault_only(conn, doc_id)? {
        Some(Refusal::new("vault_only", "this document is vault-only: nothing in it leaves the app"))
    } else {
        None
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// 2.1 get_document_with_attribution

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParagraphOut {
    pub node_id: String,
    pub index: usize,
    /// `heading` when the paragraph's own text starts with an ATX marker, else `paragraph`. Read from the text, because
    /// that is what the format says a heading is; the store does not keep a second opinion.
    pub kind: &'static str,
    pub text: String,
    /// `None` = the webview did not count this row (projected before `0009`). Absent is not "all human".
    pub attribution: Option<Attribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenProposalOut {
    pub proposal_id: String,
    pub node_id: String,
    pub stale: bool,
    /// `heads_changed` | `node_text_changed` | `unprojected` when stale; `None` when fresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staleness: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocumentOut {
    pub doc_id: String,
    /// The frontier `propose_margin_card` must echo back as `base_heads`.
    pub heads: Vec<String>,
    pub paragraphs: Vec<ParagraphOut>,
    pub open_proposals: Vec<OpenProposalOut>,
    /// `false` when a change landed after the last projection: the text is the last known, and a caller that would ACT on
    /// it (a card) must refuse. Reported rather than enforced here, because a read tool's job is to be honest.
    pub projection_current: bool,
}

/// §2.1. Text from the projection (`0008`), attribution from the marks the webview counted (`0009`), staleness computed
/// from the live frontier — never stored.
pub fn document_with_attribution(conn: &Connection, doc_id: &str) -> ToolResult<DocumentOut> {
    if let Some(r) = vault_only_refusal(conn, doc_id)? {
        return Err(ToolError::Refused(r));
    }
    let heads = text::frontier(conn, doc_id)?;
    let rows = text::texts_of(conn, doc_id)?;
    let paragraphs: Vec<ParagraphOut> = rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| ParagraphOut {
            kind: if r.text.trim_start().starts_with('#') { "heading" } else { "paragraph" },
            node_id: r.node_id,
            index: i,
            text: r.text,
            attribution: r.attribution,
        })
        .collect();
    let open = proposals::list(conn, doc_id)?
        .into_iter()
        .filter(|p| p.resolution.is_none())
        .map(|p| {
            let node_text = text::text_of(conn, doc_id, &p.node_id)?.map(|r| r.text);
            let (stale, staleness) = if !same_heads(&p.base_heads, &heads) {
                (true, Some("heads_changed"))
            } else {
                match node_text {
                    None => (true, Some("unprojected")),
                    Some(t) if t != p.before_text => (true, Some("node_text_changed")),
                    Some(_) => (false, None),
                }
            };
            Ok(OpenProposalOut { proposal_id: p.proposal_id, node_id: p.node_id, stale, staleness })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(DocumentOut {
        doc_id: doc_id.to_owned(),
        heads,
        paragraphs,
        open_proposals: open,
        projection_current: text::is_current(conn, doc_id)?,
    })
}

fn same_heads(a: &[String], b: &[String]) -> bool {
    normalise_heads(a) == normalise_heads(b)
}

// ---------------------------------------------------------------------------------------------------------------------
// 2.2 … 2.4

/// §2.2: exactly the Ghost View read, so the tool and the UI cannot disagree about a paragraph's history.
pub fn replay_node_lineage(conn: &Connection, doc_id: &str, node_id: &str) -> ToolResult<LineageForNodeOut> {
    if let Some(r) = vault_only_refusal(conn, doc_id)? {
        return Err(ToolError::Refused(r));
    }
    Ok(ghost::lineage_for_node(conn, doc_id, node_id)?)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrictionOut {
    pub bursts: Vec<BurstDto>,
}

/// §2.3: newest first, `limit` clamped to 100 (an MCP caller does not get to ask for the whole log).
pub fn recent_friction_events(conn: &Connection, doc_id: &str, limit: i64) -> ToolResult<FrictionOut> {
    if let Some(r) = vault_only_refusal(conn, doc_id)? {
        return Err(ToolError::Refused(r));
    }
    let mut bursts = super::bursts::query_bursts(conn, doc_id, None, None)?;
    bursts.sort_by_key(|b| std::cmp::Reverse(b.tx_last));
    let take = limit.clamp(0, 100) as usize;
    Ok(FrictionOut { bursts: bursts.into_iter().take(take).map(BurstDto::from).collect() })
}

/// §2.4: the effective profile (what is in force) plus the negative space, from one read snapshot.
pub fn taste_profile(conn: &Connection, doc_id: &str, now_ms: i64) -> ToolResult<taste::TasteProfileOut> {
    if let Some(r) = vault_only_refusal(conn, doc_id)? {
        return Err(ToolError::Refused(r));
    }
    Ok(taste::build_profile(conn, doc_id, now_ms)?)
}

// ---------------------------------------------------------------------------------------------------------------------
// 3. propose_margin_card

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardAction {
    /// A margin comment: `thread_messages` only, never a proposal with text to apply.
    Comment { thread_id: Option<String>, body: String },
    /// One paragraph replacing another, anchored on the text and heads the caller read.
    InlineEdit { before_text: String, base_heads: Vec<String>, proposed_text: String, rationale: String, thread_id: Option<String>, lineage_ids: Vec<String>, burst_ids: Vec<i64> },
}

/// The gate the tool cannot compute alone: whether the session's profile permits the recipe, and what the author has
/// muted. The runner knows the mode (it lives in its memory), so it asks the tool to carry the answer rather than the
/// tool guessing at it. `CardPolicy::author()` is the no-gate case: a card the author asked for.
#[derive(Debug, Clone, Default)]
pub struct CardPolicy {
    pub recipe: Option<Recipe>,
    pub recipe_allowed: bool,
    pub muted: BTreeSet<Recipe>,
    pub session_start_ms: i64,
}

impl CardPolicy {
    /// The author's own request: no recipe, so no gate and no mute applies to it.
    pub fn author() -> Self {
        CardPolicy { recipe: None, recipe_allowed: true, muted: BTreeSet::new(), session_start_ms: 0 }
    }
}

pub struct NewCardRequest<'a> {
    pub doc_id: &'a str,
    pub target_node_id: &'a str,
    /// Minted by the transport (the store keeps no randomness of its own).
    pub id: &'a str,
    /// The caller's "this is the same request" key (`docs/HERMES_BRIDGE.md` §3). `None` = no idempotency asked for; a
    /// transport that retries should always send one.
    pub idempotency_key: Option<&'a str>,
    pub policy: CardPolicy,
    pub action: CardAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CardWritten {
    pub written: bool,
    pub id: String,
    pub commit_seq: Option<i64>,
}

/// §3, in the caller's transaction: every refusal rolls the whole write back, so a refused card leaves no row.
pub fn propose_margin_card(tx: &Transaction<'_>, req: &NewCardRequest<'_>, agent_pubkey: [u8; 32], now_ms: i64) -> ToolResult<CardWritten> {
    if policy::vault_only(tx, req.doc_id)? {
        return Err(ToolError::Refused(Refusal::new("vault_only", "this document is vault-only: nothing in it leaves the app")));
    }
    // duplicate: this exact request has been answered. The first id is in the reason, so a retrying caller can see what
    // it already got instead of guessing.
    if let Some(key) = req.idempotency_key {
        let existing: Option<String> = tx
            .query_row("SELECT result_id FROM tool_calls WHERE doc_id = ?1 AND idempotency_key = ?2", rusqlite::params![req.doc_id, key], |r| r.get(0))
            .optional_refusal()?;
        if let Some(id) = existing {
            return Err(ToolError::Refused(Refusal::new("duplicate", format!("this request was already written as {id}"))));
        }
    }
    // recipe_not_enabled: the profile gates recipes BY NAME. A tool call that names a recipe the current mode does not
    // list must not be able to reach the model's own suggestions.
    if let Some(recipe) = req.policy.recipe {
        if !req.policy.recipe_allowed {
            return Err(ToolError::Refused(Refusal::new(
                "recipe_not_enabled",
                format!("{} is not allowed by the current profile", recipe.as_str()),
            )));
        }
        // over_budget: the three conditions of §6 a single call can see — a mute, the global cooldown, unread cards.
        if req.policy.muted.contains(&recipe) {
            return Err(ToolError::Refused(Refusal::new("over_budget", format!("{} is muted for this document", recipe.as_str()))));
        }
        let recent: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM proposals WHERE doc_id = ?1 AND trigger_json IS NOT NULL AND created_ms > ?2)",
            rusqlite::params![req.doc_id, now_ms - COOLDOWN_MS],
            |r| r.get(0),
        )?;
        if recent {
            return Err(ToolError::Refused(Refusal::new("over_budget", "a card was written less than 90 s ago")));
        }
        let unread: i64 = tx.query_row(
            "SELECT COUNT(*) FROM proposals WHERE doc_id = ?1 AND trigger_json IS NOT NULL AND resolution IS NULL",
            [req.doc_id],
            |r| r.get(0),
        )?;
        if unread >= MAX_UNREAD {
            return Err(ToolError::Refused(Refusal::new("over_budget", format!("{unread} unread cards already"))));
        }
    }
    // unknown_node: it must be a paragraph of this document, and it must be alive. A card on a deleted paragraph is a
    // card the author could never act on.
    let live: Option<(String, Option<String>)> = tx
        .query_row("SELECT doc_id, end_kind FROM nodes WHERE node_id = ?1", [req.target_node_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional_refusal()?;
    match live {
        None => return Err(ToolError::Refused(Refusal::new("unknown_node", "no such paragraph in this document"))),
        Some((_, Some(_))) => return Err(ToolError::Refused(Refusal::new("unknown_node", "the paragraph has ended"))),
        Some((doc, None)) if doc != req.doc_id => {
            return Err(ToolError::Refused(Refusal::new("unknown_node", "the paragraph belongs to another document")))
        }
        Some(_) => {}
    }

    match &req.action {
        CardAction::Comment { thread_id, body } => {
            if body.trim().is_empty() {
                return Err(ToolError::Refused(Refusal::new("nothing_to_propose", "a comment needs words")));
            }
            match thread_id {
                Some(t) => proposals::thread_reply(tx, req.id, t, body, &agent_pubkey, now_ms)?,
                None => {
                    let t = format!("t_{}", req.id.trim_start_matches("m_"));
                    proposals::thread_create(
                        tx,
                        &proposals::NewThread { thread_id: &t, msg_id: req.id, doc_id: req.doc_id, node_id: req.target_node_id, body, author: agent_pubkey, now_ms },
                    )?
                }
            }
            spend_key(tx, req, now_ms)?;
            Ok(CardWritten { written: true, id: req.id.to_owned(), commit_seq: None })
        }
        CardAction::InlineEdit { before_text, base_heads, proposed_text, rationale, thread_id, lineage_ids, burst_ids } => {
            if rationale.trim().is_empty() {
                return Err(ToolError::Refused(Refusal::new("nothing_to_propose", "a card needs a one-line rationale")));
            }
            // stale: the heads the caller read must still be the frontier, and the text it quotes must still be there.
            let heads = text::frontier(tx, req.doc_id)?;
            if !same_heads(base_heads, &heads) {
                return Err(ToolError::Refused(Refusal::new("stale", "the document changed after this card was written")));
            }
            let current = text::text_of(tx, req.doc_id, req.target_node_id)?;
            match current {
                None => return Err(ToolError::Refused(Refusal::new("stale", "the paragraph's text is not projected, so it cannot be checked"))),
                Some(row) if &row.text != before_text => {
                    return Err(ToolError::Refused(Refusal::new("stale", "the paragraph's text is no longer what the card quotes")))
                }
                Some(_) => {}
            }
            // nothing_to_propose / not_one_paragraph: the Author's own two checks, translated into this surface's codes.
            // Left untranslated they would surface as store errors, and an MCP caller cannot act on "Sqlite" — it can act
            // on "your text did not change".
            validate_new(before_text, proposed_text, rationale).map_err(|e| match e {
                ProposalError::NothingToPropose => {
                    ToolError::Refused(Refusal::new("nothing_to_propose", "the proposed text is the paragraph itself"))
                }
                ProposalError::NotOneParagraph => {
                    ToolError::Refused(Refusal::new("not_one_paragraph", "a card is one paragraph: no blank line inside it"))
                }
                ProposalError::EmptyText => ToolError::Refused(Refusal::new("nothing_to_propose", "nothing was proposed")),
                other => ToolError::Store(StoreError::Proposal(other)),
            })?;
            // bad_evidence: evidence the app cannot show the author is evidence that was never there.
            for id in lineage_ids {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM l3_lineage WHERE lineage_id = ?1 AND doc_id = ?2)",
                    rusqlite::params![id, req.doc_id],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(ToolError::Refused(Refusal::new("bad_evidence", format!("no lineage row {id} in this document"))));
                }
            }
            for id in burst_ids {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM l2_bursts WHERE burst_id = ?1 AND doc_id = ?2)",
                    rusqlite::params![id, req.doc_id],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(ToolError::Refused(Refusal::new("bad_evidence", format!("no burst {id} in this document"))));
                }
            }
            proposals::insert(
                tx,
                &NewProposal {
                    proposal_id: req.id.to_owned(),
                    thread_id: thread_id.clone(),
                    doc_id: req.doc_id.to_owned(),
                    node_id: req.target_node_id.to_owned(),
                    agent_pubkey,
                    base_heads: normalise_heads(base_heads),
                    before_text: before_text.clone(),
                    proposed_text: proposed_text.clone(),
                    created_ms: now_ms,
                },
            )?;
            spend_key(tx, req, now_ms)?;
            Ok(CardWritten { written: true, id: req.id.to_owned(), commit_seq: None })
        }
    }
}

/// Record the idempotency key against what the call produced, in the caller's transaction: a refused card never spends it.
fn spend_key(tx: &Transaction<'_>, req: &NewCardRequest<'_>, now_ms: i64) -> Result<()> {
    if let Some(key) = req.idempotency_key {
        tx.execute(
            "INSERT INTO tool_calls (doc_id, idempotency_key, result_id, created_ms) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![req.doc_id, key, req.id, now_ms],
        )?;
    }
    Ok(())
}

/// `query_row(...).optional()` without importing the trait at every call site.
trait OptionalRefusal<T> {
    fn optional_refusal(self) -> Result<Option<T>>;
}

impl<T> OptionalRefusal<T> for rusqlite::Result<T> {
    fn optional_refusal(self) -> Result<Option<T>> {
        use rusqlite::OptionalExtension;
        Ok(self.optional()?)
    }
}

#[cfg(test)]
include!("tools_tests.rs");
