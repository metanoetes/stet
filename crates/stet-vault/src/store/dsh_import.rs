//! DSH turn import: one atomic, idempotent writer transaction per imported turn.
//!
//! The DSH Host plugin extracts the visible text of a finished turn (the user's prompt and the
//! assistant's response, concatenated across the tool-loop steps) and hands it to
//! [`Vault::import_dsh_turn`] as plain text plus metadata. Nothing here reads DSH's event log, so
//! the store stays decoupled from DSH internals; the extractor decides what is visible, the store
//! records what it was given. One call writes, inside **one** writer transaction:
//!
//! - a `dsh_prompt` post authored by the local **human** actor and a `dsh_response` post authored
//!   by the local **bot** actor (the model's text is never attributed to the human), both roots on
//!   board [`DSH_BOARD`] with `visibility = canon` and `vault_only = false`, carrying
//!   `source_ref = dsh:v1:<session>:t<turn>:prompt|response` and the turn metadata in
//!   `source_meta_json`;
//! - the first change of each post with its paragraph projection (blank-line split): the prompt
//!   through the human `append_change` rules, the response through the bot initial-snapshot rules;
//! - the structural Arrows `response --answers--> prompt` and `prompt --next--> response`, plus
//!   `previous_message --next--> prompt` when an earlier turn of the same session was imported.
//!
//! **Standing and authorship of the structural Arrows.** They are written as `canon` with the
//! local bot actor as author and `data_json.origin = "dsh_import"`. This is a deliberate, narrow
//! exception to the public rule that a bot may create only `proposed` Arrows ([`Vault::create_edge`]
//! is unchanged): the import is a trusted host path recording event-log facts — which message
//! answered which, in what order they arrived — not model claims about the content. These rows
//! are verified import facts, not human-confirmed claims. Every other invariant still applies
//! through [`super::vault::insert_edge_in_tx`]: a human may prune them like any other Arrow, and a
//! conflicting manual Arrow makes the whole import fail and roll back rather than bypass the
//! check. Generated *semantic* Arrows (`subtag_of`, stance) stay bot `proposed` and are not part
//! of this path.
//!
//! **Idempotence.** Post, node, and edge ids are derived (domain-separated SHA-256, 128 bits)
//! from the source references, and `posts.source_ref` is unique. Re-importing the same turn with
//! the same text returns the existing ids and `already_imported = true` without writing anything.
//! A different content hash, or a vault holding only one half of the pair, is
//! [`StoreError::DshImportConflict`] and writes nothing. Text is normalised (BOM, CRLF, outer
//! whitespace) before it is hashed and stored, so trivial extractor differences do not create
//! conflicts.

use rusqlite::{params, Transaction};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::error::StoreError;
use super::model::{
    ActorKind, EdgeStatus, NewChange, NewEdge, NodeInput, NodeKind, Post, PostRole, Visibility,
};
use super::queries;
use super::vault::{
    actor_not_found, append_bot_initial_change_in_tx, append_change_in_tx, insert_edge_in_tx, Vault,
};

/// The board every imported DSH message lives on.
pub const DSH_BOARD: &str = "dsh";

/// The `source_ref` scheme for DSH imports: `dsh:v1:<session_id>:t<turn>:prompt|response`.
pub const DSH_SOURCE_SCHEME: &str = "dsh:v1";

/// `data_json.origin` on every structural Arrow written by the import.
pub const DSH_IMPORT_EDGE_ORIGIN: &str = "dsh_import";

/// The `schema` of the opaque change document stored for each imported message.
pub const DSH_IMPORT_CHANGE_SCHEMA: &str = "stet.dsh.import.change.v1";

const MAX_OUTCOME_CHARS: usize = 64;
const MAX_EXTRACTOR_VERSION_CHARS: usize = 64;

