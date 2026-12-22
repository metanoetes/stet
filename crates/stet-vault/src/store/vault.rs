//! The encrypted vault: one SQLCipher connection owned by one writer thread, with all public
//! read/write APIs going through that actor.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::dsh_import::DSH_BOARD;
use super::edges;
use super::error::StoreError;
use super::key::Key;
use super::model::{
    Actor, ActorKind, ApplyMarginCard, BurstRow, EdgeStatus, EdgeVoteTally, EdgeWalkTally,
    LoadedPost, MarginCard, MarginCardStatus, NewActor, NewBurst, NewChange, NewEdge,
    NewMarginCard, NewPost, NewPulseBatch, NewSnapshot, NodeInput, Post, PostChange, PostEdge,
    PostNode, PostSnapshot, PulseBatchRow, Visibility,
};
use super::queries;
use super::schema::{self, PragmaState, SCHEMA_VERSION};
use super::validate::{parse_pulse_batch, validate_burst_snapshot, PULSE_BATCH_SCHEMA};
use super::writer::{DurableAck, Writer};
use super::{context, search, walk};
use crate::lineage::taste::{
    analyze_taste, corpus_watermark, valid_evidence_kind, valid_evidence_origin,
    valid_evidence_polarity, valid_rule_polarity, validate_scope, NewTasteEvidence, NewTasteRule,
    NewTasteSnapshot, TasteDocument, TasteEvidence, TasteProfile, TasteRule, TasteSnapshot,
    TASTE_PROFILE_SCHEMA,
};
use crate::lineage::{
    decide_taste_reanalysis, CardKind, LineageKind, LineageNode, NewLineageNode,
    ReanalysisDecision, ReanalysisPolicy, Recipe,
};

const VAULT_ONLY_CLOSURE_SQL: &str = "
WITH RECURSIVE ancestors(post_id) AS (
  SELECT ?1
  UNION
  SELECT p.parent_post_id FROM posts p JOIN ancestors a ON p.post_id = a.post_id
  WHERE p.parent_post_id IS NOT NULL
)
SELECT EXISTS (SELECT 1 FROM ancestors a JOIN posts p ON p.post_id = a.post_id WHERE p.vault_only = 1)";

pub(super) fn has_vault_only_ancestor(
    conn: &Connection,
    post_id: &str,
) -> Result<bool, StoreError> {
    let flag: i64 = conn.query_row(VAULT_ONLY_CLOSURE_SQL, params![post_id], |row| row.get(0))?;
    Ok(flag != 0)
}

pub(super) fn actor_not_found(pubkey: &[u8; 32]) -> StoreError {
    StoreError::ActorNotFound(hex::encode(pubkey))
}

/// Insert one change and its optional complete node projection inside the caller's transaction.
///
/// The caller has already decided who may write (human `append_change`, or the one-off bot initial
/// snapshot) and that the base is current; this is the part the two paths share so the
/// duplicate-hash rule and the projection replacement cannot drift: a duplicate `(post_id,
/// change_hash)` is [`StoreError::DuplicateChange`], `nodes: Some(list)` replaces every
/// `post_nodes` row of the post at the new `tx_id`.
fn insert_change_in_tx(tx: &Transaction<'_>, change: NewChange) -> Result<i64, StoreError> {
    let NewChange {
        post_id,
        author_pubkey,
        change_hash,
        heads,
        change_bytes,
        created_at,
        base_tx_id: _,
        nodes,
    } = change;

    let duplicate: Option<i64> = tx
        .query_row(
            "SELECT tx_id FROM post_changes WHERE post_id = ?1 AND change_hash = ?2",
            params![post_id, change_hash.as_slice()],
            |row| row.get(0),
        )
        .optional()?;
    if duplicate.is_some() {
        return Err(StoreError::DuplicateChange { post_id });
    }

    let heads_json = serde_json::to_string(&heads)
        .map_err(|err| StoreError::Internal(format!("serializing heads failed: {err}")))?;
    tx.execute(
        "INSERT INTO post_changes \
           (post_id, author_pubkey, change_hash, heads_json, change_bytes, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            post_id,
            author_pubkey.as_slice(),
            change_hash.as_slice(),
            heads_json,
            change_bytes,
            created_at
        ],
    )?;
    let tx_id = tx.last_insert_rowid();

    if let Some(nodes) = nodes {
        tx.execute(
            "DELETE FROM post_nodes WHERE post_id = ?1",
            params![post_id],
        )?;
        for node in &nodes {
            tx.execute(
                "INSERT INTO post_nodes \
                   (post_id, node_id, ordinal, kind, text, attribution_json, tx_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    post_id,
                    node.node_id,
                    node.ordinal,
                    node.kind.as_str(),
                    node.text,
                    node.attribution_json,
                    tx_id
                ],
            )?;
        }
        // The search index mirrors the projection: the post's old rows go before the new ones,
        // in this same transaction, so no edit leaves stale or duplicated text behind.
        search::replace_post_in_tx(tx, &post_id, &nodes)?;
    }

    Ok(tx_id)
}

/// Insert one human-authored change inside the caller's transaction. Every later edit of a post
/// body goes through here: the author must be a stored human actor, the post must exist, and
/// `base_tx_id` must equal the post's current `MAX(tx_id)` (`None` on a post without changes).
pub(super) fn append_change_in_tx(
    tx: &Transaction<'_>,
    change: NewChange,
) -> Result<i64, StoreError> {
    match queries::actor_kind(tx, &change.author_pubkey)? {
        None => return Err(actor_not_found(&change.author_pubkey)),
        Some(ActorKind::Bot) => return Err(StoreError::BotCannotAuthorChange),
        Some(ActorKind::Human) => {}
    }
    if !queries::post_exists(tx, &change.post_id)? {
        return Err(StoreError::PostNotFound(change.post_id.clone()));
    }
    let current = queries::max_tx_id(tx, &change.post_id)?;
    if current != change.base_tx_id {
        return Err(StoreError::StaleBase {
            post_id: change.post_id.clone(),
            expected: change.base_tx_id,
            actual: current,
        });
    }
    insert_change_in_tx(tx, change)
}

/// Insert the one change a bot may ever write: the initial snapshot of a post it authored itself.
///
/// This is the DSH turn-import path (an assistant response or concept post arrives whole, not
/// through a human edit). It succeeds only when the author is a stored bot actor, the post's
/// `author_pubkey` is that same bot, and the post has no changes yet with `base_tx_id == None`.
/// Every later bot edit stays impossible (`append_change` refuses bots, and a second call here
/// meets [`StoreError::BotSnapshotNotFirst`]); a human keeps editing through `append_change`.
pub(super) fn append_bot_initial_change_in_tx(
    tx: &Transaction<'_>,
    change: NewChange,
) -> Result<i64, StoreError> {
    match queries::actor_kind(tx, &change.author_pubkey)? {
        None => return Err(actor_not_found(&change.author_pubkey)),
        Some(ActorKind::Human) => return Err(StoreError::BotSnapshotRequiresBot),
        Some(ActorKind::Bot) => {}
    }
    let post = queries::get_post(tx, &change.post_id)?
        .ok_or_else(|| StoreError::PostNotFound(change.post_id.clone()))?;
    if post.author_pubkey != change.author_pubkey {
        return Err(StoreError::BotSnapshotAuthorMismatch(
            change.post_id.clone(),
        ));
    }
    let current = queries::max_tx_id(tx, &change.post_id)?;
    if change.base_tx_id.is_some() || current.is_some() {
        return Err(StoreError::BotSnapshotNotFirst {
            post_id: change.post_id.clone(),
            base_tx_id: change.base_tx_id,
            current_tx_id: current,
        });
    }
    insert_change_in_tx(tx, change)
}

/// Authorisation-independent part of [`Vault::create_edge`], inside the caller's transaction.
///
/// `status` is the **already decided** standing of the row: `create_edge` derives it from the
/// author's stored kind (a bot may only be `proposed`), and the trusted DSH turn import passes
/// `canon` for its structural facts. Everything else is identical for both callers, so no path
/// around the invariants exists: the author must be a stored actor, `tag` is refused, both posts
/// must exist, a bot may not attach an Arrow to a recursive `vault_only` closure on either end,
/// and every non-pruned row passes [`edges::check_active_arrow`] over the active graph.
pub(super) fn insert_edge_in_tx(
    tx: &Transaction<'_>,
    edge: NewEdge,
    status: EdgeStatus,
) -> Result<(), StoreError> {
    let NewEdge {
        edge_id,
        source_post_id,
        target_post_id,
        edge_type,
        author_pubkey,
        rationale,
        status: _,
        anchor_node_id,
        data_json,
        created_at,
    } = edge;
    let kind =
        queries::actor_kind(tx, &author_pubkey)?.ok_or_else(|| actor_not_found(&author_pubkey))?;
    edges::reject_retired_type(&edge_type)?;
    for post_id in [&source_post_id, &target_post_id] {
        if !queries::post_exists(tx, post_id)? {
            return Err(StoreError::PostNotFound(post_id.clone()));
        }
        if kind == ActorKind::Bot && has_vault_only_ancestor(tx, post_id)? {
            return Err(StoreError::VaultOnly(post_id.clone()));
        }
    }
    if status != EdgeStatus::Pruned {
        edges::check_active_arrow(
            tx,
            &source_post_id,
            &target_post_id,
            &edge_type,
            anchor_node_id.as_deref(),
            None,
        )?;
    }
    tx.execute(
        "INSERT INTO post_edges \
           (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, \
            created_at, anchor_node_id, data_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            edge_id,
            source_post_id,
            target_post_id,
            edge_type,
            author_pubkey.as_slice(),
            rationale,
            status.as_str(),
            created_at,
            anchor_node_id,
            data_json
        ],
    )?;
    Ok(())
}

