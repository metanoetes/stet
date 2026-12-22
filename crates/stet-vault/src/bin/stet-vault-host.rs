//! `stet-vault-host` — the Stet WP3 JSON-lines sidecar.
//!
//! The DSH Host plugin owns the vault key and one sidecar process. This binary owns exactly one
//! [`Vault`] (and therefore one SQLCipher connection / writer thread). Startup takes the database
//! path from `STET_VAULT_DB` and the 32-byte key as 64 hex characters from `STET_VAULT_KEY_HEX`;
//! the key is never accepted in argv.
//!
//! Protocol: each stdin line is `{ "id": n, "method": string, "params": {} }`. Each stdout line is
//! `{ "id": n, "ok": true, "value": ... }` or
//! `{ "id": n, "ok": false, "error": { "code": string, "message": string } }`. stdout is protocol
//! only; diagnostics and startup failures go to stderr. `shutdown` closes the vault and exits.
//!
//! The host mints ids and supplies the stored local human actor. `ingestPulse` stores the canonical
//! L0 batch and then deterministically derives closed Layer 2 bursts from the events the vault
//! holds, attaching the post's latest change transaction and an anchor that is live in the current
//! `post_nodes` projection. Drafts whose anchor is not live or that have no transaction stay
//! drafts; no burst row is written for them.
//!
//! `importDshTurn` is a Host-only RPC (never in the browser `STET_METHODS` allowlist): the DSH
//! session hook extracts a finished turn's visible prompt and response text and hands them to
//! `Vault::import_dsh_turn`, which writes the message pair and its structural Arrows in one
//! idempotent transaction.
//!
//! The retrieval reads `search`, `walk`, `buildContext` and `rebuildSearchIndex` (schema v7) are
//! agent/export surfaces: they only ever return posts that are neither pruned nor inside a
//! `vault_only` closure, and Arrows whose both endpoints are. They inject nothing; the context
//! packet is plain text for the caller to use.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use stet_vault::burst::{
    analyze, BurstEvent, BurstThresholds, CloseReason as BurstCloseReason, DiffSnapshot, L0Event,
};
use stet_vault::lineage::taste::NewTasteEvidence;
use stet_vault::lineage::{
    lineage_node_from_reply, parse_lineage_reply, ActiveClaim, ActiveModeRunner, ActiveProfile,
    CardDraft, LineageRequest, ReanalysisPolicy, RecipeContext, RunOutcome,
};
use stet_vault::store::context::{
    ContextParams, DEFAULT_CANDIDATES, DEFAULT_TOKEN_BUDGET, MAX_CANDIDATES, MAX_EXPANSION_DEPTH,
    MAX_TOKEN_BUDGET, MIN_TOKEN_BUDGET,
};
use stet_vault::store::walk::{
    WalkDirection, WalkParams, DEFAULT_WALK_DEGREE, DEFAULT_WALK_DEPTH, DEFAULT_WALK_EDGE_TYPES,
    DEFAULT_WALK_NODES, MAX_WALK_DEGREE, MAX_WALK_DEPTH, MAX_WALK_NODES,
};
use stet_vault::store::{
    ActorKind, ApplyMarginCard, BurstRow, CloseReason, DshTurnImport, EdgeStatus, EdgeVoteTally,
    EdgeWalkTally, Key, MarginCard, MarginCardStatus, NewActor, NewBurst, NewChange, NewEdge,
    NewMarginCard, NewPost, NewPulseBatch, NodeInput, NodeKind, Post, PostEdge, PostNode,
    StoreError, Vault, Visibility, DSH_BOARD,
};

const LOCAL_ACTOR_LABEL: &str = "Stet local author";
const LOCAL_BOT_ACTOR_LABEL: &str = "Stet Arrow agent";
const DEFAULT_BOARD: &str = "stet";
const HOST_CHANGE_SCHEMA: &str = "stet.host.change.v1";

struct ActiveModeState {
    runner: ActiveModeRunner,
    pending: HashMap<String, ActiveClaim>,
    lineage_pending: HashMap<String, LineageRequest>,
}

fn hydrate_active_mode(vault: &Vault) -> Result<ActiveModeState, StoreError> {
    let mut runner = ActiveModeRunner::new(ActiveProfile::Summoned);
    for post in vault.list_posts()? {
        match vault.list_margin_cards(&post.post_id) {
            Ok(cards) => {
                for card in cards {
                    runner.observe_persistent_card(
                        &card.card_id,
                        &card.post_id,
                        card.created_at,
                        card.status == MarginCardStatus::Proposed,
                    );
                }
            }
            Err(StoreError::VaultOnly(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(ActiveModeState {
        runner,
        pending: HashMap::new(),
        lineage_pending: HashMap::new(),
    })
}

static FALLBACK_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A protocol-visible failure: a stable machine code plus a message that never contains the key.
#[derive(Debug)]
struct HostError {
    code: &'static str,
    message: String,
}

impl HostError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        HostError {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        HostError::new("invalid_params", message)
    }
}

impl From<StoreError> for HostError {
    fn from(error: StoreError) -> Self {
        let code = match &error {
            StoreError::PostNotFound(_) => "post_not_found",
            StoreError::ActorNotFound(_) => "actor_not_found",
            StoreError::EdgeNotFound(_) => "edge_not_found",
            StoreError::ChangeNotFound(_) => "change_not_found",
            StoreError::InvalidPulse(_) => "invalid_pulse",
            StoreError::PulseSequenceOutOfOrder { .. } => "pulse_sequence",
            StoreError::PulseSessionPostMismatch { .. } => "pulse_session_mismatch",
            StoreError::InvalidInput(_) => "invalid_input",
            StoreError::StaleBase { .. } => "stale_base",
            StoreError::DuplicateChange { .. } => "duplicate_change",
            StoreError::VaultOnly(_) => "vault_only",
            // The vault already holds a different or half version of the DSH turn being
            // imported; nothing was written.
            StoreError::DshImportConflict { .. } => "import_conflict",
            // Graph invariants are decided by the store inside the writer transaction; the host
            // only forwards the code the Stet UI and the DSH tools already know.
            StoreError::EdgeConflict(_) => "edge_conflict",
            StoreError::EdgeTypeRejected(_) => "invalid_input",
            StoreError::ReparentRequiresHuman
            | StoreError::VisibilityRequiresHuman
            | StoreError::BotCannotAuthorChange
            | StoreError::BotEdgeStatusForbidden { .. }
            | StoreError::BotCannotChangeEdgeStatus
            | StoreError::BotSnapshotRequiresBot
            | StoreError::BotSnapshotAuthorMismatch(_)
            | StoreError::BotSnapshotNotFirst { .. } => "forbidden",
            StoreError::WrongKey
            | StoreError::NotSqlcipher
            | StoreError::FtsUnavailable
            | StoreError::KeyLength
            | StoreError::InvalidKeyHex
            | StoreError::SchemaVersion { .. }
            | StoreError::UnversionedSchema
            | StoreError::SchemaIncomplete(_)
            | StoreError::MigrationBlocked { .. }
            | StoreError::Pragma { .. } => "vault_error",
            StoreError::QueueClosed | StoreError::WriterPanicked => "vault_closed",
            StoreError::TxPostMismatch { .. } | StoreError::BurstSnapshotMismatch { .. } => {
                "store_error"
            }
            StoreError::Sqlite(_) | StoreError::Internal(_) | StoreError::InvalidStoredValue(_) => {
                "store_error"
            }
        };
        HostError::new(code, error.to_string())
    }
}

fn main() {
    if let Err(message) = run() {
        // Diagnostics only: never write anything but protocol frames to stdout.
        eprintln!("stet-vault-host: {message}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let db_path = env::var("STET_VAULT_DB").map_err(|_| "STET_VAULT_DB is required".to_string())?;
    if db_path.trim().is_empty() {
        return Err("STET_VAULT_DB must be a non-empty path".to_string());
    }
    let key_hex =
        env::var("STET_VAULT_KEY_HEX").map_err(|_| "STET_VAULT_KEY_HEX is required".to_string())?;
    let key = Key::from_hex(key_hex.trim())
        .map_err(|error| format!("invalid STET_VAULT_KEY_HEX: {error}"))?;

    let vault =
        Vault::open(&db_path, key).map_err(|error| format!("cannot open vault: {error}"))?;
    let actor = ensure_local_actor(&vault, &key_hex)
        .map_err(|error| format!("cannot ensure the local human actor: {}", error.message))?;
    let actor_hex = hex::encode(actor);
    let mut active = hydrate_active_mode(&vault)
        .map_err(|error| format!("cannot hydrate active-mode guardrails: {error}"))?;

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());
    let mut line = String::new();

    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("reading stdin failed: {error}"))?;
        if read == 0 {
            break;
        }
        if line.trim().is_empty() {
            continue;
        }

        let (response, shutdown) =
            handle_request_line(&line, &vault, &actor, &actor_hex, &mut active);
        let text = serde_json::to_string(&response)
            .map_err(|error| format!("serializing a response failed: {error}"))?;
        if writeln!(writer, "{text}").is_err() || writer.flush().is_err() {
            // The host went away; nothing left to answer.
            break;
        }
        if shutdown {
            break;
        }
    }

    vault
        .close()
        .map_err(|error| format!("closing the vault failed: {error}"))?;
    Ok(())
}

fn handle_request_line(
    line: &str,
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    active: &mut ActiveModeState,
) -> (Value, bool) {
    let request: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(error) => {
            return (
                error_envelope(
                    Value::Null,
                    "invalid_json",
                    &format!("invalid JSON: {error}"),
                ),
                false,
            )
        }
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(object) = request.as_object() else {
        return (
            error_envelope(
                id,
                "invalid_request",
                "a request must be a JSON object with method and params",
            ),
            false,
        );
    };
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return (
            error_envelope(id, "invalid_request", "request.method must be a string"),
            false,
        );
    };
    let params = match object.get("params") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value) => value.clone(),
    };

    match dispatch(method, &params, vault, actor, actor_hex, active) {
        Ok(value) => {
            let shutdown = method == "shutdown";
            (json!({"id": id, "ok": true, "value": value}), shutdown)
        }
        Err(error) => (
            json!({
                "id": id,
                "ok": false,
                "error": {"code": error.code, "message": error.message}
            }),
            false,
        ),
    }
}

fn error_envelope(id: Value, code: &str, message: &str) -> Value {
    json!({
        "id": id,
        "ok": false,
        "error": {"code": code, "message": message}
    })
}