/// One finished DSH turn, as extracted by the Host plugin.
///
/// Text arrives clean (no DSH internals): `prompt_text` is the user's visible text, `response_text`
/// the concatenation of every non-empty visible assistant text block across the turn's steps.
/// Reasoning, tool calls, and system messages stay in DSH and are not imported. Metadata fields are
/// stored verbatim in `source_meta_json`; only the text takes part in the content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DshTurnImport {
    /// DSH session id; part of the stable `source_ref`.
    pub session_id: String,
    /// Zero-based turn number inside the session (`turn/end.turn`).
    pub turn: i64,
    /// The user's visible prompt text (non-blank).
    pub prompt_text: String,
    /// The model's visible response text (non-blank).
    pub response_text: String,
    /// Session event seqs of the `user/message` events the prompt was built from.
    pub prompt_event_seqs: Vec<i64>,
    /// Session event seqs of the `assistant/message` events the response was built from.
    pub response_event_seqs: Vec<i64>,
    /// DSH message ids of the prompt's user messages.
    pub prompt_message_ids: Vec<String>,
    /// DSH message ids of the response's assistant messages.
    pub response_message_ids: Vec<String>,
    /// Epoch ms when the turn started; becomes the prompt post's `created_at`.
    pub started_at_ms: i64,
    /// Epoch ms when the turn ended; becomes the response post's `created_at` and the structural
    /// Arrows' `created_at`.
    pub ended_at_ms: i64,
    /// The `turn/end` reason kind (`completed`, `aborted`, `max-tokens`, ...).
    pub outcome: String,
    /// Provider that produced the response, when known.
    pub provider: Option<String>,
    /// Model that produced the response, when known.
    pub model: Option<String>,
    /// The fork parent's session id, when this session is a fork.
    pub parent_session_id: Option<String>,
    /// Version of the Host extractor that produced the text.
    pub extractor_version: String,
    /// Stored **human** actor; authors the prompt post and its first change.
    pub human_pubkey: [u8; 32],
    /// Stored **bot** actor; authors the response post, its initial snapshot, and the structural
    /// Arrows.
    pub bot_pubkey: [u8; 32],
    /// Epoch ms of the import; the `created_at` of both first changes.
    pub imported_at_ms: i64,
}

impl DshTurnImport {
    /// `dsh:v1:<session_id>:t<turn>:prompt`.
    pub fn prompt_source_ref(&self) -> String {
        format!(
            "{DSH_SOURCE_SCHEME}:{}:t{}:prompt",
            self.session_id, self.turn
        )
    }

    /// `dsh:v1:<session_id>:t<turn>:response`.
    pub fn response_source_ref(&self) -> String {
        format!(
            "{DSH_SOURCE_SCHEME}:{}:t{}:response",
            self.session_id, self.turn
        )
    }

