//! Errors returned by the encrypted store.

/// Every way an open, read, or write through [`crate::store::Vault`] can fail.
///
/// SQLite constraint failures (CHECK, UNIQUE, FOREIGN KEY, and trigger `RAISE(ABORT)`) surface as
/// [`StoreError::Sqlite`] with SQLite's own message intact, so callers can tell a cycle abort from
/// a missing foreign key if they need to. The store-specific variants cover fail-closed key and
/// schema checks and the authorship/staleness rules the store enforces itself.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite/SQLCipher returned an error. Constraint and trigger failures are wrapped here.
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// The file could not be decrypted with the supplied key (or is not a SQLCipher database).
    #[error("wrong vault key, or the database is not a SQLCipher database")]
    WrongKey,

    /// The linked SQLite library does not report a SQLCipher cipher version.
    #[error("SQLCipher is not available in this build")]
    NotSqlcipher,

    /// The linked SQLite library was compiled without FTS5, so the v7 search index cannot be
    /// created. The vault is left untouched (nothing was written).
    #[error("SQLite FTS5 is not available in this build; the search index cannot be created")]
    FtsUnavailable,

    /// A key was supplied but is not exactly 32 bytes.
    #[error("vault key must be exactly 32 bytes")]
    KeyLength,

    /// A hex key was supplied but is not 64 valid hex characters.
    #[error("vault key hex must be 64 hex characters")]
    InvalidKeyHex,

    /// `PRAGMA user_version` does not match the schema this build understands.
    #[error("vault schema version mismatch: found {found}, expected {expected}")]
    SchemaVersion {
        /// The version stored in the database.
        found: i64,
        /// The version this build emits and expects.
        expected: i64,
    },

    /// The database has user objects but `user_version` is zero, so it cannot be adopted safely.
    #[error("vault schema is unversioned but already contains user objects")]
    UnversionedSchema,

    /// A versioned vault is missing an object required by the locked schema.
    #[error("vault schema is incomplete: missing {0}")]
    SchemaIncomplete(String),

    /// A schema migration was refused because existing rows would violate a constraint the new
    /// version adds. The transaction rolled back: the vault is unchanged and still at `from`.
    #[error("schema migration v{from} -> v{to} refused: {reason}")]
    MigrationBlocked {
        /// The `user_version` the vault still carries.
        from: i64,
        /// The version the migration was moving to.
        to: i64,
        /// Which rows conflict and what to do about it.
        reason: String,
    },

    /// A required connection pragma did not take the locked value.
    #[error("pragma {pragma} did not take the locked value (expected {expected}, got {got})")]
    Pragma {
        /// The pragma name.
        pragma: &'static str,
        /// The required value.
        expected: &'static str,
        /// The value SQLite reported.
        got: String,
    },

    /// The single writer actor has been shut down, or its thread is gone.
    #[error("vault writer queue is closed")]
    QueueClosed,

    /// The writer thread panicked; no further writes are accepted.
    #[error("vault writer thread panicked")]
    WriterPanicked,

    /// An internal invariant failed (a bug, not caller input).
    #[error("internal store error: {0}")]
    Internal(String),

    /// An enum or id value read back from SQLite is not valid.
    #[error("invalid stored value: {0}")]
    InvalidStoredValue(String),

    /// Caller input failed store-level validation that is not expressed by SQLite.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The referenced actor does not exist. Actor kind is always looked up by pubkey.
    #[error("actor not found: {0}")]
    ActorNotFound(String),

    /// The referenced post does not exist.
    #[error("post not found: {0}")]
    PostNotFound(String),

    /// The referenced edge does not exist.
    #[error("edge not found: {0}")]
    EdgeNotFound(String),

    /// The referenced post change does not exist.
    #[error("post change not found: tx_id {0}")]
    ChangeNotFound(i64),

    /// Only a human actor may reparent a post.
    #[error("only a human actor may reparent a post")]
    ReparentRequiresHuman,

    /// Only a human actor may change a post's visibility.
    #[error("only a human actor may change the visibility of a post")]
    VisibilityRequiresHuman,

    /// A bot may create an edge only as `proposed`.
    #[error("a bot may create an edge only as proposed (requested {requested})")]
    BotEdgeStatusForbidden {
        /// The status the caller asked for.
        requested: &'static str,
    },

    /// A bot may not change any edge's status (not its own and not another bot's).
    #[error("a bot may not change an edge's status")]
    BotCannotChangeEdgeStatus,

    /// The Arrow would break a graph invariant over the active (`proposed` + `canon`) edges: a
    /// occupied `(source, target, edge_type, anchor)` slot, a second functional Arrow on one
    /// source (`alias_of` / `next` / `starts` / `answers`), or a cycle (`subtag_of` ∪ `alias_of`,
    /// `next`, `answers`). The message names the Arrow and the rule.
    #[error("edge conflict: {0}")]
    EdgeConflict(String),

    /// The edge type is no longer part of the vocabulary (`tag` was dissolved into `subtag_of`
    /// in v6). No new row may carry it, whatever its status.
    #[error("edge type {0} is not accepted; file the post under a concept with subtag_of")]
    EdgeTypeRejected(String),

    /// Only a stored bot actor may write a bot initial snapshot.
    #[error("only a bot actor may write an initial snapshot")]
    BotSnapshotRequiresBot,

    /// A bot may write the initial snapshot only of a post it authored itself.
    #[error("post {0} was authored by another actor; a bot may snapshot only its own post")]
    BotSnapshotAuthorMismatch(String),

    /// The post already has changes (or the caller named a base), so this is not the first
    /// snapshot. Later bot edits stay impossible; a human edits through `append_change`.
    #[error("post {post_id} is past its first change (latest tx {current_tx_id:?}, base_tx_id {base_tx_id:?}); a bot may write only the initial snapshot")]
    BotSnapshotNotFirst {
        /// The post that already has a history.
        post_id: String,
        /// The `base_tx_id` the caller supplied; the initial snapshot requires `None`.
        base_tx_id: Option<i64>,
        /// The post's current `MAX(tx_id)`; the initial snapshot requires `None`.
        current_tx_id: Option<i64>,
    },

    /// Every change to main post text must be authored by a human actor.
    #[error("a bot may not author a post change")]
    BotCannotAuthorChange,

    /// `base_tx_id` did not equal the post's current `MAX(tx_id)` when the write transaction ran.
    #[error("stale base_tx_id for post {post_id}: expected {expected:?}, current {actual:?}")]
    StaleBase {
        /// The post whose change stream moved.
        post_id: String,
        /// The value the caller supplied as its base.
        expected: Option<i64>,
        /// The current `MAX(tx_id)` for the post at commit time.
        actual: Option<i64>,
    },

    /// The same `(post_id, change_hash)` is already stored.
    #[error("duplicate change for post {post_id}: change hash already stored")]
    DuplicateChange {
        /// The post receiving the duplicate change.
        post_id: String,
    },

    /// A snapshot or burst pointed at a transaction that belongs to a different post.
    #[error("{object} refers to tx_id {tx_id}, which does not belong to post {post_id}")]
    TxPostMismatch {
        /// `post_snapshot` or `burst`.
        object: &'static str,
        /// The post the row is about.
        post_id: String,
        /// The transaction id the row references.
        tx_id: i64,
    },

    /// The recursive privacy gate refused this post (the target or an ancestor is `vault_only`).
    #[error("post {0} is vault_only through itself or an ancestor; export/read refused")]
    VaultOnly(String),

    /// The pulse JSON failed L0 envelope validation.
    #[error("invalid pulse batch: {0}")]
    InvalidPulse(String),

    /// A pulse batch arrived out of order for its session.
    #[error(
        "pulse batch_seq for session {session_id} out of order: expected {expected}, got {got}"
    )]
    PulseSequenceOutOfOrder {
        /// The session id.
        session_id: String,
        /// The next contiguous batch sequence number.
        expected: i64,
        /// The sequence number presented.
        got: i64,
    },

    /// A session id from one post was reused for a different post.
    #[error("pulse session {session_id} belongs to post {existing_post_id}, not {post_id}")]
    PulseSessionPostMismatch {
        /// The session id.
        session_id: String,
        /// The post already using the session.
        existing_post_id: String,
        /// The post presented with the same session id.
        post_id: String,
    },

    /// A burst field disagrees with the corresponding field in its `snapshot_json`.
    #[error("burst {column} disagrees with the DiffSnapshot JSON")]
    BurstSnapshotMismatch {
        /// The redundant column that disagrees.
        column: String,
    },

    /// A DSH turn import was refused because the vault already holds a different or partial
    /// version of that turn: the post behind `source_ref` exists with another content hash, only
    /// one of the prompt/response pair exists, or a deterministic import id is taken by another
    /// row. Nothing was written (the import is one transaction); the message says what to do.
    #[error("dsh import conflict at {source_ref}: {reason}")]
    DshImportConflict {
        /// The `dsh:v1:…` source reference (or id) the conflict is about.
        source_ref: String,
        /// What the vault holds and why it does not match the import.
        reason: String,
    },
}