fn dispatch(
    method: &str,
    params: &Value,
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    active: &mut ActiveModeState,
) -> Result<Value, HostError> {
    let object = params
        .as_object()
        .ok_or_else(|| HostError::invalid("params must be a JSON object"))?;
    match method {
        "ping" => Ok(json!({"pong": true})),
        "state" => state(vault, actor, actor_hex, active.runner.profile()),
        "agentState" => agent_state(vault, actor, actor_hex, active.runner.profile()),
        "createPost" => create_post(vault, actor, actor_hex, object),
        "createEdge" => create_edge(vault, actor, actor_hex, object),
        "proposeEdge" => propose_edge(vault, actor, actor_hex, object),
        "setEdgeStatus" => set_edge_status(vault, actor, object),
        "voteEdge" => vote_edge(vault, actor, object),
        "recordEdgeWalk" => record_edge_walk(vault, actor, object),
        "updatePost" => update_post(vault, actor, actor_hex, object),
        "acceptMarginCard" => {
            let result = accept_margin_card(vault, actor, object)?;
            if let Some(card_id) = object.get("card_id").and_then(Value::as_str) {
                active.runner.mark_persistent_card_resolved(card_id, false);
            }
            Ok(result)
        }
        "dismissMarginCard" => {
            let result = dismiss_margin_card(vault, actor, object)?;
            if let Some(card_id) = object.get("card_id").and_then(Value::as_str) {
                active.runner.mark_persistent_card_resolved(card_id, true);
            }
            Ok(result)
        }
        "setActiveProfile" => set_active_profile(active, object),
        "activePrepare" => active_prepare(vault, active, object),
        "activeAdvanceGate" => active_advance_gate(vault, active, object),
        "activeCommitDraft" => active_commit_draft(vault, actor, active, object),
        "activeAbort" => active_abort(active, object),
        "lineagePrepare" => lineage_prepare(vault, active, object),
        "lineageCommit" => lineage_commit(vault, active, object),
        "lineageAbort" => lineage_abort(active, object),
        "cueTurn" => cue_turn(vault, actor, actor_hex, object),
        "prunePost" => prune_post(vault, actor, object),
        "ingestPulse" => ingest_pulse(vault, object),
        "importDshTurn" => import_dsh_turn(vault, actor, object),
        "reanalyzeTaste" => reanalyze_taste(vault, object),
        "search" => search(vault, object),
        "walk" => walk(vault, actor, object),
        "buildContext" => build_context(vault, object),
        "rebuildSearchIndex" => rebuild_search_index(vault),
        "shutdown" => Ok(json!({"shutdown": true})),
        other => Err(HostError::new(
            "unknown_method",
            format!("unknown method: {other}"),
        )),
    }
}

// ---- local human actor -------------------------------------------------------------------------

/// Return the stored local human author, creating one on a fresh vault.
///
/// The pubkey is stable because it is a row in `actors`; this function only derives a candidate
/// when no human exists yet. The MVP has no secp256k1 dependency here, so the candidate is a
/// domain-separated 32-byte identity derived from the vault key, not a curve-verified pubkey.
fn ensure_local_actor(vault: &Vault, key_hex: &str) -> Result<[u8; 32], HostError> {
    let actors = vault.list_actors()?;
    if let Some(actor) = actors
        .iter()
        .find(|actor| actor.kind == ActorKind::Human && actor.label == LOCAL_ACTOR_LABEL)
    {
        return Ok(actor.pubkey);
    }
    if let Some(actor) = actors.iter().find(|actor| actor.kind == ActorKind::Human) {
        return Ok(actor.pubkey);
    }

    let mut pubkey: Option<[u8; 32]> = None;
    for attempt in 0..64_u32 {
        let mut hasher = Sha256::new();
        hasher.update(b"stet.local-human.actor.v1");
        hasher.update(key_hex.trim().as_bytes());
        hasher.update(attempt.to_be_bytes());
        let candidate: [u8; 32] = hasher.finalize().into();
        if vault.get_actor(&candidate)?.is_none() {
            pubkey = Some(candidate);
            break;
        }
    }
    let pubkey = pubkey.ok_or_else(|| {
        HostError::new(
            "actor_unavailable",
            "could not derive an unused local human actor pubkey",
        )
    })?;

    vault.create_actor(NewActor {
        pubkey,
        kind: ActorKind::Human,
        label: LOCAL_ACTOR_LABEL.to_string(),
        parent_pubkey: None,
        created_at: now_ms(),
    })?;
    Ok(pubkey)
}

/// Return the local bot actor under the human author, creating it lazily.
///
/// `Vault::create_edge` uses the author's stored kind to decide standing: a bot-authored
/// row can only be `proposed`. The DSH proposal tool therefore never borrows the human
/// actor of the UI.
fn ensure_local_bot_actor(vault: &Vault, parent: &[u8; 32]) -> Result<[u8; 32], HostError> {
    if let Some(actor) = vault
        .list_actors()?
        .into_iter()
        .find(|actor| actor.kind == ActorKind::Bot && actor.parent_pubkey == Some(*parent))
    {
        return Ok(actor.pubkey);
    }

    let mut pubkey: Option<[u8; 32]> = None;
    for attempt in 0..64_u32 {
        let mut hasher = Sha256::new();
        hasher.update(b"stet.local-arrow-bot.actor.v1");
        hasher.update(parent);
        hasher.update(attempt.to_be_bytes());
        let candidate: [u8; 32] = hasher.finalize().into();
        if vault.get_actor(&candidate)?.is_none() {
            pubkey = Some(candidate);
            break;
        }
    }
    let pubkey = pubkey.ok_or_else(|| {
        HostError::new(
            "actor_unavailable",
            "could not derive an unused local bot actor pubkey",
        )
    })?;

    vault.create_actor(NewActor {
        pubkey,
        kind: ActorKind::Bot,
        label: LOCAL_BOT_ACTOR_LABEL.to_string(),
        parent_pubkey: Some(*parent),
        created_at: now_ms(),
    })?;
    Ok(pubkey)
}

/// Run the deterministic full-corpus taste pass where the schedule policy says due.
///
/// With no `scope`, checks global, every project board, and every document. With `scope`, also pass
/// `scope_ref` (global needs an empty ref, project a board, document a post id). The default
/// enumeration skips the DSH import board (`DSH_BOARD`), which the global corpus also excludes;
/// an explicit scope still reaches it. `manual: true` re-checks the same scopes immediately (an
/// unchanged profile returns its existing immutable snapshot). This method never calls a model.
fn reanalyze_taste(vault: &Vault, params: &Map<String, Value>) -> Result<Value, HostError> {
    let manual = match params.get("manual") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(HostError::invalid("params.manual must be a boolean")),
    };
    let chosen_scope = match params.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.as_str()),
        Some(_) => return Err(HostError::invalid("params.scope must be a string")),
    };
    let scopes: Vec<(String, String)> = if let Some(scope) = chosen_scope {
        let scope_ref = match params.get("scope_ref") {
            None | Some(Value::Null) if scope == "global" => String::new(),
            Some(Value::String(value)) => value.clone(),
            None | Some(Value::Null) => {
                return Err(HostError::invalid(
                    "params.scope_ref is required for non-global scopes",
                ))
            }
            Some(_) => return Err(HostError::invalid("params.scope_ref must be a string")),
        };
        vec![(scope.to_string(), scope_ref)]
    } else {
        // The routine pass skips the DSH import board: imported prompts and responses are the
        // model's conversation, not the author's writing. An explicit `scope`/`scope_ref` still
        // analyses that board or one of its documents on request.
        let posts = vault.list_posts()?;
        let posts: Vec<&Post> = posts
            .iter()
            .filter(|post| post.board != DSH_BOARD)
            .collect();
        let mut scopes = vec![("global".to_string(), String::new())];
        let boards: BTreeSet<String> = posts.iter().map(|post| post.board.clone()).collect();
        for board in boards {
            scopes.push(("project".to_string(), board));
        }
        for post in &posts {
            scopes.push(("document".to_string(), post.post_id.clone()));
        }
        scopes
    };

    let now = now_ms();
    let policy = ReanalysisPolicy::default();
    let mut snapshots = Vec::new();
    for (index, (scope, scope_ref)) in scopes.iter().enumerate() {
        let prefix = if manual { "manual" } else { "routine" };
        let snapshot_id = format!("taste-{prefix}-{now}-{index}");
        if let Some(snapshot) =
            vault.reanalyze_taste_if_due(scope, scope_ref, now, &snapshot_id, &policy, manual)?
        {
            snapshots.push(json!({
                "scope": snapshot.scope,
                "scope_ref": snapshot.scope_ref,
                "snapshot_id": snapshot.snapshot_id,
                "corpus_watermark": snapshot.corpus_watermark,
                "created_at": snapshot.created_at
            }));
        }
    }
    Ok(json!({
        "checked": scopes.len(),
        "manual": manual,
        "snapshots": snapshots
    }))
}

// ---- active mode ------------------------------------------------------------------------------

fn required_i64(object: &Map<String, Value>, key: &str) -> Result<i64, HostError> {
    object
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| HostError::invalid(format!("params.{key} must be an integer")))
}