    /// Caller-input validation that needs no database: non-blank identifiers and text, a
    /// non-negative turn and clock, a non-empty outcome and extractor version, and two different
    /// actors. Actor *kinds* are checked inside the writer transaction, never trusted from here.
    pub fn validate(&self) -> Result<(), StoreError> {
        if self.session_id.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "session_id must be a non-empty string".into(),
            ));
        }
        if self.turn < 0 {
            return Err(StoreError::InvalidInput(
                "turn must be a non-negative integer".into(),
            ));
        }
        if normalize_text(&self.prompt_text).is_empty() {
            return Err(StoreError::InvalidInput(
                "prompt_text must contain visible text".into(),
            ));
        }
        if normalize_text(&self.response_text).is_empty() {
            return Err(StoreError::InvalidInput(
                "response_text must contain visible text".into(),
            ));
        }
        for (field, seqs) in [
            ("prompt_event_seqs", &self.prompt_event_seqs),
            ("response_event_seqs", &self.response_event_seqs),
        ] {
            if seqs.iter().any(|seq| *seq < 0) {
                return Err(StoreError::InvalidInput(format!(
                    "{field} entries must be non-negative session seqs"
                )));
            }
        }
        if self.started_at_ms < 0 {
            return Err(StoreError::InvalidInput(
                "started_at_ms must be a non-negative epoch in milliseconds".into(),
            ));
        }
        if self.ended_at_ms < self.started_at_ms {
            return Err(StoreError::InvalidInput(
                "ended_at_ms must not precede started_at_ms".into(),
            ));
        }
        if self.imported_at_ms < 0 {
            return Err(StoreError::InvalidInput(
                "imported_at_ms must be a non-negative epoch in milliseconds".into(),
            ));
        }
        let outcome = self.outcome.trim();
        if outcome.is_empty() || outcome.chars().count() > MAX_OUTCOME_CHARS {
            return Err(StoreError::InvalidInput(format!(
                "outcome must be 1 to {MAX_OUTCOME_CHARS} characters"
            )));
        }
        for (field, value) in [
            ("provider", &self.provider),
            ("model", &self.model),
            ("parent_session_id", &self.parent_session_id),
        ] {
            if value
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(StoreError::InvalidInput(format!(
                    "{field} must be a non-blank string when present"
                )));
            }
        }
        let extractor = self.extractor_version.trim();
        if extractor.is_empty() || extractor.chars().count() > MAX_EXTRACTOR_VERSION_CHARS {
            return Err(StoreError::InvalidInput(format!(
                "extractor_version must be 1 to {MAX_EXTRACTOR_VERSION_CHARS} characters"
            )));
        }
        if self.human_pubkey == self.bot_pubkey {
            return Err(StoreError::InvalidInput(
                "the prompt author and the response author must be different actors".into(),
            ));
        }
        Ok(())
    }
}

/// What [`Vault::import_dsh_turn`] committed (or found already in place).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DshImportResult {
    /// The `dsh_prompt` post.
    pub prompt_post_id: String,
    /// The `dsh_response` post.
    pub response_post_id: String,
    /// The prompt post's first change.
    pub prompt_tx_id: i64,
    /// The response post's first change (the bot initial snapshot).
    pub response_tx_id: i64,
    /// `response --answers--> prompt`.
    pub answer_edge_id: String,
    /// `prompt --next--> response`, then — when an earlier turn of the session was imported —
    /// `previous_message --next--> prompt`.
    pub next_edge_ids: Vec<String>,
    /// `false` when this call wrote the turn; `true` when both posts already existed with the
    /// same content hashes and nothing was written.
    pub already_imported: bool,
}

/// Which half of a turn is being written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Prompt,
    Response,
}

impl Part {
    fn as_str(self) -> &'static str {
        match self {
            Part::Prompt => "prompt",
            Part::Response => "response",
        }
    }

    fn role(self) -> PostRole {
        match self {
            Part::Prompt => PostRole::DshPrompt,
            Part::Response => PostRole::DshResponse,
        }
    }
}

impl Vault {
    /// Import one finished DSH turn atomically and idempotently.
    ///
    /// Everything happens in one writer transaction (see the module docs): two posts, their first
    /// changes and node projections, and the structural `answers` / `next` Arrows — or nothing.
    /// The author kinds are looked up from `actors` inside that transaction: `human_pubkey` must be
    /// a stored human and `bot_pubkey` a stored bot, otherwise the import is refused before any
    /// row is written.
    ///
    /// - **Fresh turn:** writes the pair and returns `already_imported = false`.
    /// - **Same turn, same text:** returns the existing ids with `already_imported = true` and
    ///   performs no write (a human's later pruning of an Arrow or post is left alone).
    /// - **Same turn, different text**, or a vault holding only one half of the pair:
    ///   [`StoreError::DshImportConflict`], nothing written.
    /// - **Graph conflict:** when a manual Arrow already occupies an active `next` / `answers`
    ///   slot the import needs (for example a human `next` leaving the previous response), the
    ///   store's [`StoreError::EdgeConflict`] aborts and rolls back the whole turn.
    pub fn import_dsh_turn(&self, input: DshTurnImport) -> Result<DshImportResult, StoreError> {
        input.validate()?;
        self.writer()
            .write_value(move |tx| import_in_tx(tx, &input))
    }
}

