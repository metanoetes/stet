//! Layer B Nostr NIP-01 event projection, BIP-340 verification, and relay WebSocket JSON frames.
//!
//! Every Stet root and derived `secp256k1` keypair is already a native BIP-340 Nostr identity.
//! `wire_to_nostr` and `nostr_to_wire` wrap any `stet-core/v1` [`WireEnvelope`] in a standard
//! NIP-01 [`NostrEvent`] with queryable NIP tags while preserving the inner canonical JCS envelope
//! and its original BIP-340 signature losslessly.

use rusqlite::Connection;
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::jcs::jcs_bytes;
use super::jsonl::collect_export_envelopes;
use super::wire::{verify_wire_envelope, WireEnvelope};
use crate::store::StoreError;
use crate::v8::{identity, signing};

/// Regular NIP-01 event kind for `stet.node.v1` envelopes.
pub const NOSTR_KIND_STET_NODE: u16 = 4881;
/// Regular NIP-01 event kind for `stet.arrow.v1` envelopes.
pub const NOSTR_KIND_STET_ARROW: u16 = 4882;
/// Regular NIP-01 event kind for `stet.delegation.v1` envelopes.
pub const NOSTR_KIND_STET_DELEGATION: u16 = 4883;
/// Regular NIP-01 event kind for `stet.attestation.v1` envelopes.
pub const NOSTR_KIND_STET_ATTESTATION: u16 = 4884;

/// Standard NIP-01 signed event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NostrEvent {
    pub id: String,
    pub pubkey: String,
    /// Unix timestamp in seconds (NIP-01).
    pub created_at: i64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

/// Compute the 32-byte NIP-01 event digest:
/// `SHA-256(JCS([0, pubkey, created_at, kind, tags, content]))`.
pub fn nostr_event_digest(
    pubkey: &str,
    created_at: i64,
    kind: u16,
    tags: &[Vec<String>],
    content: &str,
) -> [u8; 32] {
    let commitment = json!([0, pubkey, created_at, kind, tags, content]);
    Sha256::digest(jcs_bytes(&commitment)).into()
}

/// Compute the 64-character lowercase hex NIP-01 event `id`.
pub fn compute_nostr_event_id(
    pubkey: &str,
    created_at: i64,
    kind: u16,
    tags: &[Vec<String>],
    content: &str,
) -> String {
    hex::encode(nostr_event_digest(pubkey, created_at, kind, tags, content))
}

/// Construct and BIP-340 sign a NIP-01 [`NostrEvent`].
pub fn sign_nostr_event(
    secret_key: &SecretKey,
    created_at: i64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
) -> NostrEvent {
    let pubkey = identity::xonly_hex(secret_key);
    let digest = nostr_event_digest(&pubkey, created_at, kind, &tags, &content);
    let sig = hex::encode(identity::sign_bip340(secret_key, &digest));
    NostrEvent {
        id: hex::encode(digest),
        pubkey,
        created_at,
        kind,
        tags,
        content,
        sig,
    }
}

/// Cryptographically verify a NIP-01 [`NostrEvent`] (`id` preimage + BIP-340 Schnorr `sig`).
pub fn verify_nostr_event(event: &NostrEvent) -> bool {
    if event.pubkey.len() != 64
        || !event
            .pubkey
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || event.sig.len() != 128
        || !event
            .sig
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || event.created_at < 0
    {
        return false;
    }
    let digest = nostr_event_digest(
        &event.pubkey,
        event.created_at,
        event.kind,
        &event.tags,
        &event.content,
    );
    if event.id != hex::encode(digest) {
        return false;
    }
    let Ok(sig_bytes) = hex::decode(&event.sig) else {
        return false;
    };
    let Ok(sig): Result<[u8; 64], _> = sig_bytes.try_into() else {
        return false;
    };
    identity::verify_bip340(&event.pubkey, &digest, &sig).unwrap_or(false)
}