fn active_outcome_json(outcome: &RunOutcome) -> Value {
    match outcome {
        RunOutcome::NoCandidate => json!({"outcome": "no_candidate"}),
        RunOutcome::InFlight => json!({"outcome": "in_flight"}),
        RunOutcome::AlreadyClaimed { recipe } => {
            json!({"outcome": "already_claimed", "recipe": recipe.as_str()})
        }
        RunOutcome::Muted => json!({"outcome": "muted"}),
        RunOutcome::OverBudget => json!({"outcome": "over_budget"}),
        RunOutcome::Cooldown => json!({"outcome": "cooldown"}),
        RunOutcome::GateNoOp { recipe, reason } => {
            json!({"outcome": "gate_no_op", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::GateFailed { recipe, reason } => {
            json!({"outcome": "gate_failed", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::GateRejected { recipe, reason } => {
            json!({"outcome": "gate_rejected", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::StaleTx { recipe } => {
            json!({"outcome": "stale_tx", "recipe": recipe.as_str()})
        }
        RunOutcome::DraftNoOp { recipe, reason } => {
            json!({"outcome": "draft_no_op", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::DraftFailed { recipe, reason } => {
            json!({"outcome": "draft_failed", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::DraftRejected { recipe, reason } => {
            json!({"outcome": "draft_rejected", "recipe": recipe.as_str(), "reason": reason})
        }
        RunOutcome::Proposed { recipe, card_id } => {
            json!({"outcome": "proposed", "recipe": recipe.as_str(), "card_id": card_id})
        }
    }
}

fn active_claim_json(claim: &ActiveClaim) -> Value {
    json!({
        "post_id": claim.post_id,
        "node_id": claim.node_id,
        "burst_id": claim.burst_id,
        "tx_id": claim.tx_id,
        "recipe": claim.recipe.as_str(),
        "profile": claim.profile.as_str(),
        "target_text": claim.target_text,
        "allowed_lineage_ids": claim.allowed_lineage_ids.iter().collect::<Vec<_>>(),
        "allowed_burst_ids": claim.allowed_burst_ids.iter().collect::<Vec<_>>()
    })
}

fn card_draft_json(draft: &CardDraft) -> Value {
    let diff = draft
        .diff
        .as_ref()
        .map(|diff| json!({"from": diff.from, "to": diff.to}));
    json!({
        "kind": draft.kind.as_str(),
        "target_node_id": draft.target_node_id,
        "body": draft.body,
        "diff": diff,
        "rationale": draft.rationale,
        "evidence": {
            "lineage_ids": draft.lineage_ids,
            "burst_ids": draft.burst_ids
        }
    })
}

/// Build the deterministic runner input from the stored burst and current post projection.
///
/// The exporter gate runs before any body text is read. Facts not yet produced by a live worker
/// stay conservative: no synthetic length history, pinned-trait, or cut-restoration claims. The
/// browser hardware clock has no shared origin with the host, so silence is conservatively measured
/// from the burst's persisted `created_at` (which is no earlier than its true end): the host adds
/// only elapsed wall time since storage. A post-ingest recheck after 20 s can therefore satisfy the
/// stall threshold without ever claiming more silence than actually occurred.
fn active_recipe_context(
    vault: &Vault,
    post_id: &str,
    burst_id: i64,
    now_wall_ms: i64,
) -> Result<RecipeContext, HostError> {
    let post = vault.get_post_for_export(post_id)?;
    let bursts = vault.list_bursts(post_id)?;
    let row = bursts
        .iter()
        .find(|burst| burst.burst_id == burst_id)
        .ok_or_else(|| {
            HostError::new(
                "burst_not_found",
                format!("burst {burst_id} not found on post {post_id}"),
            )
        })?;
    let snapshot: DiffSnapshot = serde_json::from_str(&row.snapshot_json).map_err(|error| {
        HostError::new(
            "store_error",
            format!("stored burst snapshot is unreadable: {error}"),
        )
    })?;
    let nodes = vault.list_nodes(post_id)?;
    let latest_tx = vault
        .list_changes(post_id, None)?
        .last()
        .map(|change| change.tx_id)
        .unwrap_or(0);
    let mut context = RecipeContext::new(post_id, &row.node_id, &snapshot);
    context.current_text = nodes
        .iter()
        .find(|node| node.node_id == row.node_id)
        .map(|node| node.text.clone());
    context.current_tx_id = latest_tx;
    context.lineage = vault.list_lineage_nodes(post_id)?;
    context.now_ms = now_wall_ms;
    let elapsed_ms = now_wall_ms.saturating_sub(row.created_at).max(0) as u64;
    context.now_hw_us = snapshot
        .t_end_hw_us
        .saturating_add(elapsed_ms.saturating_mul(1_000));
    context.is_last_burst_on_node = bursts
        .iter()
        .filter(|burst| burst.node_id == row.node_id)
        .max_by_key(|burst| burst.burst_id)
        .is_some_and(|burst| burst.burst_id == burst_id);
    context.edited_since_burst = latest_tx > row.tx_last;
    context.stall_at_end = nodes.last().is_some_and(|node| node.node_id == row.node_id);
    context.profile_readable = vault.latest_taste_snapshot("global", "")?.is_some()
        || vault
            .latest_taste_snapshot("project", &post.board)?
            .is_some()
        || vault.latest_taste_snapshot("document", post_id)?.is_some();
    Ok(context)
}

fn active_current_target(
    vault: &Vault,
    post_id: &str,
    node_id: &str,
) -> Result<(i64, Option<String>), HostError> {
    let latest_tx = vault
        .list_changes(post_id, None)?
        .last()
        .map(|change| change.tx_id)
        .unwrap_or(0);
    let text = vault
        .list_nodes(post_id)?
        .into_iter()
        .find(|node| node.node_id == node_id)
        .map(|node| node.text);
    Ok((latest_tx, text))
}

fn set_active_profile(
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let name = required_string(params, "profile")?;
    let profile = ActiveProfile::parse(name).ok_or_else(|| {
        HostError::invalid("params.profile must be summoned, drafting, or revising")
    })?;
    active.runner.set_profile(profile);
    Ok(json!({"active_profile": profile.as_str()}))
}

fn active_prepare(
    vault: &Vault,
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let post_id = required_string(params, "post_id")?;
    let burst_id = required_i64(params, "burst_id")?;
    let context = active_recipe_context(vault, post_id, burst_id, now_ms())?;
    let current = (context.current_tx_id, context.current_text.clone());
    match active.runner.prepare_automatic(&context, current) {
        Ok(claim) => {
            let token = mint_id("ac");
            active.pending.insert(token.clone(), claim.clone());
            Ok(json!({
                "claimed": true,
                "claim_token": token,
                "claim": active_claim_json(&claim)
            }))
        }
        Err(outcome) => Ok(json!({
            "claimed": false,
            "outcome": active_outcome_json(&outcome)
        })),
    }
}

fn active_phase_reply(params: &Map<String, Value>) -> Result<Result<String, String>, HostError> {
    let raw_reply = match params.get("raw_reply") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => return Err(HostError::invalid("params.raw_reply must be a string")),
    };
    let transport_error = match params.get("transport_error") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(HostError::invalid(
                "params.transport_error must be a string",
            ))
        }
    };
    match (raw_reply, transport_error) {
        (Some(reply), None) => Ok(Ok(reply)),
        (None, Some(error)) => Ok(Err(error)),
        _ => Err(HostError::invalid(
            "exactly one of params.raw_reply or params.transport_error is required",
        )),
    }
}

fn active_advance_gate(
    vault: &Vault,
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let token = required_string(params, "claim_token")?;
    let post_id = required_string(params, "post_id")?;
    let Some(claim) = active.pending.get(token).cloned() else {
        return Ok(json!({
            "proceed": false,
            "outcome": {"outcome": "unknown_claim"}
        }));
    };
    if claim.post_id != post_id {
        return Err(HostError::invalid(
            "params.claim_token belongs to a different post",
        ));
    }
    let reply = active_phase_reply(params)?;
    let current = active_current_target(vault, &claim.post_id, &claim.node_id)?;
    let gate = reply.as_ref().map(String::as_str).map_err(String::as_str);
    match active.runner.complete_gate(&claim, gate, current) {
        Ok(card) => Ok(json!({
            "proceed": true,
            "gate_card": card_draft_json(&card)
        })),
        Err(outcome) => {
            let keep_pending = matches!(outcome, RunOutcome::InFlight);
            if !keep_pending {
                active.pending.remove(token);
            }
            Ok(json!({
                "proceed": false,
                "outcome": active_outcome_json(&outcome)
            }))
        }
    }
}

fn active_commit_draft(
    vault: &Vault,
    actor: &[u8; 32],
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let token = required_string(params, "claim_token")?;
    let post_id = required_string(params, "post_id")?;
    let Some(claim) = active.pending.get(token).cloned() else {
        return Ok(json!({
            "committed": false,
            "outcome": {"outcome": "unknown_claim"}
        }));
    };
    if claim.post_id != post_id {
        return Err(HostError::invalid(
            "params.claim_token belongs to a different post",
        ));
    }
    active.pending.remove(token);
    let reply = active_phase_reply(params)?;
    let current = active_current_target(vault, &claim.post_id, &claim.node_id)?;
    let draft_reply = reply.as_ref().map(String::as_str).map_err(String::as_str);
    let outcome = active.runner.complete_draft(&claim, draft_reply, current);
    let (recipe, runner_card_id) = match outcome {
        RunOutcome::Proposed { recipe, card_id } => (recipe, card_id),
        other => {
            return Ok(json!({
                "committed": false,
                "outcome": active_outcome_json(&other)
            }))
        }
    };
    let draft = active
        .runner
        .card_draft(runner_card_id)
        .cloned()
        .ok_or_else(|| {
            HostError::new(
                "internal",
                "runner proposed a card without a readable draft",
            )
        })?;
    let bot = ensure_local_bot_actor(vault, actor)?;
    let external_id = mint_id("mc");
    vault.add_margin_card(NewMarginCard {
        card_id: external_id.clone(),
        post_id: claim.post_id.clone(),
        target_node_id: claim.node_id.clone(),
        author_pubkey: bot,
        recipe: recipe.as_str().to_string(),
        kind: draft.kind.as_str().to_string(),
        body: draft.body.clone(),
        diff_from: draft.diff.as_ref().map(|diff| diff.from.clone()),
        diff_to: draft.diff.as_ref().map(|diff| diff.to.clone()),
        rationale: draft.rationale.clone(),
        evidence_json: json!({
            "lineage_ids": draft.lineage_ids,
            "burst_ids": draft.burst_ids
        })
        .to_string(),
        created_at: claim.now_ms,
    })?;
    active
        .runner
        .link_persistent_card(runner_card_id, &external_id);
    let card = vault
        .get_margin_card(&external_id)?
        .ok_or_else(|| HostError::new("internal", "persisted margin card is unreadable"))?;
    Ok(json!({"committed": true, "card": margin_card_json(&card)}))
}

fn active_abort(
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let token = required_string(params, "claim_token")?;
    let post_id = required_string(params, "post_id")?;
    let Some(claim) = active.pending.get(token).cloned() else {
        return Ok(json!({"aborted": false}));
    };
    if claim.post_id != post_id {
        return Err(HostError::invalid(
            "params.claim_token belongs to a different post",
        ));
    }
    active.pending.remove(token);
    Ok(json!({"aborted": active.runner.abort_claim(&claim)}))
}

fn lineage_prepare(
    vault: &Vault,
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let post_id = required_string(params, "post_id")?;
    let burst_id = required_i64(params, "burst_id")?;
    vault.get_post_for_export(post_id)?;
    let bursts = vault.list_bursts(post_id)?;
    let row = bursts
        .iter()
        .find(|burst| burst.burst_id == burst_id)
        .ok_or_else(|| {
            HostError::new(
                "burst_not_found",
                format!("burst {burst_id} not found on post {post_id}"),
            )
        })?;
    if !row.high_friction {
        return Ok(json!({"eligible": false, "reason": "not_high_friction"}));
    }
    if vault
        .list_lineage_nodes(post_id)?
        .iter()
        .any(|row| row.burst_id == burst_id)
    {
        return Ok(json!({"eligible": false, "reason": "already_classified"}));
    }
    let mut before: Option<String> = None;
    let mut after: Option<String> = None;
    for change in vault.list_changes(post_id, None)? {
        if change.tx_id < row.tx_first || change.tx_id > row.tx_last {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&change.change_bytes) else {
            continue;
        };
        let Some(edits) = value.get("lineage_edits").and_then(Value::as_array) else {
            continue;
        };
        for edit in edits {
            if edit.get("node_id").and_then(Value::as_str) != Some(row.node_id.as_str()) {
                continue;
            }
            let (Some(edit_before), Some(edit_after)) = (
                edit.get("before_text").and_then(Value::as_str),
                edit.get("after_text").and_then(Value::as_str),
            ) else {
                continue;
            };
            if before.is_none() {
                before = Some(edit_before.to_string());
            }
            after = Some(edit_after.to_string());
        }
    }
    let (Some(before_text), Some(after_text)) = (before, after) else {
        return Ok(json!({"eligible": false, "reason": "no_edit_text"}));
    };
    if before_text == after_text {
        return Ok(json!({"eligible": false, "reason": "unchanged_text"}));
    }
    let request = LineageRequest {
        post_id: post_id.to_string(),
        node_id: row.node_id.clone(),
        burst_id,
        tx_id: row.tx_last,
        before_text,
        after_text,
        burst_json: row.snapshot_json.clone(),
    };
    let token = mint_id("lc");
    active
        .lineage_pending
        .insert(token.clone(), request.clone());
    Ok(json!({
        "eligible": true,
        "token": token,
        "request": request
    }))
}

fn lineage_commit(
    vault: &Vault,
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let token = required_string(params, "token")?;
    let Some(request) = active.lineage_pending.remove(token) else {
        return Ok(json!({"stored": false, "outcome": "unknown_claim"}));
    };
    let reply = active_phase_reply(params)?;
    let raw = match reply {
        Ok(raw) => raw,
        Err(reason) => {
            return Ok(json!({
                "stored": false,
                "outcome": "transport_error",
                "reason": reason
            }))
        }
    };
    let judgement = match parse_lineage_reply(&raw) {
        Ok(Some(judgement)) => judgement,
        Ok(None) => return Ok(json!({"stored": false, "outcome": "no_op"})),
        Err(error) => {
            return Ok(json!({
                "stored": false,
                "outcome": "rejected",
                "reason": error.to_string()
            }))
        }
    };
    let lineage_id = mint_id("l");
    let Some(node) =
        lineage_node_from_reply(&request, Some(judgement), lineage_id.clone(), now_ms())
    else {
        return Ok(json!({"stored": false, "outcome": "no_op"}));
    };
    vault.add_lineage_node(node)?;
    Ok(json!({
        "stored": true,
        "outcome": "stored",
        "lineage_id": lineage_id
    }))
}

fn lineage_abort(
    active: &mut ActiveModeState,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let token = required_string(params, "token")?;
    Ok(json!({"aborted": active.lineage_pending.remove(token).is_some()}))
}

// ---- state -------------------------------------------------------------------------------------

fn state(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    profile: ActiveProfile,
) -> Result<Value, HostError> {
    let mut posts = Vec::new();
    let mut bursts: Vec<BurstRow> = Vec::new();
    let mut cards: Vec<MarginCard> = Vec::new();
    for post in vault.list_posts()? {
        posts.push(post_json(vault, &post)?);
        bursts.extend(vault.list_bursts(&post.post_id)?);
        match vault.list_margin_cards(&post.post_id) {
            Ok(mut rows) => cards.append(&mut rows),
            Err(StoreError::VaultOnly(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    bursts.sort_by_key(|burst| burst.burst_id);
    cards.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.card_id.cmp(&right.card_id))
    });

    let edges: Vec<Value> = vault
        .list_edges()?
        .iter()
        .map(|edge| edge_json_with_stats(vault, actor, edge))
        .collect::<Result<Vec<_>, _>>()?;
    let bursts: Vec<Value> = bursts.iter().map(burst_json).collect();
    let cards: Vec<Value> = cards.iter().map(margin_card_json).collect();

    Ok(json!({
        "author_pubkey": actor_hex,
        "active_profile": profile.as_str(),
        "posts": posts,
        "edges": edges,
        "bursts": bursts,
        "cards": cards
    }))
}

/// The agent-facing projection of [`state`]: the same `posts` / `edges` shapes, but only rows the
/// store's export gate releases.
///
/// `state` is the local human UI's view and shows everything, including posts inside a recursive
/// `vault_only` closure and pruned posts. A model must never see those, so the DSH read tools
/// (`stet_posts`, `stet_arrows`) call this method instead: posts come from
/// `Vault::list_posts_for_export` (no private closure, nothing pruned) and Arrows from
/// `Vault::list_edges_for_export` (dropped when either endpoint is hidden). Bursts and margin
/// cards are not part of the agent surface and are omitted.
fn agent_state(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    profile: ActiveProfile,
) -> Result<Value, HostError> {
    let posts: Vec<Value> = vault
        .list_posts_for_export()?
        .iter()
        .map(|post| post_json(vault, post))
        .collect::<Result<Vec<_>, _>>()?;
    let edges: Vec<Value> = vault
        .list_edges_for_export()?
        .iter()
        .map(|edge| edge_json_with_stats(vault, actor, edge))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "author_pubkey": actor_hex,
        "active_profile": profile.as_str(),
        "posts": posts,
        "edges": edges
    }))
}

fn post_json(vault: &Vault, post: &Post) -> Result<Value, HostError> {
    let changes = vault.list_changes(&post.post_id, None)?;
    let tx_id = changes.last().map(|change| change.tx_id);
    let nodes: Vec<Value> = vault
        .list_nodes(&post.post_id)?
        .iter()
        .map(|node| {
            json!({
                "node_id": node.node_id,
                "ordinal": node.ordinal,
                "kind": node.kind.as_str(),
                "text": node.text,
                "attribution_json": node.attribution_json,
                "tx_id": node.tx_id
            })
        })
        .collect();

    Ok(json!({
        "post_id": post.post_id,
        "parent_post_id": post.parent_post_id,
        "board": post.board,
        "visibility": post.visibility.as_str(),
        "vault_only": post.vault_only,
        "created_at": post.created_at,
        "author_pubkey": hex::encode(post.author_pubkey),
        "tx_id": tx_id,
        "role": post.role.as_str(),
        "canonical_key": post.canonical_key,
        "data_json": post.data_json,
        "source_ref": post.source_ref,
        "source_meta_json": post.source_meta_json,
        "nodes": nodes
    }))
}

fn edge_json(edge: &PostEdge, votes: &EdgeVoteTally, walks: &EdgeWalkTally) -> Value {
    json!({
        "edge_id": edge.edge_id,
        "source_post_id": edge.source_post_id,
        "target_post_id": edge.target_post_id,
        "edge_type": edge.edge_type,
        "author_pubkey": hex::encode(edge.author_pubkey),
        "rationale": edge.rationale,
        "status": edge.status.as_str(),
        "created_at": edge.created_at,
        "anchor_node_id": edge.anchor_node_id,
        "data_json": edge.data_json,
        "votes": {
            "up": votes.up,
            "down": votes.down,
            "score": votes.score,
            "mine": votes.mine
        },
        "walks": {
            "out": walks.outbound,
            "in": walks.inbound,
            "total": walks.total
        }
    })
}

fn edge_json_with_stats(
    vault: &Vault,
    viewer: &[u8; 32],
    edge: &PostEdge,
) -> Result<Value, HostError> {
    let votes = vault.edge_vote_tally(&edge.edge_id, viewer)?;
    let walks = vault.edge_walk_tally(&edge.edge_id)?;
    Ok(edge_json(edge, &votes, &walks))
}

fn burst_json(burst: &BurstRow) -> Value {
    json!({
        "burst_id": burst.burst_id,
        "post_id": burst.post_id,
        "node_id": burst.node_id,
        "tx_first": burst.tx_first,
        "tx_last": burst.tx_last,
        "t_start_hw_us": burst.t_start_hw_us,
        "t_end_hw_us": burst.t_end_hw_us,
        "close_reason": burst.close_reason.as_str(),
        "high_friction": burst.high_friction,
        "snapshot_json": burst.snapshot_json,
        "created_at": burst.created_at
    })
}

fn margin_card_json(card: &MarginCard) -> Value {
    let diff = match (&card.diff_from, &card.diff_to) {
        (Some(from), Some(to)) => json!({"from": from, "to": to}),
        _ => Value::Null,
    };
    let evidence = serde_json::from_str::<Value>(&card.evidence_json).unwrap_or(Value::Null);
    json!({
        "card_id": card.card_id,
        "post_id": card.post_id,
        "target_node_id": card.target_node_id,
        "author_pubkey": hex::encode(card.author_pubkey),
        "recipe": card.recipe,
        "kind": card.kind,
        "body": card.body,
        "diff": diff,
        "rationale": card.rationale,
        "evidence": evidence,
        "evidence_json": card.evidence_json,
        "status": card.status.as_str(),
        "created_at": card.created_at,
        "resolved_at": card.resolved_at,
        "resolved_by": card.resolved_by.map(hex::encode),
        "resolution_tx_id": card.resolution_tx_id
    })
}

// ---- mutations ---------------------------------------------------------------------------------

fn required_string<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, HostError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| HostError::invalid(format!("params.{key} must be a string")))
}

fn create_post(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let text = required_string(params, "text")?;
    let parent = match params.get("parent_post_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(parent_id)) => Some(vault.get_post(parent_id)?.ok_or_else(|| {
            HostError::new("post_not_found", format!("post not found: {parent_id}"))
        })?),
        Some(_) => {
            return Err(HostError::invalid(
                "params.parent_post_id must be a string or null",
            ))
        }
    };
    create_post_inner(vault, actor, actor_hex, parent.as_ref(), text, "createPost")
}

#[derive(Clone)]
struct EdgeSpec {
    source_post_id: String,
    target_post_id: String,
    edge_type: String,
    rationale: String,
    /// Optional source-side node anchor (stored verbatim; no foreign key).
    anchor_node_id: Option<String>,
    /// Serialized JSON object with the Arrow's evidence; `"{}"` when none was supplied.
    data_json: String,
}

/// `params.data_json`: absent or `null` means `{}`; otherwise it must be a JSON object, which is
/// serialized for the `post_edges.data_json` column.
fn optional_json_object(params: &Map<String, Value>, key: &str) -> Result<String, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok("{}".to_string()),
        Some(value @ Value::Object(_)) => serde_json::to_string(value).map_err(|error| {
            HostError::new(
                "internal",
                format!("serializing params.{key} failed: {error}"),
            )
        }),
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be a JSON object or null"
        ))),
    }
}

