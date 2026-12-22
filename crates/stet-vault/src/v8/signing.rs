//! Signed `stet-core/v1` wire records: RFC 8785 (JCS) canonicalization, domain-tagged
//! content-addressed IDs, and BIP-340 signature creation/verification for `Node`, `Arrow`,
//! `Delegation`, and `Attestation`.
//!
//! Mutable local state (`visibility`, `local_meta_json`, `ui_state`, materialized `votes`,
//! `weight`, `status`, `valid_until`) is excluded from the canonical payload so signatures remain
//! verifiable across peers and across local UI updates.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::identity;
use super::model::{
    Arrow, ArrowRole, ArrowType, Attestation, AttestationStanding, AuthorRole, Delegation,
    NewArrow, NewNode, Node, NodeKind,
};
use crate::store::StoreError;

pub const DOMAIN_NODE_V1: &str = "stet.node.v1";
pub const DOMAIN_ARROW_V1: &str = "stet.arrow.v1";
pub const DOMAIN_DELEGATION_V1: &str = "stet.delegation.v1";
pub const DOMAIN_ATTESTATION_V1: &str = "stet.attestation.v1";

/// Serialize a JSON [`Value`] according to RFC 8785 (JSON Canonicalization Scheme — JCS):
/// - Object properties sorted lexicographically by UTF-16 code units;
/// - No insignificant whitespace;
/// - Strings escaped per RFC 8785 §3.2.2.2 (`\b`, `\t`, `\n`, `\f`, `\r`, `\"`, `\\`, and
///   lowercase `\u00xx` for other control characters `U+0000..=U+001F`);
/// - Numbers formatted per ECMAScript `Number::toString` (`-0.0` becomes `"0"`).
pub fn canonicalize_jcs(value: &Value) -> String {
    let mut out = String::new();
    write_jcs(value, &mut out);
    out
}

fn write_jcs(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => write_jcs_number(num, out),
        Value::String(text) => write_jcs_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(Vec<u16>, &str, &Value)> = map
                .iter()
                .map(|(k, v)| (k.encode_utf16().collect::<Vec<u16>>(), k.as_str(), v))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (idx, (_, key, val)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs_string(key, out);
                out.push(':');
                write_jcs(val, out);
            }
            out.push('}');
        }
    }
}

fn write_jcs_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\u{0008}' => out.push_str("\\b"),
            '\u{0009}' => out.push_str("\\t"),
            '\u{000A}' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\u{000D}' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) <= 0x1F => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_jcs_number(num: &serde_json::Number, out: &mut String) {
    if let Some(i) = num.as_i64() {
        out.push_str(&i.to_string());
        return;
    }
    if let Some(u) = num.as_u64() {
        out.push_str(&u.to_string());
        return;
    }
    let Some(f) = num.as_f64() else {
        out.push_str(&num.to_string());
        return;
    };
    if !f.is_finite() {
        out.push_str("null");
        return;
    }
    if f == 0.0 {
        out.push('0');
        return;
    }
    write_es6_float(f, out);
}

