//! `docs.vault_only`: the author's promise that nothing in a document leaves the app (`docs/HERMES_BRIDGE.md` §4.5).
//!
//! This module is the whole of that promise in the store: one read, one idempotent write. It is deliberately not part of
//! `store::taste` — the taste scope is about the profile, this is about the *document* — and it is deliberately not a
//! setting in `config.yaml`-like storage: a promise that lives outside the encrypted database is not a promise.
//!
//! The gate is enforced by the callers (`commands::proposal_request`, `commands::proposal_recompute`,
//! `store::lineage::doc_is_excluded` for the Layer 3 worker). Nothing here can enforce anything by itself, which is why
//! the tests below pin the *door* behaviour as well as the row.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::changes::ensure_doc;
use super::Result;

/// Is `doc_id` vault-only? A document that does not exist yet is not.
pub fn vault_only(conn: &Connection, doc_id: &str) -> Result<bool> {
    let flag: Option<i64> = conn
        .query_row("SELECT vault_only FROM docs WHERE doc_id = ?1", [doc_id], |r| r.get(0))
        .optional()?;
    Ok(flag.unwrap_or(0) != 0)
}

/// Set the flag. Returns whether the row changed, so an idempotent call never mints a commit.
pub fn set_vault_only(tx: &Transaction<'_>, doc_id: &str, flag: bool, now_ms: i64) -> Result<bool> {
    ensure_doc(tx, doc_id, now_ms)?;
    let v = i64::from(flag);
    Ok(tx.execute("UPDATE docs SET vault_only = ?2 WHERE doc_id = ?1 AND vault_only <> ?2", params![doc_id, v])? == 1)
}

#[cfg(test)]
include!("policy_tests.rs");