/// `params.anchor_node_id`: absent or `null` means no anchor; otherwise a non-blank node id.
fn optional_anchor_node_id(params: &Map<String, Value>) -> Result<Option<String>, HostError> {
    match params.get("anchor_node_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(anchor)) if !anchor.trim().is_empty() => Ok(Some(anchor.clone())),
        Some(Value::String(_)) => Err(HostError::invalid(
            "params.anchor_node_id must be a non-empty node id or null",
        )),
        Some(_) => Err(HostError::invalid(
            "params.anchor_node_id must be a string or null",
        )),
    }
}

fn parse_edge_spec(vault: &Vault, params: &Map<String, Value>) -> Result<EdgeSpec, HostError> {
    let source_post_id = required_string(params, "source_post_id")?;
    let target_post_id = required_string(params, "target_post_id")?;
    let edge_type = required_string(params, "edge_type")?.trim();
    let anchor_node_id = optional_anchor_node_id(params)?;
    let data_json = optional_json_object(params, "data_json")?;
    let rationale = match params.get("rationale") {
        None | Some(Value::Null) => "",
        Some(Value::String(value)) => value.as_str(),
        Some(_) => return Err(HostError::invalid("params.rationale must be a string")),
    };
    if source_post_id == target_post_id {
        return Err(HostError::invalid(
            "an edge needs a source and a different target",
        ));
    }
    if edge_type.is_empty() || edge_type.chars().count() > 64 {
        return Err(HostError::invalid(
            "params.edge_type must be 1 to 64 characters",
        ));
    }
    if vault.get_post(source_post_id)?.is_none() {
        return Err(HostError::new(
            "post_not_found",
            format!("post not found: {source_post_id}"),
        ));
    }
    if vault.get_post(target_post_id)?.is_none() {
        return Err(HostError::new(
            "post_not_found",
            format!("post not found: {target_post_id}"),
        ));
    }
    Ok(EdgeSpec {
        source_post_id: source_post_id.to_string(),
        target_post_id: target_post_id.to_string(),
        edge_type: edge_type.to_string(),
        rationale: rationale.to_string(),
        anchor_node_id,
        data_json,
    })
}

fn insert_edge(vault: &Vault, actor: &[u8; 32], spec: &EdgeSpec) -> Result<PostEdge, HostError> {
    let edge_id = mint_id("e");
    let now = now_ms();
    vault.create_edge(NewEdge {
        edge_id: edge_id.clone(),
        source_post_id: spec.source_post_id.clone(),
        target_post_id: spec.target_post_id.clone(),
        edge_type: spec.edge_type.clone(),
        author_pubkey: *actor,
        rationale: spec.rationale.clone(),
        status: None,
        anchor_node_id: spec.anchor_node_id.clone(),
        data_json: spec.data_json.clone(),
        created_at: now,
    })?;
    let edge = vault.get_edge(&edge_id)?.ok_or_else(|| {
        HostError::new(
            "internal",
            "create_edge acknowledged without a readable edge",
        )
    })?;
    Ok(edge)
}

