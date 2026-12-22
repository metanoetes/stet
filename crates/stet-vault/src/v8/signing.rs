//! Signed creation records for v8 nodes and arrows (`stet-core/v1`).
//!
//! Digests are computed over strict RFC 8785 (JCS) canonical JSON payloads under domain tags
//! `stet.node.v1` and `stet.arrow.v1`. Mutable local-only UI metadata keys (`"ui_state"` and keys
//! prefixed with `"local_"`) are stripped before hashing so local UI state transitions never
//! invalidate BIP-340 Schnorr signatures. Migrated v7 rows keep `NULL`: they predate the v8
//! identity.

use rusqlite::{params, Connection, OptionalExtension};
use secp256k1::SecretKey;
use serde_json::{json, Value};

use super::identity;
use super::model::{Arrow, AuthorRole, NewArrow, NewNode, Node};
use super::protocol::jcs::canonical_digest;
use crate::store::StoreError;

/// Return a JSON object containing only immutable signed metadata keys (`"ui_state"` and
/// `"local_*"` stripped).
pub fn strip_mutable_meta_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut filtered = serde_json::Map::new();
            for (key, val) in map {
                if key != "ui_state" && !key.starts_with("local_") {
                    filtered.insert(key.clone(), val.clone());
                }
            }
            Value::Object(filtered)
        }
        _ => json!({}),
    }
}

/// Parse `meta_json` and strip mutable local-only UI keys (`"ui_state"` and `"local_*"`).
pub fn immutable_meta_object(meta_json: &str) -> Value {
    let parsed = serde_json::from_str::<Value>(meta_json).unwrap_or_else(|_| json!({}));
    strip_mutable_meta_value(&parsed)
}

fn span_value(span: Option<(i64, i64)>) -> Value {
    match span {
        Some((start, end)) => json!([start, end]),
        None => Value::Null,
    }
}

/// Digest of a new node after its canonical `head_hash`/`heads` metadata has been prepared.
pub fn node_digest_new(input: &NewNode, author_role: AuthorRole, meta_json: &str) -> [u8; 32] {
    canonical_digest(
        "stet.node.v1",
        &json!({
            "v": 1,
            "record": "node",
            "id": input.id,
            "kind": input.kind.as_str(),
            "author_pubkey": input.author_pubkey,
            "author_role": author_role.as_str(),
            "parent_id": input.parent_id,
            "span": span_value(input.span),
            "content": input.content,
            "meta": immutable_meta_object(meta_json),
            "created_at": input.created_at,
        }),
    )
}

/// Digest of a stored node (same fields as [`node_digest_new`]).
pub fn node_digest(node: &Node) -> [u8; 32] {
    let span = node.span_start.zip(node.span_end);
    canonical_digest(
        "stet.node.v1",
        &json!({
            "v": 1,
            "record": "node",
            "id": node.id,
            "kind": node.kind.as_str(),
            "author_pubkey": node.author_pubkey,
            "author_role": node.author_role.as_str(),
            "parent_id": node.parent_id,
            "span": span_value(span),
            "content": node.content,
            "meta": immutable_meta_object(&node.meta_json),
            "created_at": node.created_at,
        }),
    )
}

/// Digest of a new arrow at creation (mutable standing/weight/validity end excluded).
pub fn arrow_digest_new(input: &NewArrow, meta_json: &str) -> [u8; 32] {
    canonical_digest(
        "stet.arrow.v1",
        &json!({
            "v": 1,
            "record": "arrow",
            "id": input.id,
            "source_id": input.source_id,
            "target_id": input.target_id,
            "role": input.role.as_str(),
            "type": input.arrow_type.as_str(),
            "author_pubkey": input.author_pubkey,
            "valid_from": input.valid_from,
            "meta": immutable_meta_object(meta_json),
            "created_at": input.created_at,
        }),
    )
}

/// Digest of a stored arrow (same fields as [`arrow_digest_new`]).
pub fn arrow_digest(arrow: &Arrow) -> [u8; 32] {
    canonical_digest(
        "stet.arrow.v1",
        &json!({
            "v": 1,
            "record": "arrow",
            "id": arrow.id,
            "source_id": arrow.source_id,
            "target_id": arrow.target_id,
            "role": arrow.role.as_str(),
            "type": arrow.arrow_type.as_str(),
            "author_pubkey": arrow.author_pubkey,
            "valid_from": arrow.valid_from,
            "meta": immutable_meta_object(&arrow.meta_json),
            "created_at": arrow.created_at,
        }),
    )
}