/// Format a non-zero finite IEEE-754 double per ECMAScript 7.1.12.1 (`Number::toString`),
/// as required by RFC 8785 §3.2.2.3.
fn write_es6_float(f: f64, out: &mut String) {
    let abs = if f < 0.0 {
        out.push('-');
        -f
    } else {
        f
    };
    // `serde_json` formats `f64` using shortest round-trip IEEE-754 decimal digits (Zmij/Ryu).
    let raw = serde_json::to_string(&abs).expect("finite f64 serializes");
    let (mantissa, exp_part) = match raw.find(['e', 'E']) {
        Some(pos) => (&raw[..pos], raw[pos + 1..].parse::<i32>().unwrap_or(0)),
        None => (raw.as_str(), 0),
    };
    let mut digits = String::with_capacity(mantissa.len());
    let mut int_digits: i32 = 0;
    let mut saw_dot = false;
    for ch in mantissa.chars() {
        if ch == '.' {
            saw_dot = true;
        } else {
            digits.push(ch);
            if !saw_dot {
                int_digits += 1;
            }
        }
    }
    // Strip leading zeros (e.g. "0.04" -> int_digits=1, digits="004" -> strip 2 -> n = 1 - 2 = -1).
    let leading_zeros = digits.bytes().take_while(|b| *b == b'0').count();
    let trimmed_start = &digits[leading_zeros..];
    let trimmed = trimmed_start.trim_end_matches('0');
    if trimmed.is_empty() {
        out.push('0');
        return;
    }
    let k = trimmed.len() as i32;
    let n = int_digits - (leading_zeros as i32) + exp_part;

    if k <= n && n <= 21 {
        out.push_str(trimmed);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        let split = n as usize;
        out.push_str(&trimmed[..split]);
        out.push('.');
        out.push_str(&trimmed[split..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(trimmed);
    } else {
        let exp = n - 1;
        out.push_str(&trimmed[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&trimmed[1..]);
        }
        out.push('e');
        if exp >= 0 {
            out.push('+');
            out.push_str(&exp.to_string());
        } else {
            out.push_str(&exp.to_string());
        }
    }
}

/// Domain-tagged `stet-core/v1` content hash: `SHA-256(domain_tag || "\0" || JCS(unsigned_payload))`.
pub fn domain_content_id(domain_tag: &str, unsigned_payload: &Value) -> [u8; 32] {
    let jcs = canonicalize_jcs(unsigned_payload);
    let mut hasher = Sha256::new();
    hasher.update(domain_tag.as_bytes());
    hasher.update(b"\0");
    hasher.update(jcs.as_bytes());
    hasher.finalize().into()
}

/// Hex-encoded domain-tagged content ID (64 lowercase hex characters).
pub fn domain_content_id_hex(domain_tag: &str, unsigned_payload: &Value) -> String {
    hex::encode(domain_content_id(domain_tag, unsigned_payload))
}

/// Parse stored `meta_json` into a JSON object for `stet.node.v1`, stripping mutable `"ui_state"`.
pub fn canonical_node_meta(meta_json: &str) -> Value {
    match serde_json::from_str::<Value>(meta_json) {
        Ok(Value::Object(mut map)) => {
            map.remove("ui_state");
            Value::Object(map)
        }
        _ => json!({}),
    }
}

/// Parse stored `meta_json` into a JSON object for `stet.arrow.v1`.
pub fn canonical_arrow_meta(meta_json: &str) -> Value {
    match serde_json::from_str::<Value>(meta_json) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    }
}

/// Build the unsigned `stet.node.v1` wire payload (`docs/PROTOCOL.md` §3.3).
#[allow(clippy::too_many_arguments)]
pub fn unsigned_node_payload(
    kind: NodeKind,
    author_pubkey: &str,
    author_role: AuthorRole,
    parent_id: Option<&str>,
    span: Option<(i64, i64)>,
    content: &str,
    meta_json: &str,
    created_at: i64,
) -> Value {
    let span_value = match span {
        Some((start, end)) => json!([start, end]),
        None => Value::Null,
    };
    json!({
        "v": 1,
        "record": "node",
        "kind": kind.as_str(),
        "author_pubkey": author_pubkey,
        "author_role": author_role.as_str(),
        "parent_id": parent_id,
        "span": span_value,
        "content": content,
        "meta": canonical_node_meta(meta_json),
        "created_at": created_at,
    })
}

/// Build the unsigned `stet.arrow.v1` wire payload (`docs/PROTOCOL.md` §3.3).
#[allow(clippy::too_many_arguments)]
pub fn unsigned_arrow_payload(
    source_id: &str,
    target_id: &str,
    role: ArrowRole,
    arrow_type: &ArrowType,
    author_pubkey: &str,
    valid_from: i64,
    meta_json: &str,
    created_at: i64,
) -> Value {
    json!({
        "v": 1,
        "record": "arrow",
        "source_id": source_id,
        "target_id": target_id,
        "role": role.as_str(),
        "type": arrow_type.as_str(),
        "author_pubkey": author_pubkey,
        "valid_from": valid_from,
        "meta": canonical_arrow_meta(meta_json),
        "created_at": created_at,
    })
}

/// Build the unsigned `stet.delegation.v1` wire payload (`docs/PROTOCOL.md` §3.3).
pub fn unsigned_delegation_payload(
    operator_pubkey: &str,
    child_pubkey: &str,
    author_role: AuthorRole,
    label: &str,
    created_at: i64,
    expires_at: Option<i64>,
) -> Value {
    json!({
        "v": 1,
        "record": "delegation",
        "operator_pubkey": operator_pubkey,
        "child_pubkey": child_pubkey,
        "author_role": author_role.as_str(),
        "label": label,
        "created_at": created_at,
        "expires_at": expires_at,
    })
}

/// Build the unsigned `stet.attestation.v1` wire payload (`docs/PROTOCOL.md` §3.3).
pub fn unsigned_attestation_payload(
    target_id: &str,
    author_pubkey: &str,
    standing: AttestationStanding,
    valid_until: Option<i64>,
    created_at: i64,
) -> Value {
    json!({
        "v": 1,
        "record": "attestation",
        "target_id": target_id,
        "author_pubkey": author_pubkey,
        "standing": standing.as_str(),
        "valid_until": valid_until,
        "created_at": created_at,
    })
}

/// Digest of a new node after its canonical `head_hash`/`heads` metadata has been prepared.
pub fn node_digest_new(input: &NewNode, author_role: AuthorRole, meta_json: &str) -> [u8; 32] {
    let payload = unsigned_node_payload(
        input.kind,
        &input.author_pubkey,
        author_role,
        input.parent_id.as_deref(),
        input.span,
        &input.content,
        meta_json,
        input.created_at,
    );
    domain_content_id(DOMAIN_NODE_V1, &payload)
}

/// Compute the 64-hex content-addressed ID of a new node.
pub fn compute_node_id(input: &NewNode, author_role: AuthorRole, meta_json: &str) -> String {
    hex::encode(node_digest_new(input, author_role, meta_json))
}

/// Digest of a stored node (same fields as [`node_digest_new`]).
pub fn node_digest(node: &Node) -> [u8; 32] {
    let span = node.span_start.zip(node.span_end);
    let payload = unsigned_node_payload(
        node.kind,
        &node.author_pubkey,
        node.author_role,
        node.parent_id.as_deref(),
        span,
        &node.content,
        &node.meta_json,
        node.created_at,
    );
    domain_content_id(DOMAIN_NODE_V1, &payload)
}

/// Digest of a new arrow at creation (mutable standing/weight/validity end excluded).
pub fn arrow_digest_new(input: &NewArrow, meta_json: &str) -> [u8; 32] {
    let payload = unsigned_arrow_payload(
        &input.source_id,
        &input.target_id,
        input.role,
        &input.arrow_type,
        &input.author_pubkey,
        input.valid_from,
        meta_json,
        input.created_at,
    );
    domain_content_id(DOMAIN_ARROW_V1, &payload)
}

/// Compute the 64-hex content-addressed ID of a new arrow.
pub fn compute_arrow_id(input: &NewArrow, meta_json: &str) -> String {
    hex::encode(arrow_digest_new(input, meta_json))
}

/// Digest of a stored arrow (same fields as [`arrow_digest_new`]).
pub fn arrow_digest(arrow: &Arrow) -> [u8; 32] {
    let payload = unsigned_arrow_payload(
        &arrow.source_id,
        &arrow.target_id,
        arrow.role,
        &arrow.arrow_type,
        &arrow.author_pubkey,
        arrow.valid_from,
        &arrow.meta_json,
        arrow.created_at,
    );
    domain_content_id(DOMAIN_ARROW_V1, &payload)
}

/// Digest of a delegation record.
pub fn delegation_digest(delegation: &Delegation) -> [u8; 32] {
    let payload = unsigned_delegation_payload(
        &delegation.operator_pubkey,
        &delegation.child_pubkey,
        delegation.author_role,
        &delegation.label,
        delegation.created_at,
        delegation.expires_at,
    );
    domain_content_id(DOMAIN_DELEGATION_V1, &payload)
}

/// Digest of an attestation record.
pub fn attestation_digest(attestation: &Attestation) -> [u8; 32] {
    let payload = unsigned_attestation_payload(
        &attestation.target_id,
        &attestation.author_pubkey,
        attestation.standing,
        attestation.valid_until,
        attestation.created_at,
    );
    domain_content_id(DOMAIN_ATTESTATION_V1, &payload)
}

/// Resolve the local [`secp256k1::SecretKey`] for a stored `root_secp256k1` or `derived_child`
/// actor, or `Ok(None)` when the actor is a `legacy_hash` or external peer without a local private key.
pub fn secret_key_for_local_actor(
    conn: &Connection,
    actor_pubkey: &str,
) -> Result<Option<secp256k1::SecretKey>, StoreError> {
    let Some((origin, operator, label, role)): Option<(
        String,
        Option<String>,
        Option<String>,
        String,
    )> = conn
        .query_row(
            "SELECT key_origin, operator_key, display_name, author_role FROM actors WHERE pubkey = ?1",
            params![actor_pubkey],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let (_, seed) = super::root_seed(conn)?;
    match origin.as_str() {
        "root_secp256k1" => Ok(Some(identity::root_secret_key(&seed)?)),
        "derived_child" => {
            let operator = operator.ok_or_else(|| {
                StoreError::InvalidStoredValue("derived actor is missing operator_key".into())
            })?;
            let label = label.ok_or_else(|| {
                StoreError::InvalidStoredValue("derived actor is missing display_name".into())
            })?;
            let role = AuthorRole::from_stored(&role)?;
            let index: i64 = conn
                .query_row(
                    "SELECT deriv_index FROM actor_derivations WHERE child_pubkey = ?1",
                    params![actor_pubkey],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| {
                    StoreError::InvalidStoredValue(
                        "derived actor is missing its derivation record".into(),
                    )
                })?;
            let index = u32::try_from(index)
                .map_err(|_| StoreError::InvalidStoredValue("derivation index overflow".into()))?;
            Ok(Some(identity::derive_child(
                &seed, &operator, role, &label, index,
            )?))
        }
        "legacy_hash" => Ok(None),
        other => Err(StoreError::InvalidStoredValue(format!(
            "unknown key_origin {other}"
        ))),
    }
}

/// Look up the signing key for an actor and sign one 32-byte digest.
///
/// Root and derived actors can sign from the seed kept inside SQLCipher. A migrated
/// `legacy_hash` actor has no private key (the old actor id was only a hash), so it cannot author
/// a new signed write; callers get an explicit invalid-input error rather than an unsigned row.
pub fn sign_for_actor(
    conn: &Connection,
    actor_pubkey: &str,
    digest: &[u8; 32],
) -> Result<[u8; 64], StoreError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT key_origin FROM actors WHERE pubkey = ?1",
            params![actor_pubkey],
            |row| row.get(0),
        )
        .optional()?;
    let Some(origin) = exists else {
        return Err(StoreError::ActorNotFound(actor_pubkey.to_owned()));
    };
    if origin == "legacy_hash" {
        return Err(StoreError::InvalidInput(format!(
            "legacy_hash actor {actor_pubkey} has no signing key; new v8 writes use the root or a derived child"
        )));
    }
    let secret = secret_key_for_local_actor(conn, actor_pubkey)?
        .ok_or_else(|| StoreError::ActorNotFound(actor_pubkey.to_owned()))?;
    Ok(identity::sign_bip340(&secret, digest))
}