/// Create a first-class human Arrow: a row in `post_edges` addressed by its own edge id.
///
/// Every graph rule is decided by [`Vault::create_edge`] inside the writer transaction, so this
/// function only parses params and checks that both posts exist for a friendly `post_not_found`:
/// `tag` is refused (`invalid_input`); one active Arrow per `(source, target, type, anchor)` slot;
/// one active `alias_of` / `next` / `starts` / `answers` per source; acyclic `subtag_of` (+ `alias_of`),
/// `next`, `answers`. A violation comes back as `edge_conflict` naming the Arrow to prune. Optional
/// `anchor_node_id` (node id or null) and `data_json` (JSON object or null) ride along and come back
/// on every edge read.
fn create_edge(
    vault: &Vault,
    actor: &[u8; 32],
    _actor_hex: &str,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let spec = parse_edge_spec(vault, params)?;
    let edge = insert_edge(vault, actor, &spec)?;
    edge_json_with_stats(vault, actor, &edge)
}

/// Create an Arrow as the local bot actor. The store therefore records it as `proposed`;
/// only a human action in the Stet UI can canonize or prune it.
///
/// The same store invariants apply (`edge_conflict`), and the store additionally refuses a bot
/// Arrow whose either endpoint lies inside a recursive `vault_only` closure (`vault_only`).
fn propose_edge(
    vault: &Vault,
    actor: &[u8; 32],
    _actor_hex: &str,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let spec = parse_edge_spec(vault, params)?;
    let bot = ensure_local_bot_actor(vault, actor)?;
    let edge = insert_edge(vault, &bot, &spec)?;
    edge_json_with_stats(vault, actor, &edge)
}

/// Set an Arrow's standing as the human actor. Pruning is always allowed; canonizing re-runs the
/// store's active-graph invariants (un-pruning an Arrow that would now collide, or re-activating
/// a `tag` row, is refused with `edge_conflict` / `invalid_input`).
fn set_edge_status(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let edge_id = required_string(params, "edge_id")?;
    let status = match required_string(params, "status")? {
        "canon" => EdgeStatus::Canon,
        "pruned" => EdgeStatus::Pruned,
        _ => {
            return Err(HostError::invalid(
                "params.status must be \"canon\" or \"pruned\"",
            ))
        }
    };
    if vault.get_edge(edge_id)?.is_none() {
        return Err(HostError::new(
            "edge_not_found",
            format!("edge not found: {edge_id}"),
        ));
    }
    vault.set_edge_status(edge_id, actor, status)?;
    let edge = vault
        .get_edge(edge_id)?
        .ok_or_else(|| HostError::new("edge_not_found", format!("edge not found: {edge_id}")))?;
    edge_json_with_stats(vault, actor, &edge)
}

fn vote_edge(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let edge_id = required_string(params, "edge_id")?;
    let value = params
        .get("value")
        .and_then(Value::as_i64)
        .ok_or_else(|| HostError::invalid("params.value must be an integer"))?;
    if !(-1..=1).contains(&value) {
        return Err(HostError::invalid("params.value must be -1, 0, or 1"));
    }
    vault.vote_edge(edge_id, actor, value, now_ms())?;
    let edge = vault
        .get_edge(edge_id)?
        .ok_or_else(|| HostError::new("edge_not_found", format!("edge not found: {edge_id}")))?;
    edge_json_with_stats(vault, actor, &edge)
}

fn record_edge_walk(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let edge_id = required_string(params, "edge_id")?;
    let direction = required_string(params, "direction")?;
    if direction != "out" && direction != "in" {
        return Err(HostError::invalid(
            "params.direction must be \"out\" or \"in\"",
        ));
    }
    vault.record_edge_walk(edge_id, actor, direction, now_ms())?;
    let edge = vault
        .get_edge(edge_id)?
        .ok_or_else(|| HostError::new("edge_not_found", format!("edge not found: {edge_id}")))?;
    edge_json_with_stats(vault, actor, &edge)
}

fn cue_turn(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let parent_id = required_string(params, "post_id")?;
    let parent = vault
        .get_post(parent_id)?
        .ok_or_else(|| HostError::new("post_not_found", format!("post not found: {parent_id}")))?;
    create_post_inner(vault, actor, actor_hex, Some(&parent), "", "cueTurn")
}

/// Per-node before/after text for a human edit. This is stored inside the opaque change JSON so a
/// later high-friction burst can be classified without reconstructing a historical node projection.
fn lineage_edits_from_nodes(before: &[PostNode], after: &[NodeInput]) -> Vec<Value> {
    let old_by_id: HashMap<&str, &PostNode> = before
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect();
    let new_ids: HashSet<&str> = after.iter().map(|node| node.node_id.as_str()).collect();
    let mut edits = Vec::new();
    for node in after {
        match old_by_id.get(node.node_id.as_str()) {
            Some(old) if old.text != node.text => edits.push(json!({
                "node_id": node.node_id,
                "before_text": old.text,
                "after_text": node.text
            })),
            None => edits.push(json!({
                "node_id": node.node_id,
                "before_text": "",
                "after_text": node.text
            })),
            Some(_) => {}
        }
    }
    for old in before {
        if !new_ids.contains(old.node_id.as_str()) {
            edits.push(json!({
                "node_id": old.node_id,
                "before_text": old.text,
                "after_text": ""
            }));
        }
    }
    edits
}

fn update_post(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let post_id = required_string(params, "post_id")?;
    if vault.get_post(post_id)?.is_none() {
        return Err(HostError::new(
            "post_not_found",
            format!("post not found: {post_id}"),
        ));
    }
    let text = required_string(params, "text")?;
    let base_tx_id =
        match params.get("base_tx_id") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_i64().ok_or_else(|| {
                HostError::invalid("params.base_tx_id must be an integer or null")
            })?),
        };
    let nodes = match params.get("nodes") {
        None | Some(Value::Null) => default_nodes(text),
        Some(Value::Array(items)) => parse_nodes(items)?,
        Some(_) => return Err(HostError::invalid("params.nodes must be an array")),
    };
    let before_nodes = vault.list_nodes(post_id)?;
    let lineage_edits = lineage_edits_from_nodes(&before_nodes, &nodes);
    let now = now_ms();
    let change_bytes = serde_json::to_vec(&json!({
        "schema": HOST_CHANGE_SCHEMA,
        "op": "updatePost",
        "post_id": post_id,
        "author_pubkey": actor_hex,
        "base_tx_id": base_tx_id,
        "text": text,
        "lineage_edits": lineage_edits,
        "created_at": now
    }))
    .map_err(|error| {
        HostError::new(
            "internal",
            format!("serializing change bytes failed: {error}"),
        )
    })?;
    let change_hash: [u8; 32] = Sha256::digest(&change_bytes).into();
    let heads = vec![hex::encode(change_hash)];
    let ack = vault.append_change(NewChange {
        post_id: post_id.to_string(),
        author_pubkey: *actor,
        change_hash,
        heads,
        change_bytes,
        created_at: now,
        base_tx_id,
        nodes: Some(nodes),
    })?;
    let tx_id = ack.tx_id().ok_or_else(|| {
        HostError::new(
            "internal",
            "append_change acknowledged without a committed tx_id",
        )
    })?;
    Ok(json!({"post_id": post_id, "tx_id": tx_id}))
}

fn proposed_margin_card(vault: &Vault, card_id: &str) -> Result<MarginCard, HostError> {
    let card = vault.get_margin_card(card_id)?.ok_or_else(|| {
        HostError::new(
            "card_not_found",
            format!("margin card not found: {card_id}"),
        )
    })?;
    if card.status != MarginCardStatus::Proposed {
        return Err(HostError::new(
            "card_not_proposed",
            format!("margin card {card_id} is {}", card.status.as_str()),
        ));
    }
    Ok(card)
}

fn record_card_taste_decision(
    vault: &Vault,
    card: &MarginCard,
    kind: &str,
    polarity: &str,
    origin: &str,
    tx_id: Option<i64>,
    now: i64,
) -> Result<(), HostError> {
    let evidence_id = format!("card-decision:{}:{kind}", card.card_id);
    if vault
        .list_taste_evidence()?
        .iter()
        .any(|row| row.evidence_id == evidence_id)
    {
        return Ok(());
    }
    let (post_id, node_id, tx_id) = match tx_id {
        Some(tx_id) => (
            Some(card.post_id.clone()),
            Some(card.target_node_id.clone()),
            Some(tx_id),
        ),
        None => (None, None, None),
    };
    vault.add_taste_evidence(NewTasteEvidence {
        evidence_id,
        kind: kind.to_string(),
        polarity: polarity.to_string(),
        scope: "document".to_string(),
        scope_ref: card.post_id.clone(),
        subject: format!("margin_card:{}", card.recipe),
        detail_json: json!({
            "card_id": card.card_id,
            "recipe": card.recipe,
            "kind": card.kind,
            "target_node_id": card.target_node_id
        })
        .to_string(),
        post_id,
        node_id,
        tx_id,
        origin: origin.to_string(),
        observed_at: now,
    })?;
    Ok(())
}

fn dismiss_margin_card(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let card_id = required_string(params, "card_id")?;
    let card = proposed_margin_card(vault, card_id)?;
    let now = now_ms();
    vault.resolve_margin_card(card_id, actor, MarginCardStatus::Dismissed, None, now)?;
    record_card_taste_decision(vault, &card, "rejection", "negative", "human", None, now)?;
    Ok(json!({"card_id": card.card_id, "status": "dismissed"}))
}

