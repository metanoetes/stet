//! Asking the Main Writing Agent for a proposal (Phase 4 slice A). Not a background loop: one call, on demand.
//!
//! This is the model-backed way a proposal comes to exist. It reads the **agent** slot (`model_configs.agent`), calls
//! `crate::net::complete` (the one seam every test fakes; no test here opens a socket), parses the reply strictly
//! (`core::proposals::parse_edit_reply`: exactly one paragraph, not identical to the original) and enqueues one row
//! through `store::proposals::insert`. **It never touches the document**: it holds no Automerge actor and has no way
//! to name one. A proposal is a *row*; only a human click turns it into a change.
//!
//! Gate, in this order, all before any key is read or any request is built: the slot must exist, be `enabled`, and be
//! valid; a provider that needs a key must have one. An unconfigured agent is a verified no-op that says why.
//!
//! Recompute is the same call with fresh `before_text` / `base_heads` from the webview and the author's original ask
//! (the first message of the proposal's thread). It creates a **new** proposal; the stale row is not touched.

use std::sync::Arc;
use std::time::Duration;

use zeroize::Zeroizing;

use crate::core::models::{ConfigId, GenOptions, ModelError};
use crate::core::proposals::{build_edit_prompt, parse_edit_reply, ProposalError, MAX_MESSAGE_CHARS};
use crate::net::{self, Transport};
use crate::store::model_configs;
use crate::store::proposals::{self, NewProposal, ProposalOut};
use crate::store::vault::StoreAccess;
use crate::store::{open_reader, StoreError};

/// The key for a slot, fetched fresh per call and dropped (zeroized) after. Same shape as the L3 worker's.
pub type KeyFn = Arc<dyn Fn(ConfigId) -> Option<Zeroizing<String>> + Send + Sync + 'static>;

