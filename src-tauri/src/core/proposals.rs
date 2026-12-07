//! Margin proposals, pure (Phase 4 slice A; `docs/margin-and-modes.md` §2–3).
//!
//! No tauri, no clock, no network, no rng. Everything here is a decision over values the caller supplies:
//!
//! * [`staleness`] — a proposal is stale when the document's heads differ from `base_heads`, **or** the anchored
//!   node's text is no longer `before_text`. Staleness is *computed*, never stored.
//! * [`validate_resolution`] — what each of Accept / Modify / Dismiss may carry (the schema CHECKs repeat the shape;
//!   this refuses first, with words).
//! * [`check_applied_change`] — the Rust side of "the AI never writes": the change an Accept points at must exist,
//!   be authored by the **human** key, and have been built directly on the proposal's `base_heads`.
//! * [`text_diff`] — the two diffs a Modify keeps (`before→proposed`, `proposed→final`) are derivable from stored
//!   text; this is the single place that derives a span.
//! * [`build_edit_prompt`] / [`parse_edit_reply`] — asking a model for a replacement paragraph, and refusing a reply
//!   that is not exactly one.

use super::models::Prompt;

/// Longest paragraph text a proposal may carry, in characters.
pub const MAX_TEXT_CHARS: usize = 20_000;
/// Longest instruction (or margin comment), in characters.
pub const MAX_MESSAGE_CHARS: usize = 8_000;

/// How a proposal was resolved. `pending` is the absence of one; `stale` is not a resolution at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Accepted,
    Modified,
    Dismissed,
}

impl Resolution {
    pub fn as_sql(self) -> &'static str {
        match self {
            Resolution::Accepted => "accepted",
            Resolution::Modified => "modified",
            Resolution::Dismissed => "dismissed",
        }
    }

    pub fn from_sql(s: &str) -> Option<Self> {
        match s {
            "accepted" => Some(Resolution::Accepted),
            "modified" => Some(Resolution::Modified),
            "dismissed" => Some(Resolution::Dismissed),
            _ => None,
        }
    }

    /// The `l1_events.op_type` of the `proposal_resolved` row (`0001_init.sql` allows exactly these three).
    pub fn op_type(self) -> &'static str {
        match self {
            Resolution::Accepted => "accept",
            Resolution::Modified => "modify",
            Resolution::Dismissed => "dismiss",
        }
    }

    /// Whether the document receives a change.
    pub fn touches_document(self) -> bool {
        !matches!(self, Resolution::Dismissed)
    }
}

/// Why a pending proposal can no longer be applied. Computed, never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staleness {
    /// Current heads differ from `base_heads`: anything changed anywhere, including the other peer.
    HeadsChanged,
    /// The anchored node's text is no longer `before_text` (or the node is gone): split, merged, moved or edited.
    NodeTextChanged,
}