/// The whole import, inside the caller's transaction.
fn import_in_tx(
    tx: &Transaction<'_>,
    input: &DshTurnImport,
) -> Result<DshImportResult, StoreError> {
    // Actor kinds are read from the store, never trusted from the caller.
    match queries::actor_kind(tx, &input.human_pubkey)? {
        None => return Err(actor_not_found(&input.human_pubkey)),
        Some(ActorKind::Bot) => {
            return Err(StoreError::InvalidInput(
                "the DSH prompt author must be a stored human actor".into(),
            ))
        }
        Some(ActorKind::Human) => {}
    }
    match queries::actor_kind(tx, &input.bot_pubkey)? {
        None => return Err(actor_not_found(&input.bot_pubkey)),
        Some(ActorKind::Human) => {
            return Err(StoreError::InvalidInput(
                "the DSH response author must be a stored bot actor".into(),
            ))
        }
        Some(ActorKind::Bot) => {}
    }

    let prompt_ref = input.prompt_source_ref();
    let response_ref = input.response_source_ref();
    let prompt_text = normalize_text(&input.prompt_text);
    let response_text = normalize_text(&input.response_text);
    let prompt_hash = content_hash(&prompt_text);
    let response_hash = content_hash(&response_text);

    // Deterministic ids: the same source reference always maps to the same row ids, so a retry
    // addresses exactly the rows the first import wrote.
    let prompt_post_id = derived_id("p", "post", &prompt_ref);
    let response_post_id = derived_id("p", "post", &response_ref);
    let answer_edge_id = derived_id("e", "edge", &format!("answers:{response_ref}"));
    let pair_next_edge_id = derived_id("e", "edge", &format!("next:{prompt_ref}"));

    let existing_prompt = queries::get_post_by_source_ref(tx, &prompt_ref)?;
    let existing_response = queries::get_post_by_source_ref(tx, &response_ref)?;
    match (existing_prompt, existing_response) {
        (Some(prompt), Some(response)) => {
            verify_existing(&prompt, &prompt_ref, Part::Prompt, &prompt_hash)?;
            verify_existing(&response, &response_ref, Part::Response, &response_hash)?;
            return existing_result(tx, &prompt, &response, &answer_edge_id, &pair_next_edge_id);
        }
        (Some(prompt), None) => {
            return Err(StoreError::DshImportConflict {
                source_ref: response_ref,
                reason: format!(
                    "the prompt {} of this turn is already imported but its response is missing; \
                     the pair is written atomically, so the vault was changed outside the import",
                    prompt.post_id
                ),
            })
        }
        (None, Some(response)) => {
            return Err(StoreError::DshImportConflict {
                source_ref: prompt_ref,
                reason: format!(
                    "the response {} of this turn is already imported but its prompt is missing; \
                     the pair is written atomically, so the vault was changed outside the import",
                    response.post_id
                ),
            })
        }
        (None, None) => {}
    }

    // A fresh import must not land on an id another row already holds (only possible through a
    // 128-bit hash collision; fail closed instead of overwriting anything).
    for (post_id, source_ref) in [
        (&prompt_post_id, &prompt_ref),
        (&response_post_id, &response_ref),
    ] {
        if let Some(occupant) = queries::get_post(tx, post_id)? {
            return Err(StoreError::DshImportConflict {
                source_ref: source_ref.clone(),
                reason: format!(
                    "the deterministic post id {post_id} is already taken by the post with \
                     source_ref {:?}",
                    occupant.source_ref
                ),
            });
        }
    }

    // The previous imported message of the session: the highest earlier turn's response (the
    // turn's last message), or its prompt if that is all the vault holds. `next` is linear: one
    // Arrow per source, so the chain never branches.
    let previous = previous_imported_message(tx, &input.session_id, input.turn)?;
    let chain_edge_id = previous
        .as_ref()
        .map(|_| derived_id("e", "edge", &format!("chain:{prompt_ref}")));
    for edge_id in [&answer_edge_id, &pair_next_edge_id]
        .into_iter()
        .chain(chain_edge_id.iter())
    {
        if queries::get_edge(tx, edge_id)?.is_some() {
            return Err(StoreError::DshImportConflict {
                source_ref: prompt_ref.clone(),
                reason: format!("the deterministic edge id {edge_id} is already taken"),
            });
        }
    }

    let prompt_tx_id = insert_message_in_tx(
        tx,
        input,
        Part::Prompt,
        &prompt_post_id,
        &prompt_ref,
        &prompt_text,
        &prompt_hash,
    )?;
    let response_tx_id = insert_message_in_tx(
        tx,
        input,
        Part::Response,
        &response_post_id,
        &response_ref,
        &response_text,
        &response_hash,
    )?;

    let edge_data = json!({
        "origin": DSH_IMPORT_EDGE_ORIGIN,
        "session_id": input.session_id,
        "turn": input.turn,
        "extractor_version": input.extractor_version,
    })
    .to_string();
    let provenance = &edge_data;
    insert_structural_edge(
        tx,
        input,
        StructuralEdge {
            edge_id: answer_edge_id.clone(),
            source_post_id: response_post_id.clone(),
            target_post_id: prompt_post_id.clone(),
            edge_type: "answers",
            rationale: format!(
                "DSH turn {}: the model's response answers the user's prompt.",
                input.turn
            ),
        },
        provenance,
    )?;
    insert_structural_edge(
        tx,
        input,
        StructuralEdge {
            edge_id: pair_next_edge_id.clone(),
            source_post_id: prompt_post_id.clone(),
            target_post_id: response_post_id.clone(),
            edge_type: "next",
            rationale: format!(
                "DSH turn {}: the prompt is followed by the model's response.",
                input.turn
            ),
        },
        provenance,
    )?;
    let mut next_edge_ids = vec![pair_next_edge_id.clone()];
    if let (Some(previous), Some(chain_edge_id)) = (previous, chain_edge_id) {
        insert_structural_edge(
            tx,
            input,
            StructuralEdge {
                edge_id: chain_edge_id.clone(),
                source_post_id: previous.clone(),
                target_post_id: prompt_post_id.clone(),
                edge_type: "next",
                rationale: format!(
                    "DSH session: the previous imported message {previous} is followed by this \
                     prompt (turn {}).",
                    input.turn
                ),
            },
            provenance,
        )?;
        next_edge_ids.push(chain_edge_id);
    }

    Ok(DshImportResult {
        prompt_post_id,
        response_post_id,
        prompt_tx_id,
        response_tx_id,
        answer_edge_id,
        next_edge_ids,
        already_imported: false,
    })
}