fn accept_margin_card(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let card_id = required_string(params, "card_id")?;
    let card = proposed_margin_card(vault, card_id)?;
    if card.kind != "inline_edit" {
        return Err(HostError::new(
            "card_not_actionable",
            "comment cards have no text to apply; dismiss them instead",
        ));
    }
    let from = card.diff_from.clone().ok_or_else(|| {
        HostError::new("card_not_actionable", "inline_edit card has no diff_from")
    })?;
    let proposed = card
        .diff_to
        .clone()
        .ok_or_else(|| HostError::new("card_not_actionable", "inline_edit card has no diff_to"))?;
    let replacement = match params.get("text") {
        None | Some(Value::Null) => proposed.clone(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(HostError::invalid("params.text must be a string")),
    };
    if replacement == from {
        return Err(HostError::new(
            "card_text_unchanged",
            "the accepted text must differ from the current node text",
        ));
    }
    let nodes = vault.list_nodes(&card.post_id)?;
    let target = nodes
        .iter()
        .find(|node| node.node_id == card.target_node_id)
        .ok_or_else(|| {
            HostError::new(
                "card_target_missing",
                "the card target is not in the current post projection",
            )
        })?;
    if target.text != from {
        return Err(HostError::new(
            "stale_card",
            "the target text changed after this card was created; it was not applied",
        ));
    }
    let now = now_ms();
    let change_bytes = serde_json::to_vec(&json!({
        "schema": HOST_CHANGE_SCHEMA,
        "op": "acceptMarginCard",
        "card_id": card.card_id,
        "post_id": card.post_id,
        "author_pubkey": hex::encode(actor),
        "text": replacement,
        "lineage_edits": [{
            "node_id": card.target_node_id,
            "before_text": from,
            "after_text": replacement
        }],
        "created_at": now
    }))
    .map_err(|error| {
        HostError::new(
            "internal",
            format!("serializing card acceptance failed: {error}"),
        )
    })?;
    let change_hash: [u8; 32] = Sha256::digest(&change_bytes).into();
    let ack = vault.apply_margin_card(ApplyMarginCard {
        card_id: card.card_id.clone(),
        actor_pubkey: *actor,
        replacement_text: replacement.clone(),
        change_hash,
        heads: vec![hex::encode(change_hash)],
        change_bytes,
        now_ms: now,
    })?;
    let tx_id = ack.tx_id().ok_or_else(|| {
        HostError::new(
            "internal",
            "acceptMarginCard acknowledged without a committed tx_id",
        )
    })?;
    let status = if replacement == proposed {
        MarginCardStatus::Accepted
    } else {
        MarginCardStatus::Modified
    };
    record_card_taste_decision(
        vault,
        &card,
        "acceptance",
        "positive",
        "human_adopted",
        Some(tx_id),
        now,
    )?;
    Ok(json!({
        "card_id": card.card_id,
        "status": status.as_str(),
        "tx_id": tx_id
    }))
}

fn default_nodes(text: &str) -> Vec<NodeInput> {
    if text.is_empty() {
        Vec::new()
    } else {
        vec![NodeInput {
            node_id: mint_id("n"),
            ordinal: 0,
            kind: NodeKind::Paragraph,
            text: text.to_string(),
            attribution_json: "[]".to_string(),
        }]
    }
}

fn parse_nodes(items: &[Value]) -> Result<Vec<NodeInput>, HostError> {
    let mut nodes = Vec::with_capacity(items.len());
    let mut seen_ids = HashSet::new();
    let mut seen_ordinals = HashSet::new();
    for item in items {
        let object = item
            .as_object()
            .ok_or_else(|| HostError::invalid("each params.nodes entry must be an object"))?;
        let node_id = required_string(object, "node_id")?.to_string();
        if node_id.is_empty() {
            return Err(HostError::invalid("node_id must be non-empty"));
        }
        if !seen_ids.insert(node_id.clone()) {
            return Err(HostError::invalid(format!("duplicate node_id: {node_id}")));
        }
        let ordinal = object
            .get("ordinal")
            .and_then(Value::as_i64)
            .ok_or_else(|| HostError::invalid("node.ordinal must be an integer"))?;
        if ordinal < 0 {
            return Err(HostError::invalid("node.ordinal must be >= 0"));
        }
        if !seen_ordinals.insert(ordinal) {
            return Err(HostError::invalid(format!(
                "duplicate node ordinal: {ordinal}"
            )));
        }
        let kind = match object.get("kind").and_then(Value::as_str) {
            Some("paragraph") => NodeKind::Paragraph,
            Some("heading") => NodeKind::Heading,
            _ => return Err(HostError::invalid("node.kind must be paragraph or heading")),
        };
        let text = required_string(object, "text")?.to_string();
        let attribution_json = match object.get("attribution_json") {
            None | Some(Value::Null) => "[]".to_string(),
            Some(Value::String(value)) => value.clone(),
            Some(_) => return Err(HostError::invalid("node.attribution_json must be a string")),
        };
        nodes.push(NodeInput {
            node_id,
            ordinal,
            kind,
            text,
            attribution_json,
        });
    }
    nodes.sort_by_key(|node| node.ordinal);
    Ok(nodes)
}

fn create_post_inner(
    vault: &Vault,
    actor: &[u8; 32],
    actor_hex: &str,
    parent: Option<&Post>,
    text: &str,
    operation: &str,
) -> Result<Value, HostError> {
    let now = now_ms();
    let post_id = mint_id("p");
    let board = parent
        .map(|parent| parent.board.clone())
        .unwrap_or_else(|| DEFAULT_BOARD.to_string());

    vault.create_post(NewPost {
        post_id: post_id.clone(),
        parent_post_id: parent.map(|parent| parent.post_id.clone()),
        author_pubkey: *actor,
        board,
        visibility: Visibility::Canon,
        vault_only: false,
        created_at: now,
    })?;

    let nodes = default_nodes(text);

    let change_bytes = serde_json::to_vec(&json!({
        "schema": HOST_CHANGE_SCHEMA,
        "op": operation,
        "post_id": post_id,
        "author_pubkey": actor_hex,
        "text": text,
        "created_at": now
    }))
    .map_err(|error| {
        HostError::new(
            "internal",
            format!("serializing change bytes failed: {error}"),
        )
    })?;
    let change_hash: [u8; 32] = Sha256::digest(&change_bytes).into();
    let heads = vec![hex::encode(change_hash)];

    let ack = vault.append_change(NewChange {
        post_id: post_id.clone(),
        author_pubkey: *actor,
        change_hash,
        heads,
        change_bytes,
        created_at: now,
        base_tx_id: None,
        nodes: Some(nodes),
    })?;
    let tx_id = ack.tx_id().ok_or_else(|| {
        HostError::new(
            "internal",
            "append_change acknowledged without a committed tx_id",
        )
    })?;
    Ok(json!({"post_id": post_id, "tx_id": tx_id}))
}

fn prune_post(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let post_id = required_string(params, "post_id")?;
    if vault.get_post(post_id)?.is_none() {
        return Err(HostError::new(
            "post_not_found",
            format!("post not found: {post_id}"),
        ));
    }
    vault.set_post_visibility(post_id, actor, Visibility::Pruned)?;
    Ok(json!({"post_id": post_id, "visibility": "pruned"}))
}

// ---- DSH turn import ---------------------------------------------------------------------------

/// The `turn/end` reason kinds DSH logs today (`TurnEndReasonMap` in
/// `docs/subsystems/session.md` of the DSH install). The map is merge-extensible, so an unknown
/// kind is refused as `invalid_params` instead of being stored as a misspelled outcome; add it
/// here when DSH grows one.
const DSH_TURN_OUTCOMES: &[&str] = &[
    "completed",
    "aborted",
    "blocked",
    "error",
    "max-tokens",
    "interrupted",
    "forked",
];

/// Default extractor version when the plugin did not name one.
const UNKNOWN_EXTRACTOR_VERSION: &str = "unknown";

/// Import one finished DSH turn (Host-only; the browser allowlist never sees it).
///
/// Params — the plugin extracts clean text, DSH internals never cross this boundary:
/// `{ session_id, turn, prompt_text, response_text, started_at_ms, outcome, ended_at_ms?,
///    prompt_event_seqs?, response_event_seqs?, prompt_message_ids?, response_message_ids?,
///    provider?, model?, parent_session_id?, extractor_version? }`.
/// Required: a non-blank `session_id`, an integer `turn >= 0`, non-blank prompt and response text,
/// an integer `started_at_ms >= 0`, and an `outcome` from [`DSH_TURN_OUTCOMES`]. `ended_at_ms`
/// defaults to `started_at_ms`; the seq and id arrays default to empty; blank optional strings are
/// stored as absent.
///
/// The store runs the whole import in one writer transaction and returns
/// `{ prompt_post_id, response_post_id, prompt_tx_id, response_tx_id, answer_edge_id,
///    next_edge_ids, already_imported }`. A repeated call with the same text is a no-op returning
/// the same ids with `already_imported: true`; different text or a half-imported pair is
/// `import_conflict`; a manual Arrow occupying a structural `next` slot is `edge_conflict`.
fn import_dsh_turn(
    vault: &Vault,
    actor: &[u8; 32],
    params: &Map<String, Value>,
) -> Result<Value, HostError> {
    let session_id = required_string(params, "session_id")?.trim();
    if session_id.is_empty() {
        return Err(HostError::invalid(
            "params.session_id must be a non-empty string",
        ));
    }
    let turn = required_i64(params, "turn")?;
    if turn < 0 {
        return Err(HostError::invalid("params.turn must be >= 0"));
    }
    let prompt_text = required_string(params, "prompt_text")?;
    if prompt_text.trim().is_empty() {
        return Err(HostError::invalid(
            "params.prompt_text must contain visible text",
        ));
    }
    let response_text = required_string(params, "response_text")?;
    if response_text.trim().is_empty() {
        return Err(HostError::invalid(
            "params.response_text must contain visible text",
        ));
    }
    let prompt_event_seqs = i64_array(params, "prompt_event_seqs")?;
    let response_event_seqs = i64_array(params, "response_event_seqs")?;
    let prompt_message_ids = string_array(params, "prompt_message_ids")?;
    let response_message_ids = string_array(params, "response_message_ids")?;
    let started_at_ms = required_i64(params, "started_at_ms")?;
    if started_at_ms < 0 {
        return Err(HostError::invalid("params.started_at_ms must be >= 0"));
    }
    let ended_at_ms = match params.get("ended_at_ms") {
        None | Some(Value::Null) => started_at_ms,
        Some(value) => value
            .as_i64()
            .ok_or_else(|| HostError::invalid("params.ended_at_ms must be an integer or null"))?,
    };
    let outcome = required_string(params, "outcome")?.trim();
    if !DSH_TURN_OUTCOMES.contains(&outcome) {
        return Err(HostError::invalid(format!(
            "params.outcome must be one of: {}",
            DSH_TURN_OUTCOMES.join(", ")
        )));
    }
    let provider = optional_string(params, "provider")?;
    let model = optional_string(params, "model")?;
    let parent_session_id = optional_string(params, "parent_session_id")?;
    let extractor_version = match params.get("extractor_version") {
        None | Some(Value::Null) => UNKNOWN_EXTRACTOR_VERSION.to_string(),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                UNKNOWN_EXTRACTOR_VERSION.to_string()
            } else {
                trimmed.to_string()
            }
        }
        Some(_) => {
            return Err(HostError::invalid(
                "params.extractor_version must be a string or null",
            ))
        }
    };

    // The response is authored by the local bot actor (a child of the human author), never by the
    // human; the store re-checks both kinds inside its transaction.
    let bot = ensure_local_bot_actor(vault, actor)?;
    let result = vault.import_dsh_turn(DshTurnImport {
        session_id: session_id.to_string(),
        turn,
        prompt_text: prompt_text.to_string(),
        response_text: response_text.to_string(),
        prompt_event_seqs,
        response_event_seqs,
        prompt_message_ids,
        response_message_ids,
        started_at_ms,
        ended_at_ms,
        outcome: outcome.to_string(),
        provider,
        model,
        parent_session_id,
        extractor_version,
        human_pubkey: *actor,
        bot_pubkey: bot,
        imported_at_ms: now_ms(),
    })?;

    Ok(json!({
        "prompt_post_id": result.prompt_post_id,
        "response_post_id": result.response_post_id,
        "prompt_tx_id": result.prompt_tx_id,
        "response_tx_id": result.response_tx_id,
        "answer_edge_id": result.answer_edge_id,
        "next_edge_ids": result.next_edge_ids,
        "already_imported": result.already_imported,
    }))
}

/// `params.<key>`: absent or `null` means `None`; a string is trimmed and `None` when blank.
fn optional_string(params: &Map<String, Value>, key: &str) -> Result<Option<String>, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            Ok(if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            })
        }
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be a string or null"
        ))),
    }
}