/// Project a verified [`WireEnvelope`] onto a signed NIP-01 [`NostrEvent`].
///
/// The canonical JCS envelope is preserved in `["stet_envelope", <jcs>]` so `nostr_to_wire`
/// recovers the exact `stet-core/v1` payload (including millisecond `created_at` and original
/// author BIP-340 `sig`) while standard Nostr relays can index `e`, `p`, `k`, and `stet` tags.
pub fn wire_to_nostr(
    envelope: &WireEnvelope,
    signer: &SecretKey,
) -> Result<NostrEvent, StoreError> {
    if !verify_wire_envelope(envelope) {
        return Err(StoreError::InvalidInput(
            "refusing to project unverified WireEnvelope onto Nostr".into(),
        ));
    }
    let jcs_line = envelope.to_jcs_line();
    let created_at_secs = (envelope.created_at() / 1000).max(0);

    let (kind, mut tags, content) = match envelope {
        WireEnvelope::Node(node) => {
            let mut tags = vec![
                vec![
                    "stet".to_owned(),
                    "v1".to_owned(),
                    "node".to_owned(),
                    node.id.clone(),
                ],
                vec!["d".to_owned(), node.id.clone()],
                vec!["k".to_owned(), node.kind.as_str().to_owned()],
            ];
            if let Some(parent_id) = &node.parent_id {
                tags.push(vec![
                    "e".to_owned(),
                    parent_id.clone(),
                    String::new(),
                    "reply".to_owned(),
                ]);
            }
            if let Some(prompt_id) = node
                .meta
                .as_object()
                .and_then(|m| m.get("prompt_id"))
                .and_then(Value::as_str)
            {
                tags.push(vec!["i".to_owned(), format!("stet:prompt:{prompt_id}")]);
            }
            tags.push(vec!["stet_envelope".to_owned(), jcs_line]);
            (NOSTR_KIND_STET_NODE, tags, node.content.clone())
        }
        WireEnvelope::Arrow(arrow) => {
            let tags = vec![
                vec![
                    "stet".to_owned(),
                    "v1".to_owned(),
                    "arrow".to_owned(),
                    arrow.id.clone(),
                ],
                vec!["d".to_owned(), arrow.id.clone()],
                vec!["e".to_owned(), arrow.target_id.clone()],
                vec!["e".to_owned(), arrow.source_id.clone()],
                vec![
                    "l".to_owned(),
                    arrow.arrow_type.as_str().to_owned(),
                    arrow.role.as_str().to_owned(),
                ],
                vec!["stet_envelope".to_owned(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_ARROW, tags, jcs_line)
        }
        WireEnvelope::Delegation(del) => {
            let tags = vec![
                vec![
                    "stet".to_owned(),
                    "v1".to_owned(),
                    "delegation".to_owned(),
                    del.id.clone(),
                ],
                vec!["p".to_owned(), del.child_pubkey.clone()],
                vec!["p".to_owned(), del.operator_pubkey.clone()],
                vec!["stet_envelope".to_owned(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_DELEGATION, tags, jcs_line)
        }
        WireEnvelope::Attestation(att) => {
            let tags = vec![
                vec![
                    "stet".to_owned(),
                    "v1".to_owned(),
                    "attestation".to_owned(),
                    att.id.clone(),
                ],
                vec!["e".to_owned(), att.target_id.clone()],
                vec![
                    "l".to_owned(),
                    att.standing.as_str().to_owned(),
                    "stet.standing".to_owned(),
                ],
                vec!["stet_envelope".to_owned(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_ATTESTATION, tags, jcs_line)
        }
    };

    // Include original author pubkey tag if relay publisher differs from original author.
    let publisher_pubkey = identity::xonly_hex(signer);
    if publisher_pubkey != envelope.signer_pubkey() {
        tags.push(vec![
            "author".to_owned(),
            envelope.signer_pubkey().to_owned(),
        ]);
    }

    Ok(sign_nostr_event(
        signer,
        created_at_secs,
        kind,
        tags,
        content,
    ))
}

/// Recover and cryptographically verify the exact [`WireEnvelope`] embedded inside a NIP-01
/// [`NostrEvent`]. Both the outer Nostr event signature and the inner `stet-core/v1` signature
/// must verify.
pub fn nostr_to_wire(event: &NostrEvent) -> Result<WireEnvelope, StoreError> {
    if !verify_nostr_event(event) {
        return Err(StoreError::InvalidInput(
            "invalid Nostr event id or BIP-340 signature".into(),
        ));
    }
    let raw_envelope = event
        .tags
        .iter()
        .find(|tag| tag.first().map(String::as_str) == Some("stet_envelope") && tag.len() >= 2)
        .map(|tag| tag[1].as_str())
        .unwrap_or(event.content.as_str());

    let envelope: WireEnvelope = serde_json::from_str(raw_envelope).map_err(|err| {
        StoreError::InvalidInput(format!("Nostr event carries invalid stet envelope: {err}"))
    })?;
    if !verify_wire_envelope(&envelope) {
        return Err(StoreError::InvalidInput(
            "inner stet-core/v1 envelope failed signature verification".into(),
        ));
    }
    Ok(envelope)
}

pub(crate) fn export_nostr_events_in_conn(
    conn: &Connection,
    include_staged: bool,
) -> Result<Vec<NostrEvent>, StoreError> {
    let envelopes = collect_export_envelopes(conn, include_staged)?;
    let (_, root_seed) = crate::v8::root_seed(conn)?;
    let root_secret = identity::root_secret_key(&root_seed)?;

    let mut events = Vec::with_capacity(envelopes.len());
    for env in &envelopes {
        let signer =
            signing::secret_key_for_local_actor(conn, env.signer_pubkey())?.unwrap_or(root_secret);
        events.push(wire_to_nostr(env, &signer)?);
    }
    Ok(events)
}

/// NIP-01 subscription filter for `REQ` frames.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NostrFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<u16>>,
    #[serde(rename = "#e", default, skip_serializing_if = "Option::is_none")]
    pub e_tags: Option<Vec<String>>,
    #[serde(rename = "#p", default, skip_serializing_if = "Option::is_none")]
    pub p_tags: Option<Vec<String>>,
    #[serde(rename = "#d", default, skip_serializing_if = "Option::is_none")]
    pub d_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Client-to-relay NIP-01 message frames (`EVENT`, `REQ`, `CLOSE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayClientFrame {
    Event(NostrEvent),
    Req {
        subscription_id: String,
        filters: Vec<NostrFilter>,
    },
    Close {
        subscription_id: String,
    },
}

impl RelayClientFrame {
    pub fn to_json(&self) -> Result<String, StoreError> {
        let value = match self {
            RelayClientFrame::Event(ev) => json!(["EVENT", ev]),
            RelayClientFrame::Req {
                subscription_id,
                filters,
            } => {
                let mut arr = Vec::with_capacity(2 + filters.len());
                arr.push(Value::String("REQ".to_owned()));
                arr.push(Value::String(subscription_id.clone()));
                for filter in filters {
                    arr.push(
                        serde_json::to_value(filter)
                            .map_err(|e| StoreError::Internal(e.to_string()))?,
                    );
                }
                Value::Array(arr)
            }
            RelayClientFrame::Close { subscription_id } => json!(["CLOSE", subscription_id]),
        };
        serde_json::to_string(&value).map_err(|e| StoreError::Internal(e.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, StoreError> {
        let arr: Vec<Value> = serde_json::from_str(raw)
            .map_err(|e| StoreError::InvalidInput(format!("invalid NIP-01 client frame: {e}")))?;
        let Some(tag) = arr.first().and_then(Value::as_str) else {
            return Err(StoreError::InvalidInput(
                "NIP-01 client frame must begin with a command string".into(),
            ));
        };
        match tag {
            "EVENT" => {
                if arr.len() != 2 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 client EVENT frame requires 2 elements".into(),
                    ));
                }
                let ev: NostrEvent = serde_json::from_value(arr[1].clone())
                    .map_err(|e| StoreError::InvalidInput(format!("invalid EVENT payload: {e}")))?;
                Ok(RelayClientFrame::Event(ev))
            }
            "REQ" => {
                if arr.len() < 3 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 REQ frame requires subscription_id and at least one filter".into(),
                    ));
                }
                let sub_id = arr[1]
                    .as_str()
                    .ok_or_else(|| {
                        StoreError::InvalidInput("REQ subscription_id must be a string".into())
                    })?
                    .to_owned();
                let mut filters = Vec::with_capacity(arr.len() - 2);
                for item in &arr[2..] {
                    let filter: NostrFilter =
                        serde_json::from_value(item.clone()).map_err(|e| {
                            StoreError::InvalidInput(format!("invalid REQ filter: {e}"))
                        })?;
                    filters.push(filter);
                }
                Ok(RelayClientFrame::Req {
                    subscription_id: sub_id,
                    filters,
                })
            }
            "CLOSE" => {
                if arr.len() != 2 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 CLOSE frame requires 2 elements".into(),
                    ));
                }
                let sub_id = arr[1]
                    .as_str()
                    .ok_or_else(|| {
                        StoreError::InvalidInput("CLOSE subscription_id must be a string".into())
                    })?
                    .to_owned();
                Ok(RelayClientFrame::Close {
                    subscription_id: sub_id,
                })
            }
            other => Err(StoreError::InvalidInput(format!(
                "unknown NIP-01 client frame `{other}`"
            ))),
        }
    }
}

/// Relay-to-client NIP-01 message frames (`EVENT`, `OK`, `EOSE`, `NOTICE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayServerFrame {
    Event {
        subscription_id: String,
        event: NostrEvent,
    },
    Ok {
        event_id: String,
        accepted: bool,
        message: String,
    },
    Eose {
        subscription_id: String,
    },
    Notice {
        message: String,
    },
}

impl RelayServerFrame {
    pub fn to_json(&self) -> Result<String, StoreError> {
        let value = match self {
            RelayServerFrame::Event {
                subscription_id,
                event,
            } => json!(["EVENT", subscription_id, event]),
            RelayServerFrame::Ok {
                event_id,
                accepted,
                message,
            } => json!(["OK", event_id, accepted, message]),
            RelayServerFrame::Eose { subscription_id } => json!(["EOSE", subscription_id]),
            RelayServerFrame::Notice { message } => json!(["NOTICE", message]),
        };
        serde_json::to_string(&value).map_err(|e| StoreError::Internal(e.to_string()))
    }

    pub fn from_json(raw: &str) -> Result<Self, StoreError> {
        let arr: Vec<Value> = serde_json::from_str(raw)
            .map_err(|e| StoreError::InvalidInput(format!("invalid NIP-01 relay frame: {e}")))?;
        let Some(tag) = arr.first().and_then(Value::as_str) else {
            return Err(StoreError::InvalidInput(
                "NIP-01 relay frame must begin with a command string".into(),
            ));
        };
        match tag {
            "EVENT" => {
                if arr.len() != 3 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 relay EVENT frame requires 3 elements".into(),
                    ));
                }
                let subscription_id = arr[1]
                    .as_str()
                    .ok_or_else(|| {
                        StoreError::InvalidInput("EVENT subscription_id must be a string".into())
                    })?
                    .to_owned();
                let event: NostrEvent = serde_json::from_value(arr[2].clone()).map_err(|e| {
                    StoreError::InvalidInput(format!("invalid relay EVENT payload: {e}"))
                })?;
                Ok(RelayServerFrame::Event {
                    subscription_id,
                    event,
                })
            }
            "OK" => {
                if arr.len() != 4 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 OK frame requires 4 elements".into(),
                    ));
                }
                let event_id = arr[1]
                    .as_str()
                    .ok_or_else(|| StoreError::InvalidInput("OK event_id must be a string".into()))?
                    .to_owned();
                let accepted = arr[2].as_bool().ok_or_else(|| {
                    StoreError::InvalidInput("OK accepted flag must be a boolean".into())
                })?;
                let message = arr[3]
                    .as_str()
                    .ok_or_else(|| StoreError::InvalidInput("OK message must be a string".into()))?
                    .to_owned();
                Ok(RelayServerFrame::Ok {
                    event_id,
                    accepted,
                    message,
                })
            }
            "EOSE" => {
                if arr.len() != 2 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 EOSE frame requires 2 elements".into(),
                    ));
                }
                let subscription_id = arr[1]
                    .as_str()
                    .ok_or_else(|| {
                        StoreError::InvalidInput("EOSE subscription_id must be a string".into())
                    })?
                    .to_owned();
                Ok(RelayServerFrame::Eose { subscription_id })
            }
            "NOTICE" => {
                if arr.len() != 2 {
                    return Err(StoreError::InvalidInput(
                        "NIP-01 NOTICE frame requires 2 elements".into(),
                    ));
                }
                let message = arr[1]
                    .as_str()
                    .ok_or_else(|| {
                        StoreError::InvalidInput("NOTICE message must be a string".into())
                    })?
                    .to_owned();
                Ok(RelayServerFrame::Notice { message })
            }
            other => Err(StoreError::InvalidInput(format!(
                "unknown NIP-01 relay frame `{other}`"
            ))),
        }
    }
}
