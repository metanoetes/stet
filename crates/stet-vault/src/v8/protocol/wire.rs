//! `stet-core/v1` storage-agnostic wire records (`Node`, `Arrow`, `Delegation`, `Attestation`)
//! and BIP-340 cryptographic verification.

use secp256k1::SecretKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

use super::jcs::{canonical_digest, jcs_string};
use crate::store::StoreError;
use crate::v8::identity;
use crate::v8::model::{Arrow, ArrowRole, ArrowType, AuthorRole, Node, NodeKind};
use crate::v8::signing;

/// Protocol wire version (`1`).
pub const STET_WIRE_VERSION_V1: u8 = 1;

/// Domain tag for signed nodes.
pub const DOMAIN_NODE_V1: &str = "stet.node.v1";
/// Domain tag for signed arrows.
pub const DOMAIN_ARROW_V1: &str = "stet.arrow.v1";
/// Domain tag for signed root->child delegations.
pub const DOMAIN_DELEGATION_V1: &str = "stet.delegation.v1";
/// Domain tag for signed standing attestations.
pub const DOMAIN_ATTESTATION_V1: &str = "stet.attestation.v1";

/// Standing asserted by a human root [`AttestationRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AttestationStanding {
    Canon,
    Pruned,
    Revoked,
}

impl AttestationStanding {
    pub const ALL: &'static [AttestationStanding] = &[
        AttestationStanding::Canon,
        AttestationStanding::Pruned,
        AttestationStanding::Revoked,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            AttestationStanding::Canon => "canon",
            AttestationStanding::Pruned => "pruned",
            AttestationStanding::Revoked => "revoked",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "canon" => Some(AttestationStanding::Canon),
            "pruned" => Some(AttestationStanding::Pruned),
            "revoked" => Some(AttestationStanding::Revoked),
            _ => None,
        }
    }

    pub fn from_stored(text: &str) -> Result<Self, StoreError> {
        Self::parse(text).ok_or_else(|| {
            StoreError::InvalidStoredValue(format!("unknown AttestationStanding `{text}`"))
        })
    }
}

impl std::fmt::Display for AttestationStanding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AttestationStanding {
    type Err = StoreError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text).ok_or_else(|| {
            StoreError::InvalidInput(format!("unknown AttestationStanding `{text}`"))
        })
    }
}

impl Serialize for AttestationStanding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AttestationStanding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        AttestationStanding::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("unknown AttestationStanding `{text}`"))
        })
    }
}

/// Wire representation of a signed `Node` (`stet.node.v1`), carrying only immutable assertion
/// metadata (`ui_state` and `local_*` stripped).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireNode {
    pub v: u8,
    pub record: String,
    pub id: String,
    pub kind: NodeKind,
    pub author_pubkey: String,
    pub author_role: AuthorRole,
    pub parent_id: Option<String>,
    pub span: Option<(i64, i64)>,
    pub content: String,
    pub meta: Value,
    pub created_at: i64,
    pub sig: String,
}

impl WireNode {
    /// Convert a signed vault [`Node`] into a [`WireNode`], stripping mutable local UI keys.
    pub fn from_node(node: &Node) -> Result<Self, StoreError> {
        let sig = node.author_sig.clone().ok_or_else(|| {
            StoreError::InvalidInput(format!("node `{}` has no BIP-340 signature", node.id))
        })?;
        Ok(Self {
            v: STET_WIRE_VERSION_V1,
            record: "node".to_owned(),
            id: node.id.clone(),
            kind: node.kind,
            author_pubkey: node.author_pubkey.clone(),
            author_role: node.author_role,
            parent_id: node.parent_id.clone(),
            span: node.span_start.zip(node.span_end),
            content: node.content.clone(),
            meta: signing::immutable_meta_object(&node.meta_json),
            created_at: node.created_at,
            sig,
        })
    }

    /// The unsigned JSON payload hashed under `stet.node.v1`.
    pub fn unsigned_value(&self) -> Value {
        let span_val = match self.span {
            Some((start, end)) => json!([start, end]),
            None => Value::Null,
        };
        json!({
            "v": self.v,
            "record": self.record,
            "id": self.id,
            "kind": self.kind.as_str(),
            "author_pubkey": self.author_pubkey,
            "author_role": self.author_role.as_str(),
            "parent_id": self.parent_id,
            "span": span_val,
            "content": self.content,
            "meta": signing::strip_mutable_meta_value(&self.meta),
            "created_at": self.created_at,
        })
    }

    pub fn digest(&self) -> [u8; 32] {
        canonical_digest(DOMAIN_NODE_V1, &self.unsigned_value())
    }
}