/// An open encrypted vault. Dropping it drains queued writes, stops the writer thread, and closes
/// the SQLCipher connection. [`Vault::close`] does the same with an explicit error.
pub struct Vault {
    writer: Writer,
}

impl Vault {
    /// Open (creating if absent) the encrypted database at `path` with the injected 32-byte `key`.
    ///
    /// On a fresh file this emits the locked schema and sets `PRAGMA user_version = SCHEMA_VERSION`.
    /// On an initialized file it migrates in order to [`SCHEMA_VERSION`], then verifies the version
    /// and required objects (idempotent setup). A wrong key, a non-SQLCipher build, a `user_version`
    /// newer than this build, or an unversioned non-empty database all fail closed. No OS keychain
    /// or keyring crate is touched.
    pub fn open(path: impl AsRef<Path>, key: Key) -> Result<Self, StoreError> {
        let mut conn = Connection::open(path.as_ref())?;
        configure(&mut conn, &key, true)?;
        Ok(Vault {
            writer: Writer::spawn(conn),
        })
    }

    /// Open an in-memory SQLCipher database with the same key/pragmas/schema. In-memory SQLite
    /// cannot use WAL; its `journal_mode` remains `memory`, while `synchronous=FULL` and
    /// `foreign_keys=ON` still apply.
    pub fn open_in_memory(key: Key) -> Result<Self, StoreError> {
        let mut conn = Connection::open_in_memory()?;
        configure(&mut conn, &key, false)?;
        Ok(Vault {
            writer: Writer::spawn(conn),
        })
    }

    /// Drain queued writes, stop and join the writer thread, and close the connection. Returns
    /// [`StoreError::WriterPanicked`] if the writer thread died abnormally.
    pub fn close(mut self) -> Result<(), StoreError> {
        self.writer.shutdown()
    }

    /// Read the writer connection's locked pragma state (also proves WAL/FULL/foreign_keys).
    pub fn pragma_state(&self) -> Result<PragmaState, StoreError> {
        self.writer.read(schema::read_pragma_state)
    }