/// Resolve the private [`SecretKey`] if and only if `actor_pubkey` is the local vault's own root
/// or a locally derived child of that root. External imported peer actors return `Ok(None)`.
pub(crate) fn secret_key_for_local_actor(
    conn: &Connection,
    actor_pubkey: &str,
) -> Result<Option<SecretKey>, StoreError> {
    let row: Option<(String, Option<String>, Option<String>, String)> = conn
        .query_row(
            "SELECT key_origin, operator_key, display_name, author_role FROM actors WHERE pubkey = ?1",
            params![actor_pubkey],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((origin, operator, label, role)) = row else {
        return Err(StoreError::ActorNotFound(actor_pubkey.to_owned()));
    };
    let (root_pubkey, seed) = super::root_seed(conn)?;
    match origin.as_str() {
        "root_secp256k1" => {
            if actor_pubkey == root_pubkey {
                Ok(Some(identity::root_secret_key(&seed)?))
            } else {
                Ok(None)
            }
        }
        "derived_child" => {
            let Some(operator) = operator else {
                return Err(StoreError::InvalidStoredValue(
                    "derived actor is missing operator_key".into(),
                ));
            };
            if operator != root_pubkey {
                return Ok(None);
            }
            let label = label.ok_or_else(|| {
                StoreError::InvalidStoredValue("derived actor is missing display_name".into())
            })?;
            let role = AuthorRole::from_stored(&role)?;
            let index: Option<i64> = conn
                .query_row(
                    "SELECT deriv_index FROM actor_derivations WHERE child_pubkey = ?1",
                    params![actor_pubkey],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(index) = index else {
                return Err(StoreError::InvalidStoredValue(
                    "derived actor is missing its derivation record".into(),
                ));
            };
            let index = u32::try_from(index)
                .map_err(|_| StoreError::InvalidStoredValue("derivation index overflow".into()))?;
            Ok(Some(identity::derive_child(
                &seed, &operator, role, &label, index,
            )?))
        }
        "legacy_hash" | "ephemeral_ghost" => Ok(None),
        other => Err(StoreError::InvalidStoredValue(format!(
            "unknown key_origin {other}"
        ))),
    }
}

/// Look up the signing key for a local actor and sign one 32-byte digest.
///
/// Only the local root and its derived children hold private keys inside SQLCipher. Migrated
/// `legacy_hash`, `ephemeral_ghost`, and imported peer actors cannot sign local writes.
pub fn sign_for_actor(
    conn: &Connection,
    actor_pubkey: &str,
    digest: &[u8; 32],
) -> Result<[u8; 64], StoreError> {
    let secret = secret_key_for_local_actor(conn, actor_pubkey)?.ok_or_else(|| {
        StoreError::InvalidInput(format!(
            "actor {actor_pubkey} has no local signing key; new v8 writes use the local root or a derived child"
        ))
    })?;
    Ok(identity::sign_bip340(&secret, digest))
}

fn verify_hex(pubkey: &str, signature: &str, digest: &[u8; 32]) -> bool {
    let Ok(signature) = hex::decode(signature) else {
        return false;
    };
    let Ok(signature): Result<[u8; 64], _> = signature.try_into() else {
        return false;
    };
    identity::verify_bip340(pubkey, digest, &signature).unwrap_or(false)
}

/// Verify the stored signature of a node against its immutable fields.
pub fn verify_node_signature(node: &Node) -> bool {
    node.author_sig
        .as_deref()
        .is_some_and(|signature| verify_hex(&node.author_pubkey, signature, &node_digest(node)))
}

/// Verify the stored signature of an arrow against its immutable fields.
pub fn verify_arrow_signature(arrow: &Arrow) -> bool {
    arrow
        .author_sig
        .as_deref()
        .is_some_and(|signature| verify_hex(&arrow.author_pubkey, signature, &arrow_digest(arrow)))
}
