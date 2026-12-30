//! Core vault key, error, durability acknowledgement, and v1–v6→v7 schema upgrade support.
//!
//! All active vault storage, graph, retrieval, and signing lives in [`crate::v8`]. This module
//! retains only the shared primitives ([`Key`], [`StoreError`], [`DurableAck`], [`PragmaState`])
//! and the additive v1–v6→v7 schema migration path used by [`crate::v8::Vault::open`] before
//! migrating legacy vaults to v8.

mod error;
mod key;
pub(crate) mod schema;
mod writer;

pub use error::StoreError;
pub use key::Key;
pub use schema::{PragmaState, SCHEMA_VERSION};
pub use writer::DurableAck;

#[doc(hidden)]
pub use schema::open_v7_fixture_conn;