/// Wire representation of a signed `Arrow` (`stet.arrow.v1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireArrow {
    pub v: u8,
    pub record: String,
    pub id: String,
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    pub author_pubkey: String,
    pub valid_from: i64,
    pub meta: Value,
    pub created_at: i64,
    pub sig: String,
}

impl WireArrow {
    /// Convert a signed vault [`Arrow`] into a [`WireArrow`], stripping mutable local UI keys.
    pub fn from_arrow(arrow: &Arrow) -> Result<Self, StoreError> {
        let sig = arrow.author_sig.clone().ok_or_else(|| {
            StoreError::InvalidInput(format!("arrow `{}` has no BIP-340 signature", arrow.id))
        })?;
        Ok(Self {
            v: STET_WIRE_VERSION_V1,
            record: "arrow".to_owned(),
            id: arrow.id.clone(),
            source_id: arrow.source_id.clone(),
            target_id: arrow.target_id.clone(),
            role: arrow.role,
            arrow_type: arrow.arrow_type.clone(),
            author_pubkey: arrow.author_pubkey.clone(),
            valid_from: arrow.valid_from,
            meta: signing::immutable_meta_object(&arrow.meta_json),
            created_at: arrow.created_at,
            sig,
        })
    }

    /// The unsigned JSON payload hashed under `stet.arrow.v1`.
    pub fn unsigned_value(&self) -> Value {
        json!({
            "v": self.v,
            "record": self.record,
            "id": self.id,
            "source_id": self.source_id,
            "target_id": self.target_id,
            "role": self.role.as_str(),
            "type": self.arrow_type.as_str(),
            "author_pubkey": self.author_pubkey,
            "valid_from": self.valid_from,
            "meta": signing::strip_mutable_meta_value(&self.meta),
            "created_at": self.created_at,
        })
    }

    pub fn digest(&self) -> [u8; 32] {
        canonical_digest(DOMAIN_ARROW_V1, &self.unsigned_value())
    }
}

/// Root-signed `Delegation` (`stet.delegation.v1`) authorizing a child key to act under
/// `operator_pubkey` with a non-human proposing role.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationRecord {
    pub id: String,
    pub v: u8,
    pub record: String,
    pub operator_pubkey: String,
    pub child_pubkey: String,
    pub author_role: AuthorRole,
    pub label: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub sig: String,
}

impl DelegationRecord {
    /// Mint and BIP-340 sign a [`DelegationRecord`] with the operator's root [`SecretKey`].
    pub fn sign_new(
        operator_secret: &SecretKey,
        operator_pubkey: String,
        child_pubkey: String,
        author_role: AuthorRole,
        label: String,
        created_at: i64,
        expires_at: Option<i64>,
    ) -> Result<Self, StoreError> {
        if author_role == AuthorRole::Human {
            return Err(StoreError::InvalidInput(
                "delegation author_role must be a non-human proposing role".into(),
            ));
        }
        if label.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "delegation label must not be empty".into(),
            ));
        }
        if created_at < 0 {
            return Err(StoreError::InvalidInput(
                "delegation created_at must be >= 0".into(),
            ));
        }
        if expires_at.is_some_and(|exp| exp <= created_at) {
            return Err(StoreError::InvalidInput(
                "delegation expires_at must be > created_at".into(),
            ));
        }
        let unsigned = json!({
            "v": STET_WIRE_VERSION_V1,
            "record": "delegation",
            "operator_pubkey": operator_pubkey,
            "child_pubkey": child_pubkey,
            "author_role": author_role.as_str(),
            "label": label,
            "created_at": created_at,
            "expires_at": expires_at,
        });
        let digest = canonical_digest(DOMAIN_DELEGATION_V1, &unsigned);
        let sig = hex::encode(identity::sign_bip340(operator_secret, &digest));
        Ok(Self {
            id: hex::encode(digest),
            v: STET_WIRE_VERSION_V1,
            record: "delegation".to_owned(),
            operator_pubkey,
            child_pubkey,
            author_role,
            label,
            created_at,
            expires_at,
            sig,
        })
    }

    pub fn unsigned_value(&self) -> Value {
        json!({
            "v": self.v,
            "record": self.record,
            "operator_pubkey": self.operator_pubkey,
            "child_pubkey": self.child_pubkey,
            "author_role": self.author_role.as_str(),
            "label": self.label,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
        })
    }

    pub fn digest(&self) -> [u8; 32] {
        canonical_digest(DOMAIN_DELEGATION_V1, &self.unsigned_value())
    }
}