pub(crate) fn verify_hex(pubkey: &str, signature: &str, digest: &[u8; 32]) -> bool {
    let Ok(signature) = hex::decode(signature) else {
        return false;
    };
    let Ok(signature): Result<[u8; 64], _> = signature.try_into() else {
        return false;
    };
    identity::verify_bip340(pubkey, digest, &signature).unwrap_or(false)
}

/// Verify the stored signature of a node against its immutable `stet.node.v1` fields.
pub fn verify_node_signature(node: &Node) -> bool {
    node.author_sig
        .as_deref()
        .is_some_and(|signature| verify_hex(&node.author_pubkey, signature, &node_digest(node)))
}

/// Verify the stored signature of an arrow against its immutable `stet.arrow.v1` fields.
pub fn verify_arrow_signature(arrow: &Arrow) -> bool {
    arrow
        .author_sig
        .as_deref()
        .is_some_and(|signature| verify_hex(&arrow.author_pubkey, signature, &arrow_digest(arrow)))
}

/// Verify a `stet.delegation.v1` signature and content-addressed ID against `operator_pubkey`.
pub fn verify_delegation_signature(delegation: &Delegation) -> bool {
    let digest = delegation_digest(delegation);
    delegation.id == hex::encode(digest)
        && verify_hex(&delegation.operator_pubkey, &delegation.author_sig, &digest)
}