/// Insert one imported message: its post row with the v6 facet columns set, then its first change
/// through the regular authorship rules (human `append_change` for the prompt, bot initial
/// snapshot for the response). Returns the change's `tx_id`.
fn insert_message_in_tx(
    tx: &Transaction<'_>,
    input: &DshTurnImport,
    part: Part,
    post_id: &str,
    source_ref: &str,
    text: &str,
    hash: &str,
) -> Result<i64, StoreError> {
    let (author, created_at, event_seqs, message_ids) = match part {
        Part::Prompt => (
            input.human_pubkey,
            input.started_at_ms,
            &input.prompt_event_seqs,
            &input.prompt_message_ids,
        ),
        Part::Response => (
            input.bot_pubkey,
            input.ended_at_ms,
            &input.response_event_seqs,
            &input.response_message_ids,
        ),
    };
    let source_meta_json = source_meta(part, input, event_seqs, message_ids, hash)?;
    tx.execute(
        "INSERT INTO posts \
            (post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at, \
             role, canonical_key, data_json, source_ref, source_meta_json) \
         VALUES (?1, NULL, ?2, ?3, ?4, 0, ?5, ?6, NULL, '{}', ?7, ?8)",
        params![
            post_id,
            author.as_slice(),
            DSH_BOARD,
            Visibility::Canon.as_str(),
            created_at,
            part.role().as_str(),
            source_ref,
            source_meta_json,
        ],
    )?;

    // The change document is deterministic for a given turn and text (no import clock inside),
    // so the change hash is reproducible; the import clock only stamps the change row itself.
    let change_bytes = serde_json::to_vec(&json!({
        "schema": DSH_IMPORT_CHANGE_SCHEMA,
        "op": "importDshTurn",
        "part": part.as_str(),
        "post_id": post_id,
        "source_ref": source_ref,
        "session_id": input.session_id,
        "turn": input.turn,
        "author_pubkey": hex::encode(author),
        "text": text,
        "content_hash": hash,
        "created_at": created_at,
    }))
    .map_err(|err| StoreError::Internal(format!("serializing the import change failed: {err}")))?;
    let change_hash: [u8; 32] = Sha256::digest(&change_bytes).into();
    let heads = vec![hex::encode(change_hash)];
    let change = NewChange {
        post_id: post_id.to_string(),
        author_pubkey: author,
        change_hash,
        heads,
        change_bytes,
        created_at: input.imported_at_ms,
        base_tx_id: None,
        nodes: Some(paragraph_nodes(source_ref, text)),
    };
    match part {
        Part::Prompt => append_change_in_tx(tx, change),
        Part::Response => append_bot_initial_change_in_tx(tx, change),
    }
}

