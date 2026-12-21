//! Stet's core vault crate (WP0 scaffold).
//!
//! WP2 adds the SQLCipher store and deterministic burst analyzer. WP4 adds semantic lineage.
//! The pre-core-first implementation in `src-tauri/` is migration material until those work
//! packages land; this crate deliberately contains no second implementation of it yet.

pub mod burst;
pub mod lineage;
pub mod store;