/// Verify a `stet.attestation.v1` signature and content-addressed ID against `author_pubkey`.
pub fn verify_attestation_signature(attestation: &Attestation) -> bool {
    let digest = attestation_digest(attestation);
    attestation.id == hex::encode(digest)
        && verify_hex(&attestation.author_pubkey, &attestation.author_sig, &digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jcs_sorts_utf16_keys_normalizes_numbers_and_escapes_control_chars() {
        let neg_zero = -0.0_f64;
        let value = json!({
            "z": [1.0, neg_zero, 0.04, 1e20, 1e21, 1e-6, 1e-7],
            "a": "line\n\t\"slash/\\\u{0001}",
            "\u{E000}": "bmp-high",
            "\u{10000}": "Astral (UTF-16 0xD800, 0xDC00 sorts BEFORE 0xE000!)"
        });
        let jcs = canonicalize_jcs(&value);
        // UTF-16 order: "a" (0x0061), "z" (0x007A), "\u{10000}" (0xD800 0xDC00), "\u{E000}" (0xE000).
        // Note: UTF-8 byte order would put "\u{E000}" (0xEE) before "\u{10000}" (0xF0)!
        let pos_astral = jcs.find("Astral").unwrap();
        let pos_bmp_high = jcs.find("bmp-high").unwrap();
        assert!(
            pos_astral < pos_bmp_high,
            "JCS must order keys by UTF-16 code units, got: {jcs}"
        );
        assert!(jcs.contains(r#""z":[1,0,0.04,100000000000000000000,1e+21,0.000001,1e-7]"#));
        assert!(jcs.contains(r#""a":"line\n\t\"slash/\\\u0001""#));
    }
}