/// One structural Arrow of an imported turn, before the import provenance is attached.
struct StructuralEdge {
    edge_id: String,
    source_post_id: String,
    target_post_id: String,
    edge_type: &'static str,
    rationale: String,
}

/// Insert one structural import Arrow as a **canon** fact authored by the local bot actor. This
/// is the trusted import path described in the module docs; every invariant of
/// [`Vault::create_edge`] still runs inside [`insert_edge_in_tx`].
fn insert_structural_edge(
    tx: &Transaction<'_>,
    input: &DshTurnImport,
    edge: StructuralEdge,
    data_json: &str,
) -> Result<(), StoreError> {
    insert_edge_in_tx(
        tx,
        NewEdge {
            edge_id: edge.edge_id,
            source_post_id: edge.source_post_id,
            target_post_id: edge.target_post_id,
            edge_type: edge.edge_type.to_string(),
            author_pubkey: input.bot_pubkey,
            rationale: edge.rationale,
            status: Some(EdgeStatus::Canon),
            anchor_node_id: None,
            data_json: data_json.to_string(),
            created_at: input.ended_at_ms,
        },
        EdgeStatus::Canon,
    )
}

/// The `source_meta_json` object of one imported message.
fn source_meta(
    part: Part,
    input: &DshTurnImport,
    event_seqs: &[i64],
    message_ids: &[String],
    hash: &str,
) -> Result<String, StoreError> {
    serde_json::to_string(&json!({
        "session_id": input.session_id,
        "turn": input.turn,
        "part": part.as_str(),
        "event_seqs": event_seqs,
        "message_ids": message_ids,
        "started_at_ms": input.started_at_ms,
        "ended_at_ms": input.ended_at_ms,
        "outcome": input.outcome,
        "provider": input.provider,
        "model": input.model,
        "parent_session_id": input.parent_session_id,
        "extractor_version": input.extractor_version,
        "content_hash": hash,
        "imported_at_ms": input.imported_at_ms,
    }))
    .map_err(|err| StoreError::Internal(format!("serializing source metadata failed: {err}")))
}