    /// The `PRAGMA user_version` value on the writer connection.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        self.writer
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?))
    }

    /// The schema version this build emits and accepts.
    pub const fn expected_schema_version() -> i64 {
        SCHEMA_VERSION
    }

    /// The single writer queue, for the compound store paths that live in sibling modules
    /// (the DSH turn import). Not part of the public surface.
    pub(super) fn writer(&self) -> &Writer {
        &self.writer
    }

    // ---- actors -------------------------------------------------------------------------------

    /// Create an actor. A bot must name an existing parent actor (also enforced by the schema).
    pub fn create_actor(&self, actor: NewActor) -> Result<DurableAck, StoreError> {
        let NewActor {
            pubkey,
            kind,
            label,
            parent_pubkey,
            created_at,
        } = actor;
        self.writer.write(move |tx| {
            let parent = parent_pubkey.map(|key| key.to_vec());
            tx.execute(
                "INSERT INTO actors (pubkey, kind, label, parent_pubkey, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![pubkey.as_slice(), kind.as_str(), label, parent, created_at],
            )?;
            Ok(None)
        })
    }

    /// Look up one actor by 32-byte public key.
    pub fn get_actor(&self, pubkey: &[u8; 32]) -> Result<Option<Actor>, StoreError> {
        let pubkey = *pubkey;
        self.writer
            .read(move |conn| queries::get_actor(conn, &pubkey))
    }

    /// List all actors in creation order.
    pub fn list_actors(&self) -> Result<Vec<Actor>, StoreError> {
        self.writer.read(queries::list_actors)
    }

    // ---- posts and the strict causal tree -----------------------------------------------------

    /// Create a post. The parent foreign key and both cycle triggers run in the write transaction.
    ///
    /// The v6 facet columns (`role`, `canonical_key`, `data_json`, `source_ref`, `source_meta_json`)
    /// are left to their schema defaults (`post`, NULL, `{}`, NULL, `{}`); see [`NewPost`].
    pub fn create_post(&self, post: NewPost) -> Result<DurableAck, StoreError> {
        let NewPost {
            post_id,
            parent_post_id,
            author_pubkey,
            board,
            visibility,
            vault_only,
            created_at,
        } = post;
        self.writer.write(move |tx| {
            tx.execute(
                "INSERT INTO posts \
                   (post_id, parent_post_id, author_pubkey, board, visibility, vault_only, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    post_id,
                    parent_post_id,
                    author_pubkey.as_slice(),
                    board,
                    visibility.as_str(),
                    if vault_only { 1_i64 } else { 0_i64 },
                    created_at
                ],
            )?;
            Ok(None)
        })
    }

    /// Look up one post.
    pub fn get_post(&self, post_id: &str) -> Result<Option<Post>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::get_post(conn, &post_id))
    }

    /// List all posts in creation order.
    pub fn list_posts(&self) -> Result<Vec<Post>, StoreError> {
        self.writer.read(queries::list_posts)
    }

    /// Reparent a post. Only a stored human actor may do this. The parent foreign key and the
    /// update cycle trigger run in the write transaction; edges are never touched.
    pub fn reparent_post(
        &self,
        post_id: &str,
        new_parent_post_id: Option<&str>,
        actor_pubkey: &[u8; 32],
    ) -> Result<DurableAck, StoreError> {
        let post_id = post_id.to_string();
        let new_parent = new_parent_post_id.map(str::to_string);
        let actor_pubkey = *actor_pubkey;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => return Err(StoreError::ReparentRequiresHuman),
                Some(ActorKind::Human) => {}
            }
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }
            tx.execute(
                "UPDATE posts SET parent_post_id = ?1 WHERE post_id = ?2",
                params![new_parent, post_id],
            )?;
            Ok(None)
        })
    }

    /// Set one post's visibility. Only a stored human actor may do this. The mutation touches only
    /// `posts.visibility`: the parent, children, author, `vault_only` flag, body changes, node
    /// projection, and associative edges are all left exactly as they were. Pruning is therefore
    /// reversible presentation state, not a delete.
    pub fn set_post_visibility(
        &self,
        post_id: &str,
        actor_pubkey: &[u8; 32],
        visibility: Visibility,
    ) -> Result<DurableAck, StoreError> {
        let post_id = post_id.to_string();
        let actor_pubkey = *actor_pubkey;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => return Err(StoreError::VisibilityRequiresHuman),
                Some(ActorKind::Human) => {}
            }
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }
            tx.execute(
                "UPDATE posts SET visibility = ?1 WHERE post_id = ?2",
                params![visibility.as_str(), post_id],
            )?;
            Ok(None)
        })
    }

    /// The recursive privacy gate from `docs/CORE_SCHEMA.md`: true when `post_id` itself or any
    /// causal ancestor has `vault_only = 1`. Missing posts return [`StoreError::PostNotFound`]
    /// (fail closed rather than reporting "not private"). Edges are never walked.
    pub fn vault_only_closure(&self, post_id: &str) -> Result<bool, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            if !queries::post_exists(conn, &post_id)? {
                return Err(StoreError::PostNotFound(post_id));
            }
            has_vault_only_ancestor(conn, &post_id)
        })
    }

    /// Return a post only if the recursive `vault_only` closure allows export/model use.
    ///
    /// This is the gate a host must call before handing post text to a model or export surface.
    /// A true closure returns [`StoreError::VaultOnly`]; a missing post is `PostNotFound`.
    pub fn get_post_for_export(&self, post_id: &str) -> Result<Post, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            let post = queries::get_post(conn, &post_id)?
                .ok_or_else(|| StoreError::PostNotFound(post_id.clone()))?;
            if has_vault_only_ancestor(conn, &post_id)? {
                return Err(StoreError::VaultOnly(post_id));
            }
            Ok(post)
        })
    }

    /// List the posts an export or agent surface may read, in creation order.
    ///
    /// Two groups are left out: every post inside a recursive `vault_only` closure (itself or an
    /// ancestor private), and every pruned post (pruning is the human's "hide this" and the
    /// retrieval contract never leaks it). The local UI keeps using [`Vault::list_posts`].
    pub fn list_posts_for_export(&self) -> Result<Vec<Post>, StoreError> {
        self.writer.read(queries::list_posts_for_export)
    }

    // ---- associative edges (untyped cycles allowed; typed invariants enforced) -----------------

    /// Create an associative edge. The author's stored `actors.kind` decides status rules:
    /// a human defaults to `canon` (and may request a status), a bot may only be `proposed`.
    /// Unknown author pubkeys are rejected.
    ///
    /// Everything below runs inside the one writer transaction, so there is no check/write gap:
    ///
    /// - Both posts must exist ([`StoreError::PostNotFound`], never a raw foreign-key error).
    /// - **Privacy:** a bot may not attach an Arrow to a post inside a recursive `vault_only`
    ///   closure, on either end ([`StoreError::VaultOnly`]). A human's local UI may; export and
    ///   agent reads drop those rows instead ([`Vault::list_edges_for_export`]).
    /// - **Vocabulary:** `tag` is refused for every new row, whatever the status
    ///   ([`StoreError::EdgeTypeRejected`]).
    /// - **Graph invariants** over the active (`proposed` + `canon`) edges, for every status
    ///   except `pruned`: one Arrow per `(source, target, edge_type, anchor)` slot; one active
    ///   `alias_of` / `next` / `starts` / `answers` per source; acyclic `subtag_of` (walked together
    ///   with `alias_of`), `next`, and `answers`. A violation is [`StoreError::EdgeConflict`]
    ///   naming the Arrow to prune. The partial unique indexes remain the schema backstop.
    /// - `anchor_node_id` / `data_json` are stored as supplied (the `post_edges` CHECKs reject an
    ///   empty anchor or a non-object `data_json`).
    ///
    /// Other edge types keep the historical contract: they may repeat (per slot) and cycle, and
    /// are never treated as ancestry.
    pub fn create_edge(&self, edge: NewEdge) -> Result<DurableAck, StoreError> {
        let NewEdge {
            edge_id,
            source_post_id,
            target_post_id,
            edge_type,
            author_pubkey,
            rationale,
            status,
            anchor_node_id,
            data_json,
            created_at,
        } = edge;
        self.writer.write(move |tx| {
            let kind = queries::actor_kind(tx, &author_pubkey)?
                .ok_or_else(|| actor_not_found(&author_pubkey))?;
            let status = match kind {
                ActorKind::Human => status.unwrap_or(EdgeStatus::Canon),
                ActorKind::Bot => match status {
                    None | Some(EdgeStatus::Proposed) => EdgeStatus::Proposed,
                    Some(requested) => {
                        return Err(StoreError::BotEdgeStatusForbidden {
                            requested: requested.as_str(),
                        })
                    }
                },
            };
            insert_edge_in_tx(
                tx,
                NewEdge {
                    edge_id,
                    source_post_id,
                    target_post_id,
                    edge_type,
                    author_pubkey,
                    rationale,
                    status: None,
                    anchor_node_id,
                    data_json,
                    created_at,
                },
                status,
            )?;
            Ok(None)
        })
    }

    /// Look up one edge.
    pub fn get_edge(&self, edge_id: &str) -> Result<Option<PostEdge>, StoreError> {
        let edge_id = edge_id.to_string();
        self.writer
            .read(move |conn| queries::get_edge(conn, &edge_id))
    }

    /// List all edges in creation order (the local UI's view; nothing is filtered).
    pub fn list_edges(&self) -> Result<Vec<PostEdge>, StoreError> {
        self.writer.read(queries::list_edges)
    }

    /// List the Arrows an export or agent surface may read, in creation order.
    ///
    /// An Arrow is dropped when either endpoint is not exportable ([`Vault::list_posts_for_export`]:
    /// inside a recursive `vault_only` closure, or pruned), so a private or hidden post cannot be
    /// reached through an Arrow id or its rationale. The Arrow's own standing is left intact so a
    /// caller can still tell canon from proposed; pruned posts never appear.
    pub fn list_edges_for_export(&self) -> Result<Vec<PostEdge>, StoreError> {
        self.writer.read(queries::list_edges_for_export)
    }

    /// Decide an edge's status as a human actor. The actor kind is looked up from `actors`;
    /// a bot is refused for every edge (its own and every other bot's). Human decisions on
    /// proposed bot edges are recorded here and remain the edge's provenance.
    ///
    /// Pruning is always allowed. Any other status re-runs the same invariants as
    /// [`Vault::create_edge`] over the active edges with this row's old status excluded: a `tag`
    /// row cannot be re-activated, and un-pruning or canonizing an Arrow that would collide with
    /// its slot, a functional sibling, or close a cycle is [`StoreError::EdgeConflict`].
    pub fn set_edge_status(
        &self,
        edge_id: &str,
        actor_pubkey: &[u8; 32],
        status: EdgeStatus,
    ) -> Result<DurableAck, StoreError> {
        let edge_id = edge_id.to_string();
        let actor_pubkey = *actor_pubkey;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => return Err(StoreError::BotCannotChangeEdgeStatus),
                Some(ActorKind::Human) => {}
            }
            let edge = queries::get_edge(tx, &edge_id)?
                .ok_or_else(|| StoreError::EdgeNotFound(edge_id.clone()))?;
            if status != EdgeStatus::Pruned {
                edges::check_active_arrow(
                    tx,
                    &edge.source_post_id,
                    &edge.target_post_id,
                    &edge.edge_type,
                    edge.anchor_node_id.as_deref(),
                    Some(&edge.edge_id),
                )?;
            }
            tx.execute(
                "UPDATE post_edges SET status = ?1 WHERE edge_id = ?2",
                params![status.as_str(), edge_id],
            )?;
            Ok(None)
        })
    }

    /// Read the aggregate vote tally for one edge and the viewer's own vote.
    pub fn edge_vote_tally(
        &self,
        edge_id: &str,
        viewer: &[u8; 32],
    ) -> Result<EdgeVoteTally, StoreError> {
        let edge_id = edge_id.to_string();
        let viewer = *viewer;
        self.writer
            .read(move |conn| queries::edge_vote_tally(conn, &edge_id, &viewer))
    }

    /// Read the aggregate walk (clickthrough) tally for one edge.
    pub fn edge_walk_tally(&self, edge_id: &str) -> Result<EdgeWalkTally, StoreError> {
        let edge_id = edge_id.to_string();
        self.writer
            .read(move |conn| queries::edge_walk_tally(conn, &edge_id))
    }

    /// Cast, change, or clear a human actor's vote on an Edge.
    ///
    /// `value` is `-1`, `0`, or `1`; zero deletes this actor's vote. Votes never alter the
    /// Edge's status. A bot actor may not vote.
    pub fn vote_edge(
        &self,
        edge_id: &str,
        actor_pubkey: &[u8; 32],
        value: i64,
        created_at: i64,
    ) -> Result<DurableAck, StoreError> {
        if !(-1..=1).contains(&value) {
            return Err(StoreError::InvalidInput(
                "an edge vote must be -1, 0, or 1".to_string(),
            ));
        }
        let edge_id = edge_id.to_string();
        let actor_pubkey = *actor_pubkey;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => {
                    return Err(StoreError::InvalidInput(
                        "only a human actor may vote on an edge".to_string(),
                    ))
                }
                Some(ActorKind::Human) => {}
            }
            if queries::get_edge(tx, &edge_id)?.is_none() {
                return Err(StoreError::EdgeNotFound(edge_id));
            }
            if value == 0 {
                tx.execute(
                    "DELETE FROM edge_votes WHERE edge_id = ?1 AND actor_pubkey = ?2",
                    params![edge_id, actor_pubkey.as_slice()],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO edge_votes (edge_id, actor_pubkey, value, created_at) \
                     VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(edge_id, actor_pubkey) DO UPDATE SET \
                       value = excluded.value, created_at = excluded.created_at",
                    params![edge_id, actor_pubkey.as_slice(), value, created_at],
                )?;
            }
            Ok(None)
        })
    }

    /// Record one human clickthrough on an Edge. `direction` is `"out"` (source -> target) or
    /// `"in"` (target -> source). Walks are append-only and never change the Edge's status.
    pub fn record_edge_walk(
        &self,
        edge_id: &str,
        actor_pubkey: &[u8; 32],
        direction: &str,
        created_at: i64,
    ) -> Result<DurableAck, StoreError> {
        if direction != "out" && direction != "in" {
            return Err(StoreError::InvalidInput(
                "an edge walk direction must be \"out\" or \"in\"".to_string(),
            ));
        }
        let edge_id = edge_id.to_string();
        let actor_pubkey = *actor_pubkey;
        let direction = direction.to_string();
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => {
                    return Err(StoreError::InvalidInput(
                        "only a human actor may record an edge walk".to_string(),
                    ))
                }
                Some(ActorKind::Human) => {}
            }
            if queries::get_edge(tx, &edge_id)?.is_none() {
                return Err(StoreError::EdgeNotFound(edge_id));
            }
            tx.execute(
                "INSERT INTO edge_walks (edge_id, actor_pubkey, direction, created_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![edge_id, actor_pubkey.as_slice(), direction, created_at],
            )?;
            Ok(None)
        })
    }

    // ---- per-post Automerge history and node projection ---------------------------------------

    /// Append one Automerge change (plus an optional complete node-projection replacement) in a
    /// single transaction, returning a `DurableAck` whose `tx_id()` is the committed transaction.
    ///
    /// - The author must be a stored human actor; every persisted body change is human-authored.
    /// - `base_tx_id` must equal the post's current `MAX(tx_id)` inside the transaction
    ///   (`None` means no changes yet). A mismatch is [`StoreError::StaleBase`].
    /// - `tx_id` is SQLite `AUTOINCREMENT`, so committed post changes strictly increase.
    /// - A duplicate `(post_id, change_hash)` is [`StoreError::DuplicateChange`].
    /// - `nodes: Some(list)` replaces all `post_nodes` rows for the post with `list` at the new
    ///   `tx_id`; `nodes: None` leaves the existing projection untouched.
    pub fn append_change(&self, change: NewChange) -> Result<DurableAck, StoreError> {
        self.writer
            .write(move |tx| append_change_in_tx(tx, change).map(Some))
    }

    /// Write the one change a bot may author: the initial snapshot of a post it authored itself.
    ///
    /// This is the DSH turn-import path (an imported assistant response or concept post arrives
    /// whole; nothing of it is a human edit). Inside one transaction it requires
    ///
    /// - a stored **bot** actor (`Human` is [`StoreError::BotSnapshotRequiresBot`], unknown is
    ///   `ActorNotFound`),
    /// - a post whose `author_pubkey` is that same bot ([`StoreError::BotSnapshotAuthorMismatch`]
    ///   otherwise: a bot never writes into a human's or another bot's post),
    /// - `base_tx_id == None` **and** zero existing changes ([`StoreError::BotSnapshotNotFirst`]
    ///   otherwise), and
    /// - a change hash new to the post ([`StoreError::DuplicateChange`]).
    ///
    /// Afterwards the post has a history like any other: a second call is `BotSnapshotNotFirst`,
    /// `append_change` still refuses the bot, and a human edits on top with `append_change` using
    /// `base_tx_id = Some(tx_id)`. `nodes` replaces the projection exactly as in `append_change`.
    pub fn append_bot_initial_change(&self, change: NewChange) -> Result<DurableAck, StoreError> {
        self.writer
            .write(move |tx| append_bot_initial_change_in_tx(tx, change).map(Some))
    }

    /// List a post's changes in `tx_id` order. `after_tx_id` is exclusive; `None` returns every
    /// change for the post.
    pub fn list_changes(
        &self,
        post_id: &str,
        after_tx_id: Option<i64>,
    ) -> Result<Vec<PostChange>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::list_changes(conn, &post_id, after_tx_id))
    }

    /// List the current node projection for a post, ascending by ordinal.
    pub fn list_nodes(&self, post_id: &str) -> Result<Vec<PostNode>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::list_nodes(conn, &post_id))
    }

    // ---- retrieval: FTS5 search, bounded walk, context packet (schema v7) ----------------------

    /// Full-text search over every exportable post node (the `search` read).
    ///
    /// `query` is reduced to alphanumeric terms and matched with FTS5 `OR` semantics, ranked by
    /// bm25 (headings slightly boosted); see [`crate::store::search`]. Only nodes of posts that
    /// are neither pruned nor inside the recursive `vault_only` closure can ever be returned — the
    /// filter is part of the query, not of the ranking. `limit` is `1..=search::MAX_SEARCH_LIMIT`.
    /// A query without any alphanumeric character is an **empty result**, not an error.
    pub fn search(&self, query: &str, limit: usize) -> Result<search::SearchResult, StoreError> {
        let query = search::validate_query(query)?;
        if limit == 0 || limit > search::MAX_SEARCH_LIMIT {
            return Err(StoreError::InvalidInput(format!(
                "search limit must be between 1 and {}",
                search::MAX_SEARCH_LIMIT
            )));
        }
        self.writer
            .read(move |conn| search::search_in_conn(conn, &query, limit))
    }

    /// Rebuild the whole search index from the current `post_nodes` projection, in one
    /// transaction. Returns the number of indexed rows. The recovery path when the index and the
    /// projection disagree for any reason (nothing else reads the index before schema verify).
    pub fn rebuild_search_index(&self) -> Result<usize, StoreError> {
        self.writer.write_value(search::rebuild_in_tx)
    }

    /// Bounded, deterministic graph walk from `params.seed_ids` (the `walk` read). See
    /// [`crate::store::walk`].
    pub fn walk(&self, params: walk::WalkParams) -> Result<walk::WalkResult, StoreError> {
        self.writer
            .read(move |conn| walk::walk_in_conn(conn, &params))
    }

    /// Assemble a context packet: search → seeds → bounded expansion → rank → budget (the
    /// `buildContext` read). See [`crate::store::context`].
    pub fn build_context(
        &self,
        params: context::ContextParams,
    ) -> Result<context::ContextPacket, StoreError> {
        self.writer
            .read(move |conn| context::build_in_conn(conn, &params))
    }

    /// Store or replace the optional snapshot for a post. `tx_id` must reference an actual change
    /// of the same post. Change rows remain the lossless authority.
    pub fn store_snapshot(&self, snapshot: NewSnapshot) -> Result<DurableAck, StoreError> {
        let NewSnapshot {
            post_id,
            tx_id,
            bytes,
            created_at,
        } = snapshot;
        self.writer.write(move |tx| {
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }
            match queries::change_post_id(tx, tx_id)? {
                None => return Err(StoreError::ChangeNotFound(tx_id)),
                Some(owner) if owner != post_id => {
                    return Err(StoreError::TxPostMismatch {
                        object: "post_snapshot",
                        post_id,
                        tx_id,
                    })
                }
                Some(_) => {}
            }
            tx.execute(
                "INSERT INTO post_snapshots (post_id, tx_id, bytes, created_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(post_id) DO UPDATE SET \
                   tx_id = excluded.tx_id, bytes = excluded.bytes, created_at = excluded.created_at",
                params![post_id, tx_id, bytes, created_at],
            )?;
            Ok(None)
        })
    }

    /// Read the current snapshot for a post, if one has been stored.
    pub fn get_snapshot(&self, post_id: &str) -> Result<Option<PostSnapshot>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::get_snapshot(conn, &post_id))
    }

    /// Load everything a host needs to rebuild a post: the post row, its snapshot (if any), the
    /// changes after that snapshot, and its current node projection.
    pub fn load_post_state(&self, post_id: &str) -> Result<LoadedPost, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            let post = queries::get_post(conn, &post_id)?
                .ok_or_else(|| StoreError::PostNotFound(post_id.clone()))?;
            let snapshot = queries::get_snapshot(conn, &post_id)?;
            let after = snapshot.as_ref().map(|snapshot| snapshot.tx_id);
            let changes = queries::list_changes(conn, &post_id, after)?;
            let nodes = queries::list_nodes(conn, &post_id)?;
            Ok(LoadedPost {
                post,
                snapshot,
                changes,
                nodes,
            })
        })
    }

    // ---- L0 pulse batches and immutable L2 bursts ---------------------------------------------

    /// Validate and store one canonical `stet.pulse.batch.v1` payload.
    ///
    /// Validation covers schema/enum values, `doc_id == post_id`, contiguous `batch_seq` per
    /// session (starting at 1), one session across only one post, strictly increasing event `seq`
    /// (gaps are allowed), and required event envelope fields. The payload text is stored
    /// byte-for-byte as supplied. The derived `session_id`, `batch_seq`, and `schema` columns come
    /// from the validated payload, never from separate caller fields.
    pub fn ingest_pulse_batch(&self, batch: NewPulseBatch) -> Result<DurableAck, StoreError> {
        let NewPulseBatch {
            post_id,
            payload,
            received_at,
        } = batch;
        let parsed = parse_pulse_batch(&post_id, &payload)?;
        self.writer.write(move |tx| {
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }

            let existing = {
                let mut stmt = tx.prepare(
                    "SELECT post_id, batch_seq, payload FROM pulse_batches \
                     WHERE session_id = ?1 ORDER BY batch_seq",
                )?;
                let rows = stmt
                    .query_map(params![parsed.session_id], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            };

            for (existing_post, _, _) in &existing {
                if existing_post != &post_id {
                    return Err(StoreError::PulseSessionPostMismatch {
                        session_id: parsed.session_id,
                        existing_post_id: existing_post.clone(),
                        post_id,
                    });
                }
            }
            let expected = existing
                .iter()
                .map(|(_, sequence, _)| *sequence)
                .max()
                .unwrap_or(0)
                + 1;
            if parsed.batch_seq != expected {
                return Err(StoreError::PulseSequenceOutOfOrder {
                    session_id: parsed.session_id,
                    expected,
                    got: parsed.batch_seq,
                });
            }

            // Event seq is a session-wide ordering authority: it must not go backwards or repeat
            // across batch boundaries either (gaps are expected and explicit via `dropped`).
            let mut previous_event_seq = 0_i64;
            for (_, _, prior_payload) in &existing {
                let prior: serde_json::Value = serde_json::from_str(prior_payload).map_err(|_| {
                    StoreError::InvalidStoredValue(
                        "stored pulse batch payload is not valid JSON".into(),
                    )
                })?;
                if let Some(events) = prior.get("events").and_then(serde_json::Value::as_array) {
                    for event in events {
                        if let Some(seq) = event.get("seq").and_then(serde_json::Value::as_i64) {
                            previous_event_seq = previous_event_seq.max(seq);
                        }
                    }
                }
            }
            if let Some(first) = parsed.first_event_seq {
                if first <= previous_event_seq {
                    return Err(StoreError::InvalidPulse(format!(
                        "event seq {first} must be greater than the previous batch's last seq {previous_event_seq}"
                    )));
                }
            }

            tx.execute(
                "INSERT INTO pulse_batches \
                   (post_id, session_id, batch_seq, schema, payload, received_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    post_id,
                    parsed.session_id,
                    parsed.batch_seq,
                    PULSE_BATCH_SCHEMA,
                    payload,
                    received_at
                ],
            )?;
            Ok(None)
        })
    }

    /// List stored pulse batches for a post in insertion order.
    pub fn list_pulse_batches(&self, post_id: &str) -> Result<Vec<PulseBatchRow>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::list_pulse_batches(conn, &post_id))
    }

    /// Insert an immutable L2 `bursts` row.
    ///
    /// The redundant columns are validated against the same fields in `snapshot_json`; `tx_first`
    /// and `tx_last` must reference changes of `post_id`, with `tx_first <= tx_last`. The store
    /// assigns the `burst_id` and injects it into the stored DiffSnapshot JSON. Update and delete
    /// triggers keep the row immutable.
    pub fn insert_burst(&self, burst: NewBurst) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| {
            if !queries::post_exists(tx, &burst.post_id)? {
                return Err(StoreError::PostNotFound(burst.post_id.clone()));
            }
            if burst.node_id.is_empty() {
                return Err(StoreError::InvalidInput(
                    "burst node_id must be non-empty".into(),
                ));
            }
            if burst.tx_first > burst.tx_last {
                return Err(StoreError::InvalidInput(
                    "burst tx_first must be <= tx_last".into(),
                ));
            }
            for tx_id in [burst.tx_first, burst.tx_last] {
                match queries::change_post_id(tx, tx_id)? {
                    None => return Err(StoreError::ChangeNotFound(tx_id)),
                    Some(owner) if owner != burst.post_id => {
                        return Err(StoreError::TxPostMismatch {
                            object: "burst",
                            post_id: burst.post_id.clone(),
                            tx_id,
                        })
                    }
                    Some(_) => {}
                }
            }

            // Predict the AUTOINCREMENT id so burst_id can be injected before the INSERT (the
            // immutability trigger forbids updating snapshot_json afterwards). The single writer
            // transaction makes this prediction race-free.
            let sequence: Option<i64> = tx
                .query_row(
                    "SELECT seq FROM sqlite_sequence WHERE name = 'bursts'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let max_existing: i64 =
                tx.query_row("SELECT COALESCE(MAX(burst_id), 0) FROM bursts", [], |row| {
                    row.get(0)
                })?;
            let burst_id = sequence.unwrap_or(0).max(max_existing) + 1;

            let snapshot_json = validate_burst_snapshot(&burst, burst_id)?;

            tx.execute(
                "INSERT INTO bursts \
                   (burst_id, post_id, node_id, tx_first, tx_last, t_start_hw_us, t_end_hw_us, \
                    close_reason, high_friction, snapshot_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    burst_id,
                    burst.post_id,
                    burst.node_id,
                    burst.tx_first,
                    burst.tx_last,
                    burst.t_start_hw_us,
                    burst.t_end_hw_us,
                    burst.close_reason.as_str(),
                    if burst.high_friction { 1_i64 } else { 0_i64 },
                    snapshot_json,
                    burst.created_at
                ],
            )?;
            if tx.last_insert_rowid() != burst_id {
                return Err(StoreError::Internal(
                    "burst AUTOINCREMENT prediction disagreed with insert".into(),
                ));
            }
            Ok(None)
        })
    }

    /// List stored bursts for a post in insertion order.
    pub fn list_bursts(&self, post_id: &str) -> Result<Vec<BurstRow>, StoreError> {
        let post_id = post_id.to_string();
        self.writer
            .read(move |conn| queries::list_bursts(conn, &post_id))
    }

    // ---- WP4 taste foundation --------------------------------------------------------------

    /// Validate and insert one explicit human-authored style direction. Rules are pinned evidence:
    /// they are returned verbatim in every profile for their scope and never inferred or rewritten.
    pub fn add_taste_rule(&self, rule: NewTasteRule) -> Result<DurableAck, StoreError> {
        let NewTasteRule {
            rule_id,
            author_pubkey,
            scope,
            scope_ref,
            polarity,
            instruction,
            created_at,
        } = rule;
        validate_scope(&scope, &scope_ref).map_err(StoreError::InvalidInput)?;
        if !valid_rule_polarity(&polarity) {
            return Err(StoreError::InvalidInput(format!(
                "unknown taste-rule polarity: {polarity}"
            )));
        }
        if rule_id.trim().is_empty() || instruction.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "taste rule id and instruction must be non-empty".into(),
            ));
        }
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &author_pubkey)? {
                None => return Err(actor_not_found(&author_pubkey)),
                Some(ActorKind::Bot) => {
                    return Err(StoreError::InvalidInput(
                        "explicit taste rules require a human author".into(),
                    ))
                }
                Some(ActorKind::Human) => {}
            }
            tx.execute(
                "INSERT INTO taste_rules \
                 (rule_id, author_pubkey, scope, scope_ref, polarity, instruction, active, \
                  created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
                params![
                    rule_id,
                    author_pubkey.as_slice(),
                    scope,
                    scope_ref,
                    polarity,
                    instruction,
                    created_at
                ],
            )?;
            Ok(None)
        })
    }

    /// List every explicit taste rule (including inactive ones) by creation order and id.
    pub fn list_taste_rules(&self) -> Result<Vec<TasteRule>, StoreError> {
        self.writer.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT rule_id, author_pubkey, scope, scope_ref, polarity, instruction, active, \
                        created_at, updated_at \
                 FROM taste_rules ORDER BY created_at, rule_id",
            )?;
            let rows = statement.query_map([], |row| {
                let author: Vec<u8> = row.get(1)?;
                Ok(TasteRule {
                    rule_id: row.get(0)?,
                    author_pubkey: hex::encode(author),
                    scope: row.get(2)?,
                    scope_ref: row.get(3)?,
                    polarity: row.get(4)?,
                    instruction: row.get(5)?,
                    active: row.get::<_, i64>(6)? != 0,
                    created_at: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Pin or unpin an explicit rule without deleting its history. A future edit path can also
    /// update instruction text; this foundation needs only the enabled state.
    pub fn set_taste_rule_active(
        &self,
        rule_id: &str,
        active: bool,
        updated_at: i64,
    ) -> Result<DurableAck, StoreError> {
        let rule_id = rule_id.to_string();
        self.writer.write(move |tx| {
            let changed = tx.execute(
                "UPDATE taste_rules SET active = ?1, updated_at = ?2 WHERE rule_id = ?3",
                params![if active { 1_i64 } else { 0_i64 }, updated_at, rule_id],
            )?;
            if changed == 0 {
                return Err(StoreError::InvalidInput(format!(
                    "taste rule not found: {rule_id}"
                )));
            }
            Ok(None)
        })
    }

    /// Append one taste-evidence observation. Evidence is immutable; duplicates are rejected by the
    /// primary key. When post/node/tx are supplied, all three must exist, belong together, and the
    /// post must not be inside a `vault_only` subtree.
    pub fn add_taste_evidence(&self, evidence: NewTasteEvidence) -> Result<DurableAck, StoreError> {
        let NewTasteEvidence {
            evidence_id,
            kind,
            polarity,
            scope,
            scope_ref,
            subject,
            detail_json,
            post_id,
            node_id,
            tx_id,
            origin,
            observed_at,
        } = evidence;
        validate_scope(&scope, &scope_ref).map_err(StoreError::InvalidInput)?;
        if !valid_evidence_kind(&kind) {
            return Err(StoreError::InvalidInput(format!(
                "unknown taste-evidence kind: {kind}"
            )));
        }
        if !valid_evidence_polarity(&polarity) {
            return Err(StoreError::InvalidInput(format!(
                "unknown taste-evidence polarity: {polarity}"
            )));
        }
        if !valid_evidence_origin(&origin) {
            return Err(StoreError::InvalidInput(format!(
                "unknown taste-evidence origin: {origin}"
            )));
        }
        if evidence_id.trim().is_empty() || subject.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "taste evidence id and subject must be non-empty".into(),
            ));
        }
        let complete_source = post_id.is_some() && node_id.is_some() && tx_id.is_some();
        let absent_source = post_id.is_none() && node_id.is_none() && tx_id.is_none();
        if !complete_source && !absent_source {
            return Err(StoreError::InvalidInput(
                "taste evidence post_id, node_id and tx_id must be all present or all absent"
                    .into(),
            ));
        }
        self.writer.write(move |tx| {
            if let (Some(source_post), Some(source_node), Some(source_tx)) =
                (post_id.as_ref(), node_id.as_ref(), tx_id)
            {
                if has_vault_only_ancestor(tx, source_post)? {
                    return Err(StoreError::VaultOnly(source_post.clone()));
                }
                if !queries::post_exists(tx, source_post)? {
                    return Err(StoreError::PostNotFound(source_post.clone()));
                }
                match queries::change_post_id(tx, source_tx)? {
                    None => return Err(StoreError::ChangeNotFound(source_tx)),
                    Some(owner) if owner != *source_post => {
                        return Err(StoreError::TxPostMismatch {
                            object: "taste_evidence",
                            post_id: source_post.clone(),
                            tx_id: source_tx,
                        })
                    }
                    Some(_) => {}
                }
                let node_exists: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM post_nodes WHERE post_id = ?1 AND node_id = ?2",
                        params![source_post, source_node],
                        |row| row.get(0),
                    )
                    .optional()?;
                if node_exists.is_none() {
                    return Err(StoreError::InvalidInput(format!(
                        "taste evidence node {source_node} is not a current node of {source_post}"
                    )));
                }
            }
            tx.execute(
                "INSERT INTO taste_evidence \
                 (evidence_id, kind, polarity, scope, scope_ref, subject, detail_json, post_id, \
                  node_id, tx_id, origin, observed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    evidence_id,
                    kind,
                    polarity,
                    scope,
                    scope_ref,
                    subject,
                    detail_json,
                    post_id,
                    node_id,
                    tx_id,
                    origin,
                    observed_at
                ],
            )?;
            Ok(None)
        })
    }

    /// List the append-only evidence ledger in observation order.
    pub fn list_taste_evidence(&self) -> Result<Vec<TasteEvidence>, StoreError> {
        self.writer.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT evidence_id, kind, polarity, scope, scope_ref, subject, detail_json, \
                        post_id, node_id, tx_id, origin, observed_at \
                 FROM taste_evidence ORDER BY observed_at, evidence_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(TasteEvidence {
                    evidence_id: row.get(0)?,
                    kind: row.get(1)?,
                    polarity: row.get(2)?,
                    scope: row.get(3)?,
                    scope_ref: row.get(4)?,
                    subject: row.get(5)?,
                    detail_json: row.get(6)?,
                    post_id: row.get(7)?,
                    node_id: row.get(8)?,
                    tx_id: row.get(9)?,
                    origin: row.get(10)?,
                    observed_at: row.get(11)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Save one immutable, self-describing profile snapshot. The three redundant identity
    /// columns must agree with the parsed profile JSON.
    pub fn save_taste_snapshot(
        &self,
        snapshot: NewTasteSnapshot,
    ) -> Result<DurableAck, StoreError> {
        let NewTasteSnapshot {
            snapshot_id,
            scope,
            scope_ref,
            schema,
            algorithm_version,
            corpus_watermark,
            profile_json,
            created_at,
        } = snapshot;
        validate_scope(&scope, &scope_ref).map_err(StoreError::InvalidInput)?;
        if schema != TASTE_PROFILE_SCHEMA {
            return Err(StoreError::InvalidInput(format!(
                "taste snapshot schema must be {TASTE_PROFILE_SCHEMA}"
            )));
        }
        if snapshot_id.trim().is_empty()
            || algorithm_version.trim().is_empty()
            || corpus_watermark.trim().is_empty()
        {
            return Err(StoreError::InvalidInput(
                "taste snapshot id, algorithm_version and corpus_watermark must be non-empty"
                    .into(),
            ));
        }
        let profile: TasteProfile = serde_json::from_str(&profile_json).map_err(|error| {
            StoreError::InvalidInput(format!("taste profile_json is not a TasteProfile: {error}"))
        })?;
        if profile.schema != schema
            || profile.algorithm_version != algorithm_version
            || profile.corpus.corpus_watermark != corpus_watermark
        {
            return Err(StoreError::InvalidInput(
                "taste snapshot columns disagree with profile_json".into(),
            ));
        }
        self.writer.write(move |tx| {
            tx.execute(
                "INSERT INTO taste_snapshots \
                 (snapshot_id, scope, scope_ref, schema, algorithm_version, corpus_watermark, \
                  profile_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    snapshot_id,
                    scope,
                    scope_ref,
                    schema,
                    algorithm_version,
                    corpus_watermark,
                    profile_json,
                    created_at
                ],
            )?;
            Ok(None)
        })
    }

    /// The newest profile snapshot for one scope, if any.
    pub fn latest_taste_snapshot(
        &self,
        scope: &str,
        scope_ref: &str,
    ) -> Result<Option<TasteSnapshot>, StoreError> {
        validate_scope(scope, scope_ref).map_err(StoreError::InvalidInput)?;
        let scope = scope.to_string();
        let scope_ref = scope_ref.to_string();
        self.writer.read(move |conn| {
            let row = conn
                .query_row(
                    "SELECT snapshot_id, scope, scope_ref, schema, algorithm_version, \
                            corpus_watermark, profile_json, created_at \
                     FROM taste_snapshots WHERE scope = ?1 AND scope_ref = ?2 \
                     ORDER BY created_at DESC, snapshot_id DESC LIMIT 1",
                    params![scope, scope_ref],
                    |row| {
                        Ok(TasteSnapshot {
                            snapshot_id: row.get(0)?,
                            scope: row.get(1)?,
                            scope_ref: row.get(2)?,
                            schema: row.get(3)?,
                            algorithm_version: row.get(4)?,
                            corpus_watermark: row.get(5)?,
                            profile_json: row.get(6)?,
                            created_at: row.get(7)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// List every profile snapshot by record order.
    pub fn list_taste_snapshots(&self) -> Result<Vec<TasteSnapshot>, StoreError> {
        self.writer.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT snapshot_id, scope, scope_ref, schema, algorithm_version, corpus_watermark, \
                        profile_json, created_at \
                 FROM taste_snapshots ORDER BY created_at, snapshot_id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(TasteSnapshot {
                    snapshot_id: row.get(0)?,
                    scope: row.get(1)?,
                    scope_ref: row.get(2)?,
                    schema: row.get(3)?,
                    algorithm_version: row.get(4)?,
                    corpus_watermark: row.get(5)?,
                    profile_json: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Load the current node projection for a full-corpus taste pass.
    ///
    /// Every non-pruned post outside the recursive `vault_only` closure is eligible. `global`
    /// includes every board except the DSH import board ([`DSH_BOARD`]): imported DSH prompts and
    /// responses are the model's conversation, not the author's writing, so they never enter the
    /// taste corpus by default. An explicit `project` scope matching `posts.board`, or a
    /// `document` scope matching one post id, still reaches them. Ordering is stable (post id,
    /// ordinal, node id), so the analyzer's watermark is reproducible.
    pub fn load_taste_corpus(
        &self,
        scope: &str,
        scope_ref: &str,
    ) -> Result<Vec<TasteDocument>, StoreError> {
        validate_scope(scope, scope_ref).map_err(StoreError::InvalidInput)?;
        let scope = scope.to_string();
        let scope_ref = scope_ref.to_string();
        self.writer.read(move |conn| {
            let mut statement = conn.prepare(
                "WITH RECURSIVE private_post(post_id) AS ( \
                   SELECT post_id FROM posts WHERE vault_only = 1 \
                   UNION \
                   SELECT p.post_id FROM posts p JOIN private_post private \
                     ON p.parent_post_id = private.post_id \
                 ) \
                 SELECT n.post_id, n.node_id, n.tx_id, n.kind, n.text, n.attribution_json, p.board \
                 FROM post_nodes n JOIN posts p ON p.post_id = n.post_id \
                 WHERE p.visibility <> 'pruned' \
                   AND NOT EXISTS (SELECT 1 FROM private_post private \
                                   WHERE private.post_id = p.post_id) \
                 ORDER BY n.post_id, n.ordinal, n.node_id",
            )?;
            let rows = statement.query_map([], |row| {
                let document = TasteDocument {
                    post_id: row.get(0)?,
                    node_id: row.get(1)?,
                    tx_id: row.get(2)?,
                    kind: row.get(3)?,
                    text: row.get(4)?,
                    attribution_json: row.get(5)?,
                };
                let board: String = row.get(6)?;
                Ok((document, board))
            })?;
            let mut documents = Vec::new();
            for row in rows {
                let (document, board) = row?;
                let include = match scope.as_str() {
                    "global" => board != DSH_BOARD,
                    "project" => board == scope_ref,
                    "document" => document.post_id == scope_ref,
                    _ => false,
                };
                if include {
                    documents.push(document);
                }
            }
            Ok(documents)
        })
    }

    /// Run one deterministic full-corpus taste pass for `scope` and return the profile.
    ///
    /// This reads every eligible node (`load_taste_corpus`), applies the effective scoped rules and
    /// evidence, and never calls a model. Callers persist the result with `save_taste_snapshot`; the
    /// snapshot's unique watermark identity makes an unchanged repeat a no-op at that storage layer.
    /// Inputs inherit by scope: global inputs apply everywhere; project inputs apply to that board
    /// and its documents; document inputs apply only to that post.
    pub fn analyze_taste_corpus(
        &self,
        scope: &str,
        scope_ref: &str,
    ) -> Result<TasteProfile, StoreError> {
        validate_scope(scope, scope_ref).map_err(StoreError::InvalidInput)?;
        let documents = self.load_taste_corpus(scope, scope_ref)?;
        let project = if scope == "document" {
            self.list_posts()?
                .into_iter()
                .find(|post| post.post_id == scope_ref)
                .map(|post| post.board)
        } else {
            None
        };
        let rules: Vec<TasteRule> = self
            .list_taste_rules()?
            .into_iter()
            .filter(|rule| {
                scope_applies(
                    &rule.scope,
                    &rule.scope_ref,
                    scope,
                    scope_ref,
                    project.as_deref(),
                )
            })
            .collect();
        let evidence: Vec<TasteEvidence> = self
            .list_taste_evidence()?
            .into_iter()
            .filter(|row| {
                scope_applies(
                    &row.scope,
                    &row.scope_ref,
                    scope,
                    scope_ref,
                    project.as_deref(),
                )
            })
            .collect();
        Ok(analyze_taste(&documents, &rules, &evidence))
    }

    /// Run the deterministic full-corpus taste pass only when the injected scheduling policy says
    /// it is due.
    ///
    /// The caller provides `now_ms` (wall-clock scheduling belongs at the host edge), a unique
    /// `snapshot_id`, and a policy. This never calls a model. If the content and algorithm are
    /// unchanged, any due decision returns the existing immutable snapshot instead of trying
    /// to insert a duplicate identity.
    pub fn reanalyze_taste_if_due(
        &self,
        scope: &str,
        scope_ref: &str,
        now_ms: i64,
        snapshot_id: &str,
        policy: &ReanalysisPolicy,
        manual: bool,
    ) -> Result<Option<TasteSnapshot>, StoreError> {
        validate_scope(scope, scope_ref).map_err(StoreError::InvalidInput)?;
        let latest = self.latest_taste_snapshot(scope, scope_ref)?;
        let documents = self.load_taste_corpus(scope, scope_ref)?;
        let watermark = corpus_watermark(&documents);
        let decision = decide_taste_reanalysis(now_ms, latest.as_ref(), &watermark, policy, manual);
        if !matches!(decision, ReanalysisDecision::Due(_)) {
            return Ok(None);
        }
        // A manual refresh with identical content/algorithm has no new immutable identity to store.
        if let Some(existing) = &latest {
            if existing.corpus_watermark == watermark
                && existing.schema == TASTE_PROFILE_SCHEMA
                && existing.algorithm_version == crate::lineage::taste::TASTE_ALGORITHM_VERSION
            {
                return Ok(Some(existing.clone()));
            }
        }
        let profile = self.analyze_taste_corpus(scope, scope_ref)?;
        let profile_json = serde_json::to_string(&profile).map_err(|error| {
            StoreError::Internal(format!("serializing taste profile failed: {error}"))
        })?;
        let snapshot = NewTasteSnapshot {
            snapshot_id: snapshot_id.to_string(),
            scope: scope.to_string(),
            scope_ref: scope_ref.to_string(),
            schema: profile.schema.clone(),
            algorithm_version: profile.algorithm_version.clone(),
            corpus_watermark: profile.corpus.corpus_watermark.clone(),
            profile_json: profile_json.clone(),
            created_at: now_ms,
        };
        self.save_taste_snapshot(snapshot)?;
        Ok(Some(TasteSnapshot {
            snapshot_id: snapshot_id.to_string(),
            scope: scope.to_string(),
            scope_ref: scope_ref.to_string(),
            schema: profile.schema,
            algorithm_version: profile.algorithm_version,
            corpus_watermark: profile.corpus.corpus_watermark,
            profile_json,
            created_at: now_ms,
        }))
    }

    /// Persist one validated semantic lineage node for a high-friction burst.
    ///
    /// The record references an existing post, burst, and transaction that must share the same post;
    /// the post (and therefore its ancestry) must not be `vault_only`. This method never touches a
    /// post body, node projection, taste rule, or evidence row.
    pub fn add_lineage_node(&self, node: NewLineageNode) -> Result<DurableAck, StoreError> {
        let NewLineageNode {
            lineage_id,
            post_id,
            node_id,
            burst_id,
            tx_id,
            kind,
            before_text,
            after_text,
            summary,
            detail_json,
            created_at,
        } = node;
        if lineage_id.trim().is_empty() || node_id.trim().is_empty() || summary.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "lineage id, node_id and summary must be non-empty".into(),
            ));
        }
        serde_json::from_str::<serde_json::Value>(&detail_json).map_err(|error| {
            StoreError::InvalidInput(format!("lineage detail_json is not valid JSON: {error}"))
        })?;
        self.writer.write(move |tx| {
            if has_vault_only_ancestor(tx, &post_id)? {
                return Err(StoreError::VaultOnly(post_id.clone()));
            }
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }
            match queries::change_post_id(tx, tx_id)? {
                None => return Err(StoreError::ChangeNotFound(tx_id)),
                Some(owner) if owner != post_id => {
                    return Err(StoreError::TxPostMismatch {
                        object: "lineage_node",
                        post_id: post_id.clone(),
                        tx_id,
                    })
                }
                Some(_) => {}
            }
            let burst_post: Option<String> = tx
                .query_row(
                    "SELECT post_id FROM bursts WHERE burst_id = ?1",
                    params![burst_id],
                    |row| row.get(0),
                )
                .optional()?;
            match burst_post {
                None => {
                    return Err(StoreError::InvalidInput(format!(
                        "lineage burst not found: {burst_id}"
                    )))
                }
                Some(owner) if owner != post_id => {
                    return Err(StoreError::InvalidInput(format!(
                        "lineage burst {burst_id} belongs to post {owner}, not {post_id}"
                    )))
                }
                Some(_) => {}
            }
            tx.execute(
                "INSERT INTO lineage_nodes \
                 (lineage_id, post_id, node_id, burst_id, tx_id, kind, before_text, after_text, \
                  summary, detail_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    lineage_id,
                    post_id,
                    node_id,
                    burst_id,
                    tx_id,
                    kind.as_str(),
                    before_text,
                    after_text,
                    summary,
                    detail_json,
                    created_at
                ],
            )?;
            Ok(None)
        })
    }

    /// List immutable semantic lineage nodes for one post, oldest first.
    pub fn list_lineage_nodes(&self, post_id: &str) -> Result<Vec<LineageNode>, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            if has_vault_only_ancestor(conn, &post_id)? {
                return Err(StoreError::VaultOnly(post_id.clone()));
            }
            let mut statement = conn.prepare(
                "SELECT lineage_id, post_id, node_id, burst_id, tx_id, kind, before_text, \
                        after_text, summary, detail_json, created_at \
                 FROM lineage_nodes WHERE post_id = ?1 ORDER BY created_at, lineage_id",
            )?;
            let rows = statement.query_map(params![post_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, i64>(10)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (
                    lineage_id,
                    post_id,
                    node_id,
                    burst_id,
                    tx_id,
                    kind_text,
                    before_text,
                    after_text,
                    summary,
                    detail_json,
                    created_at,
                ) = row?;
                let kind = LineageKind::parse(&kind_text).ok_or_else(|| {
                    StoreError::InvalidStoredValue(format!("lineage kind {kind_text:?}"))
                })?;
                out.push(LineageNode {
                    lineage_id,
                    post_id,
                    node_id,
                    burst_id,
                    tx_id,
                    kind,
                    before_text,
                    after_text,
                    summary,
                    detail_json,
                    created_at,
                });
            }
            Ok(out)
        })
    }

    // ---- WP4 persistent margin cards --------------------------------------------------------

    /// Insert a bot-authored Active Mode proposal. The card is a reviewable row only; it never
    /// changes a post body or node projection. Reads/writes enforce the recursive vault-only gate.
    /// At most [`MARGIN_CARD_BUDGET`] unresolved proposals may exist on a post.
    pub fn add_margin_card(&self, card: NewMarginCard) -> Result<DurableAck, StoreError> {
        let NewMarginCard {
            card_id,
            post_id,
            target_node_id,
            author_pubkey,
            recipe,
            kind,
            body,
            diff_from,
            diff_to,
            rationale,
            evidence_json,
            created_at,
        } = card;
        if card_id.trim().is_empty()
            || target_node_id.trim().is_empty()
            || body.trim().is_empty()
            || rationale.trim().is_empty()
        {
            return Err(StoreError::InvalidInput(
                "card id, target, body and rationale must be non-empty".into(),
            ));
        }
        let recipe = Recipe::parse(&recipe).ok_or_else(|| {
            StoreError::InvalidInput("margin card recipe is not one of the five recipes".into())
        })?;
        let kind = CardKind::parse(&kind).ok_or_else(|| {
            StoreError::InvalidInput("margin card kind must be comment or inline_edit".into())
        })?;
        match kind {
            CardKind::Comment => {
                if diff_from.is_some() || diff_to.is_some() {
                    return Err(StoreError::InvalidInput(
                        "comment margin cards must not carry a diff".into(),
                    ));
                }
            }
            CardKind::InlineEdit => {
                let from = diff_from.as_deref().ok_or_else(|| {
                    StoreError::InvalidInput("inline_edit margin cards require diff_from".into())
                })?;
                let to = diff_to.as_deref().ok_or_else(|| {
                    StoreError::InvalidInput("inline_edit margin cards require diff_to".into())
                })?;
                if from == to || to.contains("\n\n") || to.contains("\r\n\r\n") {
                    return Err(StoreError::InvalidInput(
                        "inline_edit diff_to must differ and must not contain a blank line".into(),
                    ));
                }
            }
        }
        let evidence: serde_json::Value =
            serde_json::from_str(&evidence_json).map_err(|error| {
                StoreError::InvalidInput(format!("margin card evidence_json is invalid: {error}"))
            })?;
        if !evidence.is_object() {
            return Err(StoreError::InvalidInput(
                "margin card evidence_json must be an object".into(),
            ));
        }
        self.writer.write(move |tx| {
            if has_vault_only_ancestor(tx, &post_id)? {
                return Err(StoreError::VaultOnly(post_id.clone()));
            }
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }
            match queries::actor_kind(tx, &author_pubkey)? {
                None => return Err(actor_not_found(&author_pubkey)),
                Some(ActorKind::Human) => {
                    return Err(StoreError::InvalidInput(
                        "margin cards must be authored by a bot actor".into(),
                    ))
                }
                Some(ActorKind::Bot) => {}
            }
            let node_exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM post_nodes WHERE post_id = ?1 AND node_id = ?2",
                    params![post_id, target_node_id],
                    |row| row.get(0),
                )
                .optional()?;
            if node_exists.is_none() {
                return Err(StoreError::InvalidInput(format!(
                    "margin card target {target_node_id} is not a current node of {post_id}"
                )));
            }
            let unresolved: i64 = tx.query_row(
                "SELECT count(*) FROM margin_cards WHERE post_id = ?1 AND status = 'proposed'",
                params![post_id],
                |row| row.get(0),
            )?;
            if unresolved >= MARGIN_CARD_BUDGET as i64 {
                return Err(StoreError::InvalidInput(
                    "margin-card budget exceeded: 3 unresolved cards already exist".into(),
                ));
            }
            tx.execute(
                "INSERT INTO margin_cards \
                 (card_id, post_id, target_node_id, author_pubkey, recipe, kind, body, diff_from, \
                  diff_to, rationale, evidence_json, status, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'proposed', ?12)",
                params![
                    card_id,
                    post_id,
                    target_node_id,
                    author_pubkey.as_slice(),
                    recipe.as_str(),
                    kind.as_str(),
                    body,
                    diff_from,
                    diff_to,
                    rationale,
                    evidence_json,
                    created_at
                ],
            )?;
            Ok(None)
        })
    }

    /// List every margin card for a post, oldest first. The recursive vault-only gate is enforced.
    pub fn list_margin_cards(&self, post_id: &str) -> Result<Vec<MarginCard>, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            if has_vault_only_ancestor(conn, &post_id)? {
                return Err(StoreError::VaultOnly(post_id.clone()));
            }
            let mut statement = conn.prepare(
                "SELECT card_id, post_id, target_node_id, author_pubkey, recipe, kind, body, \
                        diff_from, diff_to, rationale, evidence_json, status, created_at, \
                        resolved_at, resolved_by, resolution_tx_id \
                 FROM margin_cards WHERE post_id = ?1 ORDER BY created_at, card_id",
            )?;
            let rows = statement.query_map(params![post_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, Option<i64>>(13)?,
                    row.get::<_, Option<Vec<u8>>>(14)?,
                    row.get::<_, Option<i64>>(15)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (
                    card_id,
                    post_id,
                    target_node_id,
                    author_bytes,
                    recipe,
                    kind,
                    body,
                    diff_from,
                    diff_to,
                    rationale,
                    evidence_json,
                    status_text,
                    created_at,
                    resolved_at,
                    resolved_by_bytes,
                    resolution_tx_id,
                ) = row?;
                let author_pubkey: [u8; 32] = author_bytes.try_into().map_err(|_| {
                    StoreError::InvalidStoredValue(
                        "margin card author_pubkey is not 32 bytes".into(),
                    )
                })?;
                let resolved_by: Option<[u8; 32]> = resolved_by_bytes
                    .map(|bytes| {
                        bytes.try_into().map_err(|_| {
                            StoreError::InvalidStoredValue(
                                "margin card resolved_by is not 32 bytes".into(),
                            )
                        })
                    })
                    .transpose()?;
                out.push(MarginCard {
                    card_id,
                    post_id,
                    target_node_id,
                    author_pubkey,
                    recipe,
                    kind,
                    body,
                    diff_from,
                    diff_to,
                    rationale,
                    evidence_json,
                    status: MarginCardStatus::parse(&status_text)?,
                    created_at,
                    resolved_at,
                    resolved_by,
                    resolution_tx_id,
                });
            }
            Ok(out)
        })
    }

    /// Look up one margin card by id. Missing ids return `None`; vault-only reads are refused.
    pub fn get_margin_card(&self, card_id: &str) -> Result<Option<MarginCard>, StoreError> {
        let lookup_id = card_id.to_string();
        let post_id: Option<String> = self.writer.read(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT post_id FROM margin_cards WHERE card_id = ?1",
                    params![lookup_id],
                    |row| row.get(0),
                )
                .optional()?)
        })?;
        let Some(post_id) = post_id else {
            return Ok(None);
        };
        Ok(self
            .list_margin_cards(&post_id)?
            .into_iter()
            .find(|card| card.card_id == card_id))
    }

    /// Number of unresolved (`proposed`) cards on one post. Vault-only reads are refused.
    pub fn count_unresolved_margin_cards(&self, post_id: &str) -> Result<usize, StoreError> {
        let post_id = post_id.to_string();
        self.writer.read(move |conn| {
            if has_vault_only_ancestor(conn, &post_id)? {
                return Err(StoreError::VaultOnly(post_id.clone()));
            }
            let count: i64 = conn.query_row(
                "SELECT count(*) FROM margin_cards WHERE post_id = ?1 AND status = 'proposed'",
                params![post_id],
                |row| row.get(0),
            )?;
            Ok(count as usize)
        })
    }

    /// Resolve a proposed card by a human decision.
    ///
    /// `accepted` / `modified` require a `resolution_tx_id` from the same post (the human-authored
    /// change that applied the proposal); `dismissed` requires none. Nothing here writes a body.
    pub fn resolve_margin_card(
        &self,
        card_id: &str,
        actor_pubkey: &[u8; 32],
        status: MarginCardStatus,
        resolution_tx_id: Option<i64>,
        resolved_at: i64,
    ) -> Result<DurableAck, StoreError> {
        if status == MarginCardStatus::Proposed {
            return Err(StoreError::InvalidInput(
                "cannot resolve a margin card to proposed".into(),
            ));
        }
        let actor_pubkey = *actor_pubkey;
        let card_id = card_id.to_string();
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => {
                    return Err(StoreError::InvalidInput(
                        "only a human may resolve a margin card".into(),
                    ))
                }
                Some(ActorKind::Human) => {}
            }
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT post_id, status FROM margin_cards WHERE card_id = ?1",
                    params![card_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((post_id, current_status)) = row else {
                return Err(StoreError::InvalidInput(format!(
                    "margin card not found: {card_id}"
                )));
            };
            if current_status != "proposed" {
                return Err(StoreError::InvalidInput(format!(
                    "margin card {card_id} is already {current_status}"
                )));
            }
            let accepted = matches!(
                status,
                MarginCardStatus::Accepted | MarginCardStatus::Modified
            );
            match (accepted, resolution_tx_id) {
                (true, Some(tx_id)) => match queries::change_post_id(tx, tx_id)? {
                    None => return Err(StoreError::ChangeNotFound(tx_id)),
                    Some(owner) if owner != post_id => {
                        return Err(StoreError::TxPostMismatch {
                            object: "margin_card",
                            post_id,
                            tx_id,
                        })
                    }
                    Some(_) => {}
                },
                (true, None) => {
                    return Err(StoreError::InvalidInput(
                        "accepted/modified cards require a resolution_tx_id".into(),
                    ))
                }
                (false, Some(_)) => {
                    return Err(StoreError::InvalidInput(
                        "dismissed cards must not reference a post change".into(),
                    ))
                }
                (false, None) => {}
            }
            tx.execute(
                "UPDATE margin_cards SET status = ?1, resolved_at = ?2, resolved_by = ?3, \
                  resolution_tx_id = ?4 WHERE card_id = ?5",
                params![
                    status.as_str(),
                    resolved_at,
                    actor_pubkey.as_slice(),
                    resolution_tx_id,
                    card_id
                ],
            )?;
            Ok(None)
        })
    }

    /// Atomically accept or modify a proposed `inline_edit` margin card.
    ///
    /// One writer transaction validates the human actor, card status/kind, target node and its
    /// current text, builds a replacement `post_nodes` projection preserving every other node's
    /// ordinal/kind/attribution, appends the human-authored change, and resolves the card to
    /// `accepted` (exact card `diff_to`) or `modified` (any other human text). Any validation failure
    /// rolls back the change and leaves the card proposed. The returned ack's `tx_id()` is the
    /// new change and the card's `resolution_tx_id`.
    pub fn apply_margin_card(
        &self,
        application: ApplyMarginCard,
    ) -> Result<DurableAck, StoreError> {
        let ApplyMarginCard {
            card_id,
            actor_pubkey,
            replacement_text,
            change_hash,
            heads,
            change_bytes,
            now_ms,
        } = application;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &actor_pubkey)? {
                None => return Err(actor_not_found(&actor_pubkey)),
                Some(ActorKind::Bot) => return Err(StoreError::BotCannotAuthorChange),
                Some(ActorKind::Human) => {}
            }

            struct CardRow {
                post_id: String,
                kind: String,
                target_node_id: String,
                diff_from: Option<String>,
                diff_to: Option<String>,
                current_status: String,
                created_at: i64,
            }

            let row = tx
                .query_row(
                    "SELECT post_id, kind, target_node_id, diff_from, diff_to, status, created_at \
                     FROM margin_cards WHERE card_id = ?1",
                    params![card_id],
                    |row| {
                        Ok(CardRow {
                            post_id: row.get(0)?,
                            kind: row.get(1)?,
                            target_node_id: row.get(2)?,
                            diff_from: row.get(3)?,
                            diff_to: row.get(4)?,
                            current_status: row.get(5)?,
                            created_at: row.get(6)?,
                        })
                    },
                )
                .optional()?;
            let Some(CardRow {
                post_id,
                kind,
                target_node_id,
                diff_from,
                diff_to,
                current_status,
                created_at,
            }) = row
            else {
                return Err(StoreError::InvalidInput(format!(
                    "margin card not found: {card_id}"
                )));
            };
            if has_vault_only_ancestor(tx, &post_id)? {
                return Err(StoreError::VaultOnly(post_id));
            }
            if current_status != "proposed" {
                return Err(StoreError::InvalidInput(format!(
                    "margin card {card_id} is already {current_status}"
                )));
            }
            if kind != "inline_edit" {
                return Err(StoreError::InvalidInput(format!(
                    "margin card {card_id} is not an inline_edit card"
                )));
            }
            let from = diff_from.ok_or_else(|| {
                StoreError::InvalidInput(format!("margin card {card_id} has no diff_from"))
            })?;
            let to = diff_to.ok_or_else(|| {
                StoreError::InvalidInput(format!("margin card {card_id} has no diff_to"))
            })?;
            if replacement_text == from {
                return Err(StoreError::InvalidInput(
                    "the accepted text must differ from the current node text".into(),
                ));
            }
            if now_ms < created_at {
                return Err(StoreError::InvalidInput(
                    "the margin card resolution cannot precede its creation".into(),
                ));
            }

            let nodes = queries::list_nodes(tx, &post_id)?;
            let target = nodes
                .iter()
                .find(|node| node.node_id == target_node_id)
                .ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        "margin card {card_id} target node is missing"
                    ))
                })?;
            if target.text != from {
                return Err(StoreError::InvalidInput(format!(
                    "margin card {card_id} target text changed; it was not applied"
                )));
            }
            let new_nodes: Vec<NodeInput> = nodes
                .iter()
                .map(|node| NodeInput {
                    node_id: node.node_id.clone(),
                    ordinal: node.ordinal,
                    kind: node.kind,
                    text: if node.node_id == target_node_id {
                        replacement_text.clone()
                    } else {
                        node.text.clone()
                    },
                    attribution_json: node.attribution_json.clone(),
                })
                .collect();
            let base_tx_id = queries::max_tx_id(tx, &post_id)?;
            let tx_id = append_change_in_tx(
                tx,
                NewChange {
                    post_id,
                    author_pubkey: actor_pubkey,
                    change_hash,
                    heads,
                    change_bytes,
                    created_at: now_ms,
                    base_tx_id,
                    nodes: Some(new_nodes),
                },
            )?;
            let status = if replacement_text == to {
                MarginCardStatus::Accepted
            } else {
                MarginCardStatus::Modified
            };
            let updated = tx.execute(
                "UPDATE margin_cards SET status = ?1, resolved_at = ?2, resolved_by = ?3, \
                  resolution_tx_id = ?4 WHERE card_id = ?5 AND status = 'proposed'",
                params![
                    status.as_str(),
                    now_ms,
                    actor_pubkey.as_slice(),
                    tx_id,
                    card_id
                ],
            )?;
            if updated != 1 {
                return Err(StoreError::InvalidInput(format!(
                    "margin card {card_id} was resolved concurrently"
                )));
            }
            Ok(Some(tx_id))
        })
    }
}

/// At most three unresolved margin cards per post (the storage-side copy of the runner budget).
pub const MARGIN_CARD_BUDGET: usize = 3;

fn scope_applies(
    input_scope: &str,
    input_ref: &str,
    target_scope: &str,
    target_ref: &str,
    project: Option<&str>,
) -> bool {
    if input_scope == "global" {
        return true;
    }
    if target_scope == "global" {
        return false;
    }
    if input_scope == target_scope {
        return input_ref == target_ref;
    }
    target_scope == "document"
        && input_scope == "project"
        && project.is_some_and(|board| board == input_ref)
}

/// Common connection setup for file and in-memory vaults.
fn configure(conn: &mut Connection, key: &Key, file_backed: bool) -> Result<(), StoreError> {
    schema::set_busy_timeout(conn)?;
    schema::unlock(conn, key)?;
    schema::apply_pragmas(conn, file_backed)?;
    schema::setup_schema(conn)
}