/// What an unconfigured or unusable agent says. Distinct variants so the margin can say *why*.
#[derive(Debug, thiserror::Error)]
pub enum ProposeError {
    #[error("AI is off: the Main Writing Agent is not enabled in Settings")]
    Disabled,
    #[error("the Main Writing Agent's provider needs an API key and none is stored")]
    MissingKey,
    #[error("the Main Writing Agent's settings are not usable: {0}")]
    Config(String),
    #[error("{0}")]
    Model(#[from] ModelError),
    #[error("{0}")]
    Reply(#[from] ProposalError),
    #[error("{0}")]
    Store(#[from] StoreError),
}

pub struct ProposeEnv {
    pub access: StoreAccess,
    pub transport: Arc<dyn Transport>,
    pub keys: KeyFn,
    pub agent_pubkey: [u8; 32],
    pub timeout: Duration,
    pub gen: GenOptions,
}

impl ProposeEnv {
    pub fn new(access: StoreAccess, transport: Arc<dyn Transport>, keys: KeyFn, agent_pubkey: [u8; 32]) -> Self {
        Self {
            access,
            transport,
            keys,
            agent_pubkey,
            timeout: net::DEFAULT_TIMEOUT,
            gen: GenOptions { temperature: Some(0.7), max_tokens: Some(2_048) },
        }
    }
}

/// One request for a proposal. `before_text` and `base_heads` are the webview's reading of the document *now*: they
/// are what staleness will later be measured against, so they must be taken in the same turn as the paragraph text.
pub struct ProposeRequest<'a> {
    pub proposal_id: &'a str,
    pub doc_id: &'a str,
    pub node_id: &'a str,
    pub thread_id: Option<&'a str>,
    pub instruction: &'a str,
    pub before_text: &'a str,
    pub base_heads: &'a [String],
    /// Already-composed, already-filtered author context (the taste profile's positive list). Optional.
    pub context: Option<&'a str>,
    pub now_ms: i64,
}

/// Ask the agent, parse its answer, store the proposal. Returns the stored row.
pub fn request_proposal(env: &ProposeEnv, req: &ProposeRequest<'_>) -> Result<ProposalOut, ProposeError> {
    if req.instruction.chars().count() > MAX_MESSAGE_CHARS {
        return Err(ProposalError::InstructionTooLong.into());
    }
    let reader = open_reader(&env.access.path, &env.access.key)?;
    // 1. The gate: nothing below runs for a disabled or unusable slot.
    let Some(rec) = model_configs::load(&reader, ConfigId::Agent)?.filter(|r| r.config.enabled) else {
        return Err(ProposeError::Disabled);
    };
    rec.config.validate().map_err(|e| ProposeError::Config(e.to_string()))?;
    let key = (env.keys)(ConfigId::Agent);
    if rec.config.kind.needs_key() && key.is_none() {
        return Err(ProposeError::MissingKey);
    }
    drop(reader);

    // 2. One model call. The prompt carries the paragraph and the ask, and only the context the caller composed.
    let prompt = build_edit_prompt(req.instruction, req.before_text, req.context);
    let reply = net::complete(&rec.config, key.as_deref().map(|k| k.as_str()), &prompt, &env.gen, env.transport.as_ref(), env.timeout)?;
    let proposed = parse_edit_reply(&reply.text, req.before_text)?;

    // 3. One row. The document is not reachable from here.
    let np = NewProposal {
        proposal_id: req.proposal_id.to_owned(),
        thread_id: req.thread_id.map(str::to_owned),
        doc_id: req.doc_id.to_owned(),
        node_id: req.node_id.to_owned(),
        agent_pubkey: env.agent_pubkey,
        base_heads: req.base_heads.to_vec(),
        before_text: req.before_text.to_owned(),
        proposed_text: proposed,
        created_ms: req.now_ms,
    };
    let id = np.proposal_id.clone();
    match env.access.writer.enqueue(Box::new(move |tx| proposals::insert(tx, &np))).blocking_recv() {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => return Err(StoreError::QueueClosed.into()),
    }
    let reader = open_reader(&env.access.path, &env.access.key)?;
    proposals::load(&reader, &id)?.ok_or_else(|| StoreError::Integrity(format!("proposal {id} vanished after insert")).into())
}

/// Recompute: a **new** proposal against the paragraph as it is now. The stale row is read, never written.
pub struct RecomputeRequest<'a> {
    pub old_proposal_id: &'a str,
    pub new_proposal_id: &'a str,
    /// The live paragraph the old proposal's node resolves to *now* (the same node, or the survivor of a merge).
    pub node_id: &'a str,
    pub before_text: &'a str,
    pub base_heads: &'a [String],
    pub context: Option<&'a str>,
    pub now_ms: i64,
}

pub fn recompute(env: &ProposeEnv, req: &RecomputeRequest<'_>) -> Result<ProposalOut, ProposeError> {
    let reader = open_reader(&env.access.path, &env.access.key)?;
    let old = proposals::load(&reader, req.old_proposal_id)?
        .ok_or_else(|| ProposalError::NotFound(req.old_proposal_id.to_owned()))?;
    if let Some(done) = old.resolution.as_deref() {
        let done: &'static str = match done {
            "accepted" => "accepted",
            "modified" => "modified",
            _ => "dismissed",
        };
        return Err(ProposalError::AlreadyResolved(done).into());
    }
    // A comment has no text to rewrite: recomputing it would turn the agent's remark into an edit nobody asked for.
    if old.kind == "comment" {
        return Err(ProposalError::CommentHasNoText.into());
    }
    // The ask is the author's first message in the proposal's thread; a thread-less proposal has none to repeat.
    let ask = match &old.thread_id {
        Some(t) => proposals::thread_first_message(&reader, t)?,
        None => None,
    };
    drop(reader);
    request_proposal(
        env,
        &ProposeRequest {
            proposal_id: req.new_proposal_id,
            doc_id: &old.doc_id,
            node_id: req.node_id,
            thread_id: old.thread_id.as_deref(),
            instruction: ask.as_deref().unwrap_or(GENERIC_INSTRUCTION),
            before_text: req.before_text,
            base_heads: req.base_heads,
            context: req.context,
            now_ms: req.now_ms,
        },
    )
}

/// Used when a proposal has no thread (a nudge from 4B) and so no stored ask.
pub const GENERIC_INSTRUCTION: &str = "Improve this paragraph: clearer and tighter, same meaning, same voice.";

#[cfg(test)]
include!("propose_tests.rs");