/// A post found behind one of the turn's source references must be the expected facet and carry
/// the same content hash; otherwise the vault holds a different version of this turn.
fn verify_existing(
    post: &Post,
    source_ref: &str,
    part: Part,
    hash: &str,
) -> Result<(), StoreError> {
    if post.role != part.role() {
        return Err(StoreError::DshImportConflict {
            source_ref: source_ref.to_string(),
            reason: format!(
                "post {} carries this source_ref but has role {} instead of {}",
                post.post_id,
                post.role.as_str(),
                part.role().as_str()
            ),
        });
    }
    let stored = stored_content_hash(post)?;
    if stored != hash {
        return Err(StoreError::DshImportConflict {
            source_ref: source_ref.to_string(),
            reason: format!(
                "post {} was imported with content hash {stored} but this import has {hash}; \
                 an imported turn is immutable, so the extractor produced different text",
                post.post_id
            ),
        });
    }
    Ok(())
}

/// The content hash recorded in a post's `source_meta_json`.
fn stored_content_hash(post: &Post) -> Result<String, StoreError> {
    let meta: serde_json::Value = serde_json::from_str(&post.source_meta_json).map_err(|_| {
        StoreError::InvalidStoredValue(format!(
            "source_meta_json of post {} is not valid JSON",
            post.post_id
        ))
    })?;
    meta.get("content_hash")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            StoreError::InvalidStoredValue(format!(
                "post {} has no content_hash in its source_meta_json",
                post.post_id
            ))
        })
}

/// Both posts exist with matching hashes: report what the first import wrote, writing nothing.
fn existing_result(
    tx: &Transaction<'_>,
    prompt: &Post,
    response: &Post,
    answer_edge_id: &str,
    pair_next_edge_id: &str,
) -> Result<DshImportResult, StoreError> {
    let answer_edge_id = required_edge(tx, answer_edge_id, "answers")?;
    let pair_next_edge_id = required_edge(tx, pair_next_edge_id, "next (prompt -> response)")?;
    let mut next_edge_ids = vec![pair_next_edge_id];
    if let Some(chain_edge_id) = chain_edge_into(tx, &prompt.post_id, &next_edge_ids[0])? {
        next_edge_ids.push(chain_edge_id);
    }
    // The import's own changes (the first of each post), not a later human edit on top.
    let prompt_tx_id = queries::first_tx_id(tx, &prompt.post_id)?.ok_or_else(|| {
        StoreError::Internal(format!(
            "imported post {} has no first change",
            prompt.post_id
        ))
    })?;
    let response_tx_id = queries::first_tx_id(tx, &response.post_id)?.ok_or_else(|| {
        StoreError::Internal(format!(
            "imported post {} has no first change",
            response.post_id
        ))
    })?;
    Ok(DshImportResult {
        prompt_post_id: prompt.post_id.clone(),
        response_post_id: response.post_id.clone(),
        prompt_tx_id,
        response_tx_id,
        answer_edge_id,
        next_edge_ids,
        already_imported: true,
    })
}

fn required_edge(tx: &Transaction<'_>, edge_id: &str, what: &str) -> Result<String, StoreError> {
    queries::get_edge(tx, edge_id)?
        .map(|edge| edge.edge_id)
        .ok_or_else(|| {
            StoreError::Internal(format!(
                "an imported turn is missing its {what} arrow {edge_id}"
            ))
        })
}

