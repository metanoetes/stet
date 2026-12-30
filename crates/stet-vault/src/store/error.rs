//! Errors returned by the encrypted store.

/// Every way an open, read, or write through [`crate::v8::Vault`] can fail.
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

    /// Every change to main post text must be authored by a human actor.
    #[error("a bot may not author a post change")]
    BotCannotAuthorChange,

    /// The recursive privacy gate refused this post (the target or an ancestor is `vault_only`).
    #[error("post {0} is vault_only through itself or an ancestor; export/read refused")]
    VaultOnly(String),

    /// The pulse JSON failed L0 envelope validation.
    #[error("invalid pulse batch: {0}")]
    InvalidPulse(String),
}
