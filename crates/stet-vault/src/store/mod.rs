//! The encrypted vault store (WP2).
//!
//! This module owns SQLCipher, the locked `docs/CORE_SCHEMA.md` SQLite STRICT schema, a single
//! writer queue, durable acknowledgements, the causal post tree and associative edges, per-post
//! Automerge change/snapshot rows, and ingestion of canonical L0 pulse batches.
//!
//! - **Keys are injected.** There is no OS keychain call, keyring dependency, environment lookup,
//!   or key file here. Tests construct a [`Key`] directly.
//! - **Fail closed.** A missing/wrong key, a non-SQLCipher build, an unexpected `user_version`, or
//!   an unversioned non-empty database refuses to open. The recursive `vault_only` gate refuses a
//!   post when itself or any causal ancestor is private.
//! - **One writer.** A dedicated thread owns the only SQLCipher connection. Writes are submitted
//!   through its channel; [`DurableAck`] is returned only after the SQL transaction commits under
//!   `synchronous=FULL` in WAL mode. Reads go through the same actor, so this crate never opens a
//!   second writer.
//! - **Authorization lives in the store.** Actor kind is looked up by pubkey from `actors`; it is
//!   never trusted from a caller. Bots may create only `proposed` edges, cannot change any edge's
//!   status, cannot reparent, and cannot author body changes (beyond one initial snapshot of a
//!   post they authored). Humans decide edge status.
//! - **Graph invariants live in the store.** `create_edge` / `set_edge_status` check the active
//!   (`proposed` + `canon`) graph inside the writer transaction: one Arrow per
//!   `(source, target, type, anchor)` slot, functional `alias_of` / `next` / `starts` / `answers`,
//!   acyclic `subtag_of` (+ `alias_of`) / `next` / `answers`, and no new `tag`. A violation is
//!   [`StoreError::EdgeConflict`]; pruning is always allowed.
//!
//! The one trusted path that writes bot-authored `canon` Arrows is the DSH turn import
//! ([`Vault::import_dsh_turn`], module `dsh_import`): it records event-log facts (which response
//! answered which prompt, the order of messages) in a single idempotent transaction, and still
//! runs every active-graph invariant. See that module's docs for the standing decision.
//!
//! **Retrieval (schema v7).** [`search`] keeps an FTS5 index over `post_nodes` in step with the
//! projection writer and answers `Vault::search` behind the same export gate; [`walk`] is a
//! bounded, deterministic Arrow traversal; [`context`] assembles the plain-text context packet
//! from search → seeds → expansion → rank → budget. None of them injects anything anywhere.
//!
//! See `docs/CORE_SCHEMA.md` for the binding table, trigger, and privacy contract.

mod dsh_import;
mod edges;
mod error;
mod key;
mod model;
mod queries;
pub(crate) mod schema;
mod validate;
mod vault;
mod writer;

pub mod context;
pub mod search;
pub mod walk;

pub use dsh_import::{
    DshImportResult, DshTurnImport, DSH_BOARD, DSH_IMPORT_CHANGE_SCHEMA, DSH_IMPORT_EDGE_ORIGIN,
    DSH_SOURCE_SCHEME,
};
pub use error::StoreError;
pub use key::Key;
pub use model::{
    Actor, ActorKind, ApplyMarginCard, BurstRow, CloseReason, EdgeStatus, EdgeVoteTally,
    EdgeWalkTally, LoadedPost, MarginCard, MarginCardStatus, NewActor, NewBurst, NewChange,
    NewEdge, NewMarginCard, NewPost, NewPulseBatch, NewSnapshot, NodeInput, NodeKind, Post,
    PostChange, PostEdge, PostNode, PostRole, PostSnapshot, PulseBatchRow, Visibility,
};
pub use schema::{PragmaState, SCHEMA_VERSION};
pub use validate::{BURST_SNAPSHOT_SCHEMA, PULSE_BATCH_SCHEMA};
pub use vault::Vault;
pub use writer::DurableAck;