/// `params.<key>`: absent or `null` means empty; otherwise an array of integers.
fn i64_array(params: &Map<String, Value>, key: &str) -> Result<Vec<i64>, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_i64().ok_or_else(|| {
                    HostError::invalid(format!("each params.{key} entry must be an integer"))
                })
            })
            .collect(),
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be an array of integers or null"
        ))),
    }
}

/// `params.<key>`: absent or `null` means empty; otherwise an array of strings.
fn string_array(params: &Map<String, Value>, key: &str) -> Result<Vec<String>, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    HostError::invalid(format!("each params.{key} entry must be a string"))
                })
            })
            .collect(),
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be an array of strings or null"
        ))),
    }
}

// ---- retrieval: search / walk / buildContext / rebuildSearchIndex (schema v7) -----------------

/// `params.<key>`: absent or `null` means `default`; otherwise a boolean.
fn optional_bool(params: &Map<String, Value>, key: &str, default: bool) -> Result<bool, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be a boolean or null"
        ))),
    }
}

/// `params.<key>`: absent or `null` means `None`; otherwise an integer (a float with a fractional
/// part is refused).
fn optional_i64(params: &Map<String, Value>, key: &str) -> Result<Option<i64>, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| HostError::invalid(format!("params.{key} must be an integer or null"))),
    }
}

/// An optional integer bound: absent / `null` → `default`; otherwise clamped into `min..=max` so
/// every retrieval read stays bounded whatever the caller sends. The effective value is echoed in
/// the response.
fn bounded_i64(
    params: &Map<String, Value>,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64, HostError> {
    Ok(optional_i64(params, key)?.map_or(default, |value| value.clamp(min, max)))
}

/// `params.<key>`: absent or `null` means `None`; otherwise an array of strings.
fn optional_string_array(
    params: &Map<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, HostError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(_)) => string_array(params, key).map(Some),
        Some(_) => Err(HostError::invalid(format!(
            "params.{key} must be an array of strings or null"
        ))),
    }
}

/// Search every exportable post node (FTS5, bm25-ranked; see `stet_vault::store::search`).
///
/// Params: `{ query, limit? }`. `query` is a non-blank string of at most 4096 characters; it is
/// reduced to alphanumeric terms so punctuation and FTS syntax characters are harmless (a query
/// without any alphanumeric character is an empty result, not an error). `limit` defaults to 10
/// and is clamped into `1..=100`.
///
/// Returns `{ hits: [{ post_id, node_id, kind, rank, score, bm25, excerpt, role, board }], total,
/// terms, limit }`: one hit per matching node, best first. `score` is `bm25` normalised into
/// `[0, 1)` (higher is better; headings slightly boosted), `rank` the 1-based position, `excerpt`
/// a short plain-text window around the first matched term. `total` counts every matching node
/// before the limit. Only posts that are neither pruned nor inside a `vault_only` closure appear.
fn search(vault: &Vault, params: &Map<String, Value>) -> Result<Value, HostError> {
    let query = required_string(params, "query")?;
    if query.trim().is_empty() {
        return Err(HostError::invalid(
            "params.query must be a non-blank string",
        ));
    }
    if query.chars().count() > stet_vault::store::search::MAX_QUERY_CHARS {
        return Err(HostError::invalid(format!(
            "params.query must be at most {} characters",
            stet_vault::store::search::MAX_QUERY_CHARS
        )));
    }
    let limit = bounded_i64(
        params,
        "limit",
        stet_vault::store::search::DEFAULT_SEARCH_LIMIT as i64,
        1,
        stet_vault::store::search::MAX_SEARCH_LIMIT as i64,
    )?;
    let result = vault.search(query, limit as usize)?;
    let hits: Vec<Value> = result
        .hits
        .iter()
        .map(|hit| {
            json!({
                "post_id": hit.post_id,
                "node_id": hit.node_id,
                "kind": hit.kind.as_str(),
                "rank": hit.rank,
                "score": hit.score,
                "bm25": hit.bm25,
                "excerpt": hit.excerpt,
                "role": hit.role.as_str(),
                "board": hit.board
            })
        })
        .collect();
    Ok(json!({
        "hits": hits,
        "total": result.total,
        "terms": result.terms,
        "limit": limit
    }))
}

/// Bounded, deterministic Arrow traversal (see `stet_vault::store::walk`).
///
/// Params: `{ seed_ids, edge_types?, direction?, max_depth?, max_nodes?, include_proposed?,
/// max_degree? }`.
/// - `seed_ids`: 1..=16 post ids. A missing post is `post_not_found`; a seed that exists but is
///   pruned or `vault_only` is dropped (counted in `stats.dropped_seeds`), never returned.
/// - `edge_types`: Arrow types to follow. Absent → the semantic set `subtag_of, alias_of, answers,
///   next, supports, contradicts, depends_on, synthesizes, echoes` (margin/discourse verbs such as
///   `follows_up` only when named). An entry `"all"` follows every type.
/// - `direction`: `out` | `in` | `both` (default `both`).
/// - `max_depth`: hops from a seed, default 2, clamped into `1..=5`.
/// - `max_nodes`: posts returned (seeds included), default 30, clamped into `1..=100`.
/// - `max_degree`: Arrows considered per node, default 12, clamped into `1..=64`.
/// - `include_proposed`: default `true`; `false` follows only `canon`. Pruned Arrows are never
///   followed, and only Arrows with both endpoints exportable are.
///
/// Returns `{ nodes, edges, paths, stats, applied }`: `nodes` in discovery order with `post_id`,
/// `depth`, `role`, `board`, `visibility`, `created_at`, `source_ref`, `title` (plain-text excerpt
/// of the first node) and `via_edge_id`; `edges` the Arrows followed in the [`edge_json`] shape
/// plus `direction` (`out` = followed source → target); `paths` one per node with the Arrows of
/// the first path that reached it; `stats` the counters; `applied` the effective parameters.
fn walk(vault: &Vault, actor: &[u8; 32], params: &Map<String, Value>) -> Result<Value, HostError> {
    let seed_ids = string_array(params, "seed_ids")?;
    if seed_ids.is_empty() {
        return Err(HostError::invalid(
            "params.seed_ids must be a non-empty array of post ids",
        ));
    }
    let edge_types = optional_string_array(params, "edge_types")?;
    let direction = match params.get("direction") {
        None | Some(Value::Null) => WalkDirection::Both,
        Some(Value::String(value)) => WalkDirection::parse(value)
            .ok_or_else(|| HostError::invalid("params.direction must be one of: out, in, both"))?,
        Some(_) => {
            return Err(HostError::invalid(
                "params.direction must be a string or null",
            ))
        }
    };
    let max_depth = bounded_i64(
        params,
        "max_depth",
        DEFAULT_WALK_DEPTH as i64,
        1,
        MAX_WALK_DEPTH as i64,
    )?;
    let max_nodes = bounded_i64(
        params,
        "max_nodes",
        DEFAULT_WALK_NODES as i64,
        1,
        MAX_WALK_NODES as i64,
    )?;
    let max_degree = bounded_i64(
        params,
        "max_degree",
        DEFAULT_WALK_DEGREE as i64,
        1,
        MAX_WALK_DEGREE as i64,
    )?;
    let include_proposed = optional_bool(params, "include_proposed", true)?;
    let walk_params = WalkParams {
        seed_ids,
        edge_types,
        direction,
        max_depth: max_depth as usize,
        max_nodes: max_nodes as usize,
        include_proposed,
        max_degree: max_degree as usize,
    };
    let result = vault.walk(walk_params.clone())?;

    let nodes: Vec<Value> = result
        .nodes
        .iter()
        .map(|node| {
            json!({
                "post_id": node.post.post_id,
                "depth": node.depth,
                "role": node.post.role.as_str(),
                "board": node.post.board,
                "visibility": node.post.visibility.as_str(),
                "created_at": node.post.created_at,
                "source_ref": node.post.source_ref,
                "title": node.title,
                "via_edge_id": node.via_edge_id
            })
        })
        .collect();
    // Travel direction of every followed Arrow, read from the path hops: `out` when the walk
    // followed source → target, `in` when it followed target → source.
    let mut edges: Vec<Value> = Vec::new();
    for edge in &result.edges {
        let mut json = edge_json_with_stats(vault, actor, edge)?;
        let out = result.paths.iter().any(|path| {
            path.hops
                .iter()
                .any(|hop| hop.edge_id == edge.edge_id && hop.from == edge.source_post_id)
        });
        json["direction"] = json!(if out { "out" } else { "in" });
        edges.push(json);
    }
    let paths: Vec<Value> = result
        .paths
        .iter()
        .map(|path| {
            json!({
                "post_id": path.post_id,
                "depth": path.depth,
                "hops": path.hops.iter().map(|hop| json!({
                    "from": hop.from,
                    "to": hop.to,
                    "edge_type": hop.edge_type,
                    "edge_id": hop.edge_id,
                    "status": hop.status.as_str()
                })).collect::<Vec<_>>()
            })
        })
        .collect();
    let applied_types = match &walk_params.edge_types {
        Some(types) if walk_params.wants_all_edge_types() => json!("all"),
        Some(types) => json!(types),
        None => json!(DEFAULT_WALK_EDGE_TYPES),
    };
    Ok(json!({
        "nodes": nodes,
        "edges": edges,
        "paths": paths,
        "stats": {
            "seeds": result.stats.seeds,
            "dropped_seeds": result.stats.dropped_seeds,
            "nodes": result.stats.nodes,
            "edges": result.stats.edges,
            "candidates": result.stats.candidates,
            "max_depth_reached": result.stats.max_depth_reached,
            "truncated_by_nodes": result.stats.truncated_by_nodes,
            "skipped_by_degree": result.stats.skipped_by_degree
        },
        "applied": {
            "direction": direction.as_str(),
            "edge_types": applied_types,
            "max_depth": max_depth,
            "max_nodes": max_nodes,
            "max_degree": max_degree,
            "include_proposed": include_proposed
        }
    }))
}