/// The import's `previous_message --next--> prompt` Arrow for an already imported prompt: the
/// `next` Arrow into the prompt, other than the pair Arrow, whose `data_json.origin` is the import
/// marker. Found by shape rather than by deterministic id so the answer stays right even if the
/// previous message was imported later than the turn itself.
fn chain_edge_into(
    tx: &Transaction<'_>,
    prompt_post_id: &str,
    pair_next_edge_id: &str,
) -> Result<Option<String>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT edge_id, data_json FROM post_edges \
         WHERE edge_type = 'next' AND target_post_id = ?1 AND edge_id <> ?2 \
         ORDER BY created_at, edge_id",
    )?;
    let rows = stmt
        .query_map(params![prompt_post_id, pair_next_edge_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (edge_id, data_json) in rows {
        let origin = serde_json::from_str::<serde_json::Value>(&data_json)
            .ok()
            .and_then(|value| {
                value
                    .get("origin")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            });
        if origin.as_deref() == Some(DSH_IMPORT_EDGE_ORIGIN) {
            return Ok(Some(edge_id));
        }
    }
    Ok(None)
}

/// The last imported message of `session_id` before `turn`: the response of the highest earlier
/// turn, or that turn's prompt if the response is absent. `None` for the session's first
/// imported turn. Found through the `dsh:v1:` source references (unique, indexed).
fn previous_imported_message(
    tx: &Transaction<'_>,
    session_id: &str,
    turn: i64,
) -> Result<Option<String>, StoreError> {
    let prefix = format!("{DSH_SOURCE_SCHEME}:{session_id}:t");
    let mut stmt = tx.prepare(
        "SELECT post_id, source_ref FROM posts \
         WHERE source_ref IS NOT NULL AND role IN ('dsh_prompt', 'dsh_response') \
           AND substr(source_ref, 1, length(?1)) = ?1",
    )?;
    let rows = stmt
        .query_map(params![prefix], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut best: Option<(i64, bool, String)> = None;
    for (post_id, source_ref) in rows {
        let Some((row_turn, is_response)) = parse_source_ref(&prefix, &source_ref) else {
            continue;
        };
        if row_turn >= turn {
            continue;
        }
        let better = match &best {
            None => true,
            Some((best_turn, best_is_response, _)) => {
                row_turn > *best_turn
                    || (row_turn == *best_turn && is_response && !*best_is_response)
            }
        };
        if better {
            best = Some((row_turn, is_response, post_id));
        }
    }
    Ok(best.map(|(_, _, post_id)| post_id))
}

/// Split `dsh:v1:<session>:t<turn>:prompt|response` after `prefix` into `(turn, is_response)`;
/// `None` for anything that is not exactly that shape.
fn parse_source_ref(prefix: &str, source_ref: &str) -> Option<(i64, bool)> {
    let rest = source_ref.strip_prefix(prefix)?;
    let digits_len = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits_len == 0 {
        return None;
    }
    let turn: i64 = rest[..digits_len].parse().ok()?;
    let is_response = match &rest[digits_len..] {
        ":prompt" => false,
        ":response" => true,
        _ => return None,
    };
    Some((turn, is_response))
}

/// Domain-separated 128-bit id in the host's `p_…` / `n_…` / `e_…` shape.
fn derived_id(prefix: &str, domain: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"stet.dsh.import.id.v1");
    hasher.update([0]);
    hasher.update(domain.as_bytes());
    hasher.update([0]);
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    format!("{prefix}_{}", hex::encode(&digest[..16]))
}

/// Strip a UTF-8 BOM, normalise CRLF, and trim outer whitespace. Both the content hash and the
/// stored nodes are computed over this form.
fn normalize_text(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.replace("\r\n", "\n").trim().to_string()
}

/// Hex SHA-256 of the normalised text; stored as `source_meta_json.content_hash`.
fn content_hash(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Paragraph nodes split on blank lines (a line that is empty or whitespace-only). A text without
/// a blank line is one paragraph, exactly like the host's `createPost` projection. Every node is a
/// `paragraph` with a deterministic id; node ids are unique per post.
fn paragraph_nodes(source_ref: &str, text: &str) -> Vec<NodeInput> {
    let mut nodes = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            flush_paragraph(&mut current, &mut nodes, source_ref);
        } else {
            current.push(line);
        }
    }
    flush_paragraph(&mut current, &mut nodes, source_ref);
    nodes
}

fn flush_paragraph(current: &mut Vec<&str>, nodes: &mut Vec<NodeInput>, source_ref: &str) {
    if current.is_empty() {
        return;
    }
    let ordinal = nodes.len() as i64;
    nodes.push(NodeInput {
        node_id: derived_id("n", "node", &format!("{source_ref}#{ordinal}")),
        ordinal,
        kind: NodeKind::Paragraph,
        text: current.join("\n"),
        attribution_json: "[]".to_string(),
    });
    current.clear();
}
