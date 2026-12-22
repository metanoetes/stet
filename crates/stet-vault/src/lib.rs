//! Stet's core vault crate (WP2: encrypted store and deterministic burst analyzer).
//!
//! [`store`] owns SQLCipher, the single writer queue, the causal post tree and associative edges,
//! per-post change history, pulse ingestion and immutable burst rows. [`burst`] is the pure
//! deterministic L2 analyzer over ordered L0/L1 input. WP4 adds semantic lineage.
//! The pre-core-first implementation in `src-tauri/` is migration material only.

pub mod burst;
pub mod field;
pub mod lineage;
pub mod store;
pub mod v8;