/// Root-signed `Attestation` (`stet.attestation.v1`) asserting standing (`canon` / `pruned` /
/// `revoked`) over an existing `Arrow` or `Node`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttestationRecord {
    pub id: String,
    pub v: u8,
    pub record: String,
    pub target_id: String,
    pub author_pubkey: String,
    pub standing: AttestationStanding,
    pub valid_until: Option<i64>,
    pub created_at: i64,
    pub sig: String,
}

impl AttestationRecord {
    /// Mint and BIP-340 sign an [`AttestationRecord`] with the root [`SecretKey`].
    pub fn sign_new(
        root_secret: &SecretKey,
        author_pubkey: String,
        target_id: String,
        standing: AttestationStanding,
        valid_until: Option<i64>,
        created_at: i64,
    ) -> Result<Self, StoreError> {
        if target_id.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "attestation target_id must not be empty".into(),
            ));
        }
        if created_at < 0 {
            return Err(StoreError::InvalidInput(
                "attestation created_at must be >= 0".into(),
            ));
        }
        let unsigned = json!({
            "v": STET_WIRE_VERSION_V1,
            "record": "attestation",
            "target_id": target_id,
            "author_pubkey": author_pubkey,
            "standing": standing.as_str(),
            "valid_until": valid_until,
            "created_at": created_at,
        });
        let digest = canonical_digest(DOMAIN_ATTESTATION_V1, &unsigned);
        let sig = hex::encode(identity::sign_bip340(root_secret, &digest));
        Ok(Self {
            id: hex::encode(digest),
            v: STET_WIRE_VERSION_V1,
            record: "attestation".to_owned(),
            target_id,
            author_pubkey,
            standing,
            valid_until,
            created_at,
            sig,
        })
    }

    pub fn unsigned_value(&self) -> Value {
        json!({
            "v": self.v,
            "record": self.record,
            "target_id": self.target_id,
            "author_pubkey": self.author_pubkey,
            "standing": self.standing.as_str(),
            "valid_until": self.valid_until,
            "created_at": self.created_at,
        })
    }

    pub fn digest(&self) -> [u8; 32] {
        canonical_digest(DOMAIN_ATTESTATION_V1, &self.unsigned_value())
    }
}

/// Tagged union of the four `stet-core/v1` wire objects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireEnvelope {
    Node(WireNode),
    Arrow(WireArrow),
    Delegation(DelegationRecord),
    Attestation(AttestationRecord),
}

impl WireEnvelope {
    pub fn id(&self) -> &str {
        match self {
            WireEnvelope::Node(n) => &n.id,
            WireEnvelope::Arrow(a) => &a.id,
            WireEnvelope::Delegation(d) => &d.id,
            WireEnvelope::Attestation(att) => &att.id,
        }
    }

    pub fn signer_pubkey(&self) -> &str {
        match self {
            WireEnvelope::Node(n) => &n.author_pubkey,
            WireEnvelope::Arrow(a) => &a.author_pubkey,
            WireEnvelope::Delegation(d) => &d.operator_pubkey,
            WireEnvelope::Attestation(att) => &att.author_pubkey,
        }
    }

    pub fn created_at(&self) -> i64 {
        match self {
            WireEnvelope::Node(n) => n.created_at,
            WireEnvelope::Arrow(a) => a.created_at,
            WireEnvelope::Delegation(d) => d.created_at,
            WireEnvelope::Attestation(att) => att.created_at,
        }
    }

    pub fn record_kind(&self) -> &'static str {
        match self {
            WireEnvelope::Node(_) => "node",
            WireEnvelope::Arrow(_) => "arrow",
            WireEnvelope::Delegation(_) => "delegation",
            WireEnvelope::Attestation(_) => "attestation",
        }
    }

    /// Serialize this envelope as a single canonical RFC 8785 JCS line (no trailing newline).
    pub fn to_jcs_line(&self) -> String {
        let value = serde_json::to_value(self).expect("WireEnvelope serializes to JSON");
        jcs_string(&value)
    }
}