/// Assemble a plain-text context packet (see `stet_vault::store::context`).
///
/// Params: `{ query?, seed_ids?, token_budget?, include_proposed?, candidate_limit?, now_ms?,
/// expansion_depth? }`. `query` is tokenised like `search` (absent/blank → seeds only);
/// `seed_ids` seed the expansion directly (a missing post is `post_not_found`; a non-exportable
/// one is dropped and counted); `token_budget` defaults to 1200 and is clamped into `200..=4000`;
/// `include_proposed` defaults to `true`; `candidate_limit` (search hits considered) defaults to
/// 24, clamped into `1..=100`; `now_ms` is the recency clock (defaults to the host clock; pass it
/// for deterministic output); `expansion_depth` (hops from a seed) defaults to 2, clamped into
/// `1..=3`.
///
/// Returns `{ packet, items, stats }`. `packet` is plain text with an XML-like wrapper (text is
/// escaped), one `<item id="post#node" … why="…"/>` header per excerpt; it is `""` when nothing
/// qualified (no hit, no exportable seed). `items` carries the structured excerpts with `score`,
/// `hop`, `why`, `standing` (`proposed` is labelled, never promoted) and `tokens`; `stats` reports
/// `tokens` (always `<= budget`), `candidates`, `seeds`, `dropped_seeds`, `nodes`, `max_hop`,
/// `items`, `dropped_budget`, `dropped_proposed_chain`, `dropped_no_text`.
fn build_context(vault: &Vault, params: &Map<String, Value>) -> Result<Value, HostError> {
    let query = optional_string(params, "query")?;
    let seed_ids = string_array(params, "seed_ids")?;
    let token_budget = bounded_i64(
        params,
        "token_budget",
        DEFAULT_TOKEN_BUDGET as i64,
        MIN_TOKEN_BUDGET as i64,
        MAX_TOKEN_BUDGET as i64,
    )?;
    let include_proposed = optional_bool(params, "include_proposed", true)?;
    let now_ms = optional_i64(params, "now_ms")?.unwrap_or_else(now_ms);
    let candidate_limit = bounded_i64(
        params,
        "candidate_limit",
        DEFAULT_CANDIDATES as i64,
        1,
        MAX_CANDIDATES as i64,
    )?;
    let expansion_depth = bounded_i64(
        params,
        "expansion_depth",
        stet_vault::store::context::EXPANSION_DEPTH as i64,
        1,
        MAX_EXPANSION_DEPTH as i64,
    )?;
    let packet = vault.build_context(ContextParams {
        query,
        seed_ids,
        token_budget: token_budget as usize,
        include_proposed,
        now_ms,
        candidate_limit: candidate_limit as usize,
        expansion_depth: expansion_depth as usize,
    })?;
    let items: Vec<Value> = packet
        .items
        .iter()
        .map(|item| {
            json!({
                "id": format!("{}#{}", item.post_id, item.node_id),
                "post_id": item.post_id,
                "node_id": item.node_id,
                "role": item.role.as_str(),
                "board": item.board,
                "excerpt": item.excerpt,
                "score": item.score,
                "hop": item.hop,
                "why": item.why,
                "standing": item.standing.map(|status| status.as_str()),
                "tokens": item.tokens
            })
        })
        .collect();
    Ok(json!({
        "packet": packet.packet,
        "items": items,
        "stats": {
            "tokens": packet.stats.tokens,
            "budget": packet.stats.budget,
            "candidates": packet.stats.candidates,
            "seeds": packet.stats.seeds,
            "dropped_seeds": packet.stats.dropped_seeds,
            "nodes": packet.stats.nodes,
            "max_hop": packet.stats.max_hop,
            "items": packet.stats.items,
            "dropped_budget": packet.stats.dropped_budget,
            "dropped_proposed_chain": packet.stats.dropped_proposed_chain,
            "dropped_no_text": packet.stats.dropped_no_text
        }
    }))
}

/// Drop and rebuild the FTS5 index from the current `post_nodes` projection (one transaction).
/// Returns `{ indexed_rows }`. The recovery path when search results and the projection disagree.
fn rebuild_search_index(vault: &Vault) -> Result<Value, HostError> {
    let indexed_rows = vault.rebuild_search_index()?;
    Ok(json!({ "indexed_rows": indexed_rows }))
}

fn ingest_pulse(vault: &Vault, params: &Map<String, Value>) -> Result<Value, HostError> {
    let post_id = required_string(params, "post_id")?;
    let batch = params
        .get("batch")
        .ok_or_else(|| HostError::invalid("params.batch is required"))?;
    if !batch.is_object() {
        return Err(HostError::invalid("params.batch must be a JSON object"));
    }
    if vault.get_post(post_id)?.is_none() {
        return Err(HostError::new(
            "post_not_found",
            format!("post not found: {post_id}"),
        ));
    }
    let payload = serde_json::to_string(batch).map_err(|error| {
        HostError::invalid(format!("params.batch is not serializable: {error}"))
    })?;

    vault.ingest_pulse_batch(NewPulseBatch {
        post_id: post_id.to_string(),
        payload,
        received_at: now_ms(),
    })?;

    let burst_ids = derive_and_store_bursts(vault, post_id)?;
    Ok(json!({"accepted": true, "burst_ids": burst_ids}))
}

/// Deterministically derive the closed bursts available for `post_id` and persist the ones the
/// locked `bursts` table can accept.
///
/// - Events come from every stored pulse batch for the post, in insertion order and array order.
/// - Every event is enclosed by the post's current (latest) change tx: `tx_first = tx_last`.
/// - An event's anchor is used only when it exists in the current `post_nodes` projection. When a
///   single node is live, an event with a null anchor is attached to that live node; with zero or
///   several live nodes a null anchor stays null and that draft is not persisted.
/// - A burst whose anchor is not live, or that has no tx, is skipped rather than fabricated.
/// - Existing `(node_id, tx_first, tx_last, close_reason)` rows are skipped, making repeated
///   derivation idempotent. The observer time is the latest event timestamp or stored batch
///   `flushed_at_hw_us`, so bursts closed by an event boundary (pause, node jump, structural
///   trigger) or by an idle flush are emitted; a trailing burst still inside the pause window
///   remains open until a later event or flush closes it.
fn derive_and_store_bursts(vault: &Vault, post_id: &str) -> Result<Vec<i64>, HostError> {
    let nodes = vault.list_nodes(post_id)?;
    let live_nodes: HashSet<String> = nodes.iter().map(|node| node.node_id.clone()).collect();
    if live_nodes.is_empty() {
        return Ok(Vec::new());
    }
    let single_live_node = if nodes.len() == 1 {
        Some(nodes[0].node_id.clone())
    } else {
        None
    };

    let changes = vault.list_changes(post_id, None)?;
    let Some(latest_tx) = changes.last().map(|change| change.tx_id) else {
        return Ok(Vec::new());
    };

    let mut events: Vec<BurstEvent> = Vec::new();
    let mut observer_hw_us = 0_u64;
    for batch in vault.list_pulse_batches(post_id)? {
        let payload: Value = serde_json::from_str(&batch.payload).map_err(|error| {
            HostError::new(
                "invalid_pulse",
                format!(
                    "stored pulse batch {} is not valid JSON: {error}",
                    batch.batch_id
                ),
            )
        })?;
        if let Some(flushed_at_hw_us) = payload.get("flushed_at_hw_us").and_then(Value::as_u64) {
            observer_hw_us = observer_hw_us.max(flushed_at_hw_us);
        }
        let Some(stored_events) = payload.get("events").and_then(Value::as_array) else {
            continue;
        };
        for event in stored_events {
            let pulse: L0Event = serde_json::from_value(event.clone()).map_err(|error| {
                HostError::new(
                    "invalid_pulse",
                    format!("stored pulse event cannot be analyzed: {error}"),
                )
            })?;
            let anchor = match event.get("node_id").and_then(Value::as_str) {
                Some(node_id) if live_nodes.contains(node_id) => Some(node_id.to_string()),
                Some(_) => None,
                None => single_live_node.clone(),
            };
            let hw_ts_us = event
                .get("hw_ts_us")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    HostError::new(
                        "invalid_pulse",
                        "stored pulse event has no non-negative safe hw_ts_us",
                    )
                })?;
            events.push(BurstEvent {
                post_id: post_id.to_string(),
                node_id: anchor,
                tx_id: Some(latest_tx),
                hw_ts_us,
                pulse: Some(pulse),
                edit: None,
                signals: Default::default(),
            });
        }
    }
    if events.is_empty() {
        return Ok(Vec::new());
    }

    // The batch envelope's flushed_at_hw_us is on the session's L0 clock, so it is a legitimate
    // deterministic observer time for closing a trailing burst that has been idle longer than
    // pause_us. A burst still inside the pause window stays open until a later event closes it.
    let last_event_hw_us = events
        .iter()
        .map(|event| event.hw_ts_us)
        .max()
        .unwrap_or_default();
    let now_hw_us = observer_hw_us.max(last_event_hw_us);
    let thresholds = BurstThresholds::default();
    let drafts = analyze(&events, &thresholds, now_hw_us);

    let mut seen: HashSet<(String, i64, i64, String)> = vault
        .list_bursts(post_id)?
        .into_iter()
        .map(|burst| {
            (
                burst.node_id,
                burst.tx_first,
                burst.tx_last,
                burst.close_reason.as_str().to_string(),
            )
        })
        .collect();
    let mut inserted_keys: Vec<(String, i64, i64, String)> = Vec::new();

    for draft in drafts {
        let Some(node_id) = draft.node_id.clone() else {
            continue;
        };
        if !live_nodes.contains(&node_id) {
            continue;
        }
        let (Some(tx_first), Some(tx_last)) = (draft.tx_first, draft.tx_last) else {
            continue;
        };
        if tx_first > tx_last {
            continue;
        }
        let close_reason = store_close_reason(draft.close_reason);
        let key = (
            node_id.clone(),
            tx_first,
            tx_last,
            close_reason.as_str().to_string(),
        );
        if !seen.insert(key.clone()) {
            continue;
        }
        let snapshot_json = serde_json::to_string(&draft).map_err(|error| {
            HostError::new(
                "internal",
                format!("serializing a burst snapshot failed: {error}"),
            )
        })?;
        let t_start_hw_us = i64::try_from(draft.t_start_hw_us).map_err(|_| {
            HostError::new("invalid_pulse", "burst t_start_hw_us does not fit an i64")
        })?;
        let t_end_hw_us = i64::try_from(draft.t_end_hw_us).map_err(|_| {
            HostError::new("invalid_pulse", "burst t_end_hw_us does not fit an i64")
        })?;

        vault.insert_burst(NewBurst {
            post_id: post_id.to_string(),
            node_id,
            tx_first,
            tx_last,
            t_start_hw_us,
            t_end_hw_us,
            close_reason,
            high_friction: draft.high_friction,
            snapshot_json,
            created_at: now_ms(),
        })?;
        inserted_keys.push(key);
    }

    if inserted_keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids: Vec<i64> = vault
        .list_bursts(post_id)?
        .into_iter()
        .filter(|burst| {
            inserted_keys.contains(&(
                burst.node_id.clone(),
                burst.tx_first,
                burst.tx_last,
                burst.close_reason.as_str().to_string(),
            ))
        })
        .map(|burst| burst.burst_id)
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

fn store_close_reason(reason: BurstCloseReason) -> CloseReason {
    match reason {
        BurstCloseReason::Pause => CloseReason::Pause,
        BurstCloseReason::NodeJump => CloseReason::NodeJump,
        BurstCloseReason::Enter => CloseReason::Enter,
        BurstCloseReason::Paste => CloseReason::Paste,
        BurstCloseReason::BigDelete => CloseReason::BigDelete,
        BurstCloseReason::Undo => CloseReason::Undo,
        BurstCloseReason::AiResolution => CloseReason::AiResolution,
    }
}

// ---- time and ids ------------------------------------------------------------------------------

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Mint an opaque id (`p_…`, `n_…`). OS randomness is used when available; otherwise a hash of
/// time, pid, and a process-local counter still gives unique ids without a `rand` dependency.
fn mint_id(prefix: &str) -> String {
    let bytes = random_16();
    format!("{prefix}_{}", hex::encode(bytes))
}

fn random_16() -> [u8; 16] {
    let mut bytes = [0u8; 16];
    if let Ok(mut file) = File::open(Path::new("/dev/urandom")) {
        if file.read_exact(&mut bytes).is_ok() {
            return bytes;
        }
    }
    let counter = FALLBACK_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut hasher = Sha256::new();
    hasher.update(b"stet.host.id.v1");
    hasher.update(nanos.to_be_bytes());
    hasher.update(std::process::id().to_be_bytes());
    hasher.update(counter.to_be_bytes());
    let digest = hasher.finalize();
    bytes.copy_from_slice(&digest[..16]);
    bytes
}
