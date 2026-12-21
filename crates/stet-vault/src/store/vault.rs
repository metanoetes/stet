//! The encrypted vault: one SQLCipher connection owned by one writer thread, with all public
//! read/write APIs going through that actor.

use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};

use super::error::StoreError;
use super::key::Key;
use super::model::{
    Actor, ActorKind, BurstRow, EdgeStatus, LoadedPost, NewActor, NewBurst, NewChange, NewEdge,
    NewPost, NewPulseBatch, NewSnapshot, Post, PostChange, PostEdge, PostNode, PostSnapshot,
    PulseBatchRow, Visibility,
};
use super::queries;
use super::schema::{self, PragmaState, SCHEMA_VERSION};
use super::validate::{parse_pulse_batch, validate_burst_snapshot, PULSE_BATCH_SCHEMA};
use super::writer::{DurableAck, Writer};

const VAULT_ONLY_CLOSURE_SQL: &str = "
WITH RECURSIVE ancestors(post_id) AS (
  SELECT ?1
  UNION
  SELECT p.parent_post_id FROM posts p JOIN ancestors a ON p.post_id = a.post_id
  WHERE p.parent_post_id IS NOT NULL
)
SELECT EXISTS (SELECT 1 FROM ancestors a JOIN posts p ON p.post_id = a.post_id WHERE p.vault_only = 1)";

fn has_vault_only_ancestor(conn: &Connection, post_id: &str) -> Result<bool, StoreError> {
    let flag: i64 = conn.query_row(VAULT_ONLY_CLOSURE_SQL, params![post_id], |row| row.get(0))?;
    Ok(flag != 0)
}

fn actor_not_found(pubkey: &[u8; 32]) -> StoreError {
    StoreError::ActorNotFound(hex::encode(pubkey))
}

/// An open encrypted vault. Dropping it drains queued writes, stops the writer thread, and closes
/// the SQLCipher connection. [`Vault::close`] does the same with an explicit error.
pub struct Vault {
    writer: Writer,
}

impl Vault {
    /// Open (creating if absent) the encrypted database at `path` with the injected 32-byte `key`.
    ///
    /// On a fresh file this emits the locked schema and sets `PRAGMA user_version = 1`. On an
    /// initialized file it verifies the version and required objects (idempotent setup). A wrong
    /// key, a non-SQLCipher build, a mismatched `user_version`, or an unversioned non-empty
    /// database all fail closed. No OS keychain or keyring crate is touched.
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

    // ---- associative edges (cycles allowed) ---------------------------------------------------

    /// Create an associative edge. The author's stored `actors.kind` decides status rules:
    /// a human defaults to `canon` (and may request a status), a bot may only be `proposed`.
    /// Unknown author pubkeys are rejected. Edge cycles are legal and never treated as ancestry.
    pub fn create_edge(&self, edge: NewEdge) -> Result<DurableAck, StoreError> {
        let NewEdge {
            edge_id,
            source_post_id,
            target_post_id,
            edge_type,
            author_pubkey,
            rationale,
            status,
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
            tx.execute(
                "INSERT INTO post_edges \
                   (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    edge_id,
                    source_post_id,
                    target_post_id,
                    edge_type,
                    author_pubkey.as_slice(),
                    rationale,
                    status.as_str(),
                    created_at
                ],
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

    /// List all edges in creation order.
    pub fn list_edges(&self) -> Result<Vec<PostEdge>, StoreError> {
        self.writer.read(queries::list_edges)
    }

    /// Decide an edge's status as a human actor. The actor kind is looked up from `actors`;
    /// a bot is refused for every edge (its own and every other bot's). Human decisions on
    /// proposed bot edges are recorded here and remain the edge's provenance.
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
            if queries::get_edge(tx, &edge_id)?.is_none() {
                return Err(StoreError::EdgeNotFound(edge_id));
            }
            tx.execute(
                "UPDATE post_edges SET status = ?1 WHERE edge_id = ?2",
                params![status.as_str(), edge_id],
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
        let NewChange {
            post_id,
            author_pubkey,
            change_hash,
            heads,
            change_bytes,
            created_at,
            base_tx_id,
            nodes,
        } = change;
        self.writer.write(move |tx| {
            match queries::actor_kind(tx, &author_pubkey)? {
                None => return Err(actor_not_found(&author_pubkey)),
                Some(ActorKind::Bot) => return Err(StoreError::BotCannotAuthorChange),
                Some(ActorKind::Human) => {}
            }
            if !queries::post_exists(tx, &post_id)? {
                return Err(StoreError::PostNotFound(post_id.clone()));
            }

            let current = queries::max_tx_id(tx, &post_id)?;
            if current != base_tx_id {
                return Err(StoreError::StaleBase {
                    post_id: post_id.clone(),
                    expected: base_tx_id,
                    actual: current,
                });
            }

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
                for node in nodes {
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
            }

            Ok(Some(tx_id))
        })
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
}

/// Common connection setup for file and in-memory vaults.
fn configure(conn: &mut Connection, key: &Key, file_backed: bool) -> Result<(), StoreError> {
    schema::set_busy_timeout(conn)?;
    schema::unlock(conn, key)?;
    schema::apply_pragmas(conn, file_backed)?;
    schema::setup_schema(conn)
}