impl Staleness {
    pub fn as_str(self) -> &'static str {
        match self {
            Staleness::HeadsChanged => "heads_changed",
            Staleness::NodeTextChanged => "node_text_changed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProposalError {
    #[error("the proposal is empty")]
    EmptyText,
    #[error("the proposal is identical to the paragraph: there is nothing to propose")]
    NothingToPropose,
    #[error("a proposal is one paragraph: its text may not contain a blank line")]
    NotOneParagraph,
    #[error("text is longer than {MAX_TEXT_CHARS} characters")]
    TooLong,
    #[error("the instruction is longer than {MAX_MESSAGE_CHARS} characters")]
    InstructionTooLong,
    #[error("Modify needs final_text, and it must differ from the proposed text")]
    ModifyNeedsDifferentText,
    #[error("only Modify carries final_text")]
    FinalTextNotAllowed,
    #[error("the proposal was already resolved ({0})")]
    AlreadyResolved(&'static str),
    #[error("no proposal {0}")]
    NotFound(String),
    #[error("stale: {}", .0.as_str())]
    Stale(Staleness),
    #[error("{0} needs the id of the change that applied it")]
    NeedsChange(&'static str),
    #[error("Dismiss must not name a document change")]
    DismissHasNoChange,
    #[error("the named change is not stored for this document")]
    ChangeMissing,
    #[error("the named change is not authored by the human key; the AI never writes the document")]
    ChangeNotHuman,
    #[error("a model reply was not a usable proposal: {0}")]
    BadReply(&'static str),
    /// A thread has two levels (`docs/thread-dag.md` §1): a message with a causal parent may not parent another.
    #[error("threads have two levels: {0}")]
    ThreadDepth(&'static str),
    /// Both endpoints of an edge must be messages of the same thread.
    #[error("both messages must be in the same thread")]
    ThreadCrossed,
    /// A message's causal edges are all `reply` or all `merge`; the two families do not mix.
    #[error("one message cannot be both a reply and a merge")]
    ThreadKindMismatch,
    /// A margin comment carries words, not a replacement: there is nothing to apply, so only Dismiss exists for it.
    #[error("a comment has no text to apply: it can only be dismissed")]
    CommentHasNoText,
    #[error("{0}")]
    Invalid(&'static str),
}

/// Heads as the store keeps them: lowercase 64-hex change hashes, order-insensitive.
pub fn normalise_heads(heads: &[String]) -> Vec<String> {
    let mut v: Vec<String> = heads.to_vec();
    v.sort();
    v.dedup();
    v
}

pub fn same_heads(a: &[String], b: &[String]) -> bool {
    normalise_heads(a) == normalise_heads(b)
}

/// Both stale conditions of `docs/margin-and-modes.md` §3. `node_text` is `None` when the node is not a live
/// paragraph any more, which is a changed node. Heads are reported first when both conditions hold.
pub fn staleness(base_heads: &[String], before_text: &str, current_heads: &[String], node_text: Option<&str>) -> Option<Staleness> {
    if !same_heads(base_heads, current_heads) {
        return Some(Staleness::HeadsChanged);
    }
    match node_text {
        Some(t) if t == before_text => None,
        _ => Some(Staleness::NodeTextChanged),
    }
}

/// One paragraph: non-empty after trimming, within the cap, and no blank line (which would be two paragraphs).
pub fn validate_paragraph_text(text: &str) -> Result<(), ProposalError> {
    if text.trim().is_empty() {
        return Err(ProposalError::EmptyText);
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(ProposalError::TooLong);
    }
    if has_blank_line(text) {
        return Err(ProposalError::NotOneParagraph);
    }
    Ok(())
}

fn has_blank_line(text: &str) -> bool {
    // A node is a run of non-blank lines, so any blank line (leading and trailing ones included) is a paragraph break.
    text.split('\n').any(|l| l.trim_matches(|c| c == ' ' || c == '\t' || c == '\r').is_empty())
}

/// A new proposal's text, checked against the paragraph it was computed from.
pub fn validate_new(before_text: &str, proposed_text: &str, instruction: &str) -> Result<(), ProposalError> {
    if before_text.chars().count() > MAX_TEXT_CHARS {
        return Err(ProposalError::TooLong);
    }
    validate_paragraph_text(proposed_text)?;
    if proposed_text == before_text {
        return Err(ProposalError::NothingToPropose);
    }
    if instruction.chars().count() > MAX_MESSAGE_CHARS {
        return Err(ProposalError::InstructionTooLong);
    }
    Ok(())
}

/// What to store in `proposals.final_text` for this resolution (or why it is refused).
/// Accept and Dismiss store `NULL` (the schema CHECK ties `final_text` to Modify alone); Modify must differ.
pub fn validate_resolution(resolution: Resolution, proposed_text: &str, final_text: Option<&str>) -> Result<Option<String>, ProposalError> {
    match (resolution, final_text) {
        (Resolution::Modified, Some(f)) => {
            validate_paragraph_text(f)?;
            if f == proposed_text {
                return Err(ProposalError::ModifyNeedsDifferentText);
            }
            Ok(Some(f.to_owned()))
        }
        (Resolution::Modified, None) => Err(ProposalError::ModifyNeedsDifferentText),
        (_, Some(_)) => Err(ProposalError::FinalTextNotAllowed),
        (_, None) => Ok(None),
    }
}

/// The stored facts about the change an Accept / Modify points at (read from `am_changes` / `am_change_deps`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedChange {
    pub doc_id: String,
    pub author: Option<[u8; 32]>,
    /// Lowercase hex of the change's dependencies: the heads it was built on.
    pub deps: Vec<String>,
}

/// The change must be this document's, human-authored, and built directly on `base_heads`. A change built on other
/// heads is a stale apply that slipped past the webview's check; it is refused rather than recorded as accepted.
pub fn check_applied_change(
    change: &AppliedChange,
    doc_id: &str,
    human_pubkey: &[u8; 32],
    base_heads: &[String],
) -> Result<(), ProposalError> {
    if change.doc_id != doc_id {
        return Err(ProposalError::ChangeMissing);
    }
    if change.author.as_ref() != Some(human_pubkey) {
        return Err(ProposalError::ChangeNotHuman);
    }
    if !same_heads(&change.deps, base_heads) {
        return Err(ProposalError::Stale(Staleness::HeadsChanged));
    }
    Ok(())
}

/// The payload of the `proposal_resolved` L1 row: `(inserted, deleted)`. Layer 3 reads these two columns.
///
/// * accept   — `before_text → proposed_text`
/// * modify   — `proposed_text → final_text` (the author's correction: the highest-weight signal; the other diff is
///   `before_text → proposed_text`, kept on the `proposals` row, so neither is lost)
/// * dismiss  — nothing inserted; `deleted` carries the turned-down text so a rejection is not content-free
pub fn l1_payload(resolution: Resolution, before_text: &str, proposed_text: &str, final_text: Option<&str>) -> (String, String) {
    match resolution {
        Resolution::Accepted => (proposed_text.to_owned(), before_text.to_owned()),
        Resolution::Modified => (final_text.unwrap_or_default().to_owned(), proposed_text.to_owned()),
        Resolution::Dismissed => (String::new(), proposed_text.to_owned()),
    }
}

/// `from → to` as the one span that changed: the common prefix and suffix (in characters) are kept, the middle is
/// `removed` and `inserted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDiff {
    pub prefix_chars: usize,
    pub suffix_chars: usize,
    pub removed: String,
    pub inserted: String,
}

pub fn text_diff(from: &str, to: &str) -> TextDiff {
    let a: Vec<char> = from.chars().collect();
    let b: Vec<char> = to.chars().collect();
    let max = a.len().min(b.len());
    let mut prefix = 0;
    while prefix < max && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < max - prefix && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix] {
        suffix += 1;
    }
    TextDiff {
        prefix_chars: prefix,
        suffix_chars: suffix,
        removed: a[prefix..a.len() - suffix].iter().collect(),
        inserted: b[prefix..b.len() - suffix].iter().collect(),
    }
}

const EDIT_SYSTEM: &str = "You are an editing assistant inside a writing tool. You are given ONE paragraph and an \
instruction. Reply with the rewritten paragraph and nothing else: no preface, no explanation, no quotation marks \
around it, no markdown fence. The rewrite must be a single paragraph with no blank line in it. Preserve the author's \
meaning and voice unless the instruction says otherwise.";

/// The prompt for one proposal. `context` (optional) is the author's profile text, already composed and
/// already filtered by the caller; this function does not decide what the model may see.
pub fn build_edit_prompt(instruction: &str, before_text: &str, context: Option<&str>) -> Prompt {
    let mut system = EDIT_SYSTEM.to_owned();
    if let Some(c) = context.filter(|c| !c.trim().is_empty()) {
        system.push_str("\n\nWhat is known about this author:\n");
        system.push_str(c);
    }
    let user = format!("Instruction: {}\n\nParagraph:\n{}", instruction.trim(), before_text);
    Prompt::system_user(system, user)
}

/// A model's reply as a proposal text, or why it is not one. A fence around the whole reply is stripped (models do
/// it anyway); nothing else is rewritten. A reply equal to the paragraph is "nothing to propose", not a proposal.
pub fn parse_edit_reply(reply: &str, before_text: &str) -> Result<String, ProposalError> {
    let mut t = reply.trim();
    if let Some(inner) = t.strip_prefix("```") {
        let body = inner.split_once('\n').map_or("", |(_, rest)| rest);
        if let Some(body) = body.trim_end().strip_suffix("```") {
            t = body.trim();
        }
    }
    if t.is_empty() {
        return Err(ProposalError::BadReply("the reply was empty"));
    }
    validate_paragraph_text(t).map_err(|e| match e {
        ProposalError::NotOneParagraph => ProposalError::BadReply("the reply was more than one paragraph"),
        ProposalError::TooLong => ProposalError::BadReply("the reply was too long"),
        _ => ProposalError::BadReply("the reply was empty"),
    })?;
    if t == before_text {
        return Err(ProposalError::NothingToPropose);
    }
    Ok(t.to_owned())
}

#[cfg(test)]
include!("proposals_tests.rs");