impl Serialize for WireEnvelope {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            WireEnvelope::Node(n) => n.serialize(serializer),
            WireEnvelope::Arrow(a) => a.serialize(serializer),
            WireEnvelope::Delegation(d) => d.serialize(serializer),
            WireEnvelope::Attestation(att) => att.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for WireEnvelope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let record = value
            .as_object()
            .and_then(|obj| obj.get("record"))
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::custom("wire envelope missing `record` string"))?;
        match record {
            "node" => serde_json::from_value::<WireNode>(value)
                .map(WireEnvelope::Node)
                .map_err(serde::de::Error::custom),
            "arrow" => serde_json::from_value::<WireArrow>(value)
                .map(WireEnvelope::Arrow)
                .map_err(serde::de::Error::custom),
            "delegation" => serde_json::from_value::<DelegationRecord>(value)
                .map(WireEnvelope::Delegation)
                .map_err(serde::de::Error::custom),
            "attestation" => serde_json::from_value::<AttestationRecord>(value)
                .map(WireEnvelope::Attestation)
                .map_err(serde::de::Error::custom),
            other => Err(serde::de::Error::custom(format!(
                "unknown wire envelope record `{other}`"
            ))),
        }
    }
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_hex128(text: &str) -> bool {
    text.len() == 128 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn verify_sig_hex(pubkey: &str, sig_hex: &str, digest: &[u8; 32]) -> bool {
    if !is_hex64(pubkey) || !is_hex128(sig_hex) {
        return false;
    }
    let Ok(bytes) = hex::decode(sig_hex) else {
        return false;
    };
    let Ok(sig): Result<[u8; 64], _> = bytes.try_into() else {
        return false;
    };
    identity::verify_bip340(pubkey, digest, &sig).unwrap_or(false)
}

/// Verify a [`WireNode`]'s structural invariants and BIP-340 signature.
pub fn verify_wire_node(node: &WireNode) -> bool {
    if node.v != STET_WIRE_VERSION_V1
        || node.record != "node"
        || node.id.trim().is_empty()
        || node.created_at < 0
        || !node.meta.is_object()
    {
        return false;
    }
    if let Some((start, end)) = node.span {
        if start < 0 || end <= start {
            return false;
        }
    }
    // Wire meta must not smuggle mutable local UI fields.
    if let Some(map) = node.meta.as_object() {
        if map
            .keys()
            .any(|k| k == "ui_state" || k.starts_with("local_"))
        {
            return false;
        }
    }
    verify_sig_hex(&node.author_pubkey, &node.sig, &node.digest())
}

/// Verify a [`WireArrow`]'s structural invariants and BIP-340 signature.
pub fn verify_wire_arrow(arrow: &WireArrow) -> bool {
    if arrow.v != STET_WIRE_VERSION_V1
        || arrow.record != "arrow"
        || arrow.id.trim().is_empty()
        || arrow.source_id.trim().is_empty()
        || arrow.target_id.trim().is_empty()
        || arrow.source_id == arrow.target_id
        || arrow.created_at < 0
        || arrow.arrow_type.role() != Some(arrow.role)
        || !arrow.meta.is_object()
    {
        return false;
    }
    if let Some(map) = arrow.meta.as_object() {
        if map
            .keys()
            .any(|k| k == "ui_state" || k.starts_with("local_"))
        {
            return false;
        }
    }
    verify_sig_hex(&arrow.author_pubkey, &arrow.sig, &arrow.digest())
}

/// Verify a [`DelegationRecord`]'s content-addressed `id` and BIP-340 signature against
/// `operator_pubkey`.
pub fn verify_delegation(rec: &DelegationRecord) -> bool {
    if rec.v != STET_WIRE_VERSION_V1
        || rec.record != "delegation"
        || rec.author_role == AuthorRole::Human
        || rec.operator_pubkey == rec.child_pubkey
        || !is_hex64(&rec.child_pubkey)
        || rec.label.trim().is_empty()
        || rec.created_at < 0
        || rec.expires_at.is_some_and(|exp| exp <= rec.created_at)
    {
        return false;
    }
    let digest = rec.digest();
    rec.id == hex::encode(digest) && verify_sig_hex(&rec.operator_pubkey, &rec.sig, &digest)
}

/// Verify an [`AttestationRecord`]'s content-addressed `id` and BIP-340 signature against
/// `author_pubkey`.
pub fn verify_attestation(rec: &AttestationRecord) -> bool {
    if rec.v != STET_WIRE_VERSION_V1
        || rec.record != "attestation"
        || rec.target_id.trim().is_empty()
        || rec.created_at < 0
    {
        return false;
    }
    let digest = rec.digest();
    rec.id == hex::encode(digest) && verify_sig_hex(&rec.author_pubkey, &rec.sig, &digest)
}

/// Verify any [`WireEnvelope`] variant.
pub fn verify_wire_envelope(envelope: &WireEnvelope) -> bool {
    match envelope {
        WireEnvelope::Node(n) => verify_wire_node(n),
        WireEnvelope::Arrow(a) => verify_wire_arrow(a),
        WireEnvelope::Delegation(d) => verify_delegation(d),
        WireEnvelope::Attestation(att) => verify_attestation(att),
    }
}
