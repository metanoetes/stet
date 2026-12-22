//! Layer B Nostr NIP-01 event projection, BIP-340 verification, and relay WebSocket JSON frames.
//!
//! Every Stet NIP-06 root and derived `secp256k1` keypair is a native BIP-340 Nostr identity.
//! `wire_to_nostr` and `nostr_to_wire` wrap any `stet-core/v1` canonical JCS wire record in a
//! standard NIP-01 [`NostrEvent`] with queryable NIP tags while preserving the inner canonical
//! JCS envelope and its original BIP-340 signature losslessly.

use rusqlite::Connection;
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{identity, protocol, root_seed, signing, Vault};
use crate::store::StoreError;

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
    Sha256::digest(signing::canonicalize_jcs(&commitment).as_bytes()).into()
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
    signing::verify_hex(&event.pubkey, &event.sig, &digest)
}

fn wire_signer_pubkey(record: &Value) -> Option<&str> {
    let obj = record.as_object()?;
    match obj.get("record").and_then(Value::as_str)? {
        "delegation" => obj.get("operator_pubkey").and_then(Value::as_str),
        "node" | "arrow" | "attestation" => obj.get("author_pubkey").and_then(Value::as_str),
        _ => None,
    }
}

/// Project a verified `stet-core/v1` wire JSON object onto a signed NIP-01 [`NostrEvent`].
///
/// The canonical JCS envelope is preserved in `["stet_envelope", <jcs>]` so [`nostr_to_wire`]
/// recovers the exact `stet-core/v1` payload (including millisecond `created_at` and original
/// author BIP-340 `sig`) while standard Nostr relays can index `e`, `p`, `k`, `d`, and `stet` tags.
pub fn wire_to_nostr(record: &Value, signer: &SecretKey) -> Result<NostrEvent, StoreError> {
    protocol::verify_wire_record(record).map_err(|reason| {
        StoreError::InvalidInput(format!(
            "refusing to project unverified WireEnvelope onto Nostr: {reason}"
        ))
    })?;
    let obj = record.as_object().expect("verified object");
    let jcs_line = signing::canonicalize_jcs(record);
    let created_at_ms = obj.get("created_at").and_then(Value::as_i64).unwrap_or(0);
    let created_at_secs = (created_at_ms / 1000).max(0);
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let rec_kind = obj
        .get("record")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let (kind, mut tags, content) = match rec_kind {
        "node" => {
            let node_kind = obj
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("block")
                .to_owned();
            let mut tags = vec![
                vec!["stet".into(), "v1".into(), "node".into(), id.clone()],
                vec!["d".into(), id],
                vec!["k".into(), node_kind],
            ];
            if let Some(parent_id) = obj.get("parent_id").and_then(Value::as_str) {
                tags.push(vec![
                    "e".into(),
                    parent_id.to_owned(),
                    String::new(),
                    "reply".into(),
                ]);
            }
            if let Some(meta_obj) = obj.get("meta").and_then(Value::as_object) {
                if let Some(prompt_id) = meta_obj
                    .get("census_prompt_jcs_id")
                    .or_else(|| meta_obj.get("prompt_id"))
                    .and_then(Value::as_str)
                {
                    tags.push(vec!["i".into(), format!("stet:prompt:{prompt_id}")]);
                }
                if let Some(code) = meta_obj.get("census_code").and_then(Value::as_str) {
                    tags.push(vec!["t".into(), format!("census:{code}")]);
                }
            }
            tags.push(vec!["stet_envelope".into(), jcs_line]);
            let body = obj
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (NOSTR_KIND_STET_NODE, tags, body)
        }
        "arrow" => {
            let source_id = obj
                .get("source_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let target_id = obj
                .get("target_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let role = obj
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let arrow_type = obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let tags = vec![
                vec!["stet".into(), "v1".into(), "arrow".into(), id.clone()],
                vec!["d".into(), id],
                vec!["e".into(), target_id],
                vec!["e".into(), source_id],
                vec!["l".into(), arrow_type, role],
                vec!["stet_envelope".into(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_ARROW, tags, jcs_line)
        }
        "delegation" => {
            let child = obj
                .get("child_pubkey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let operator = obj
                .get("operator_pubkey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let tags = vec![
                vec!["stet".into(), "v1".into(), "delegation".into(), id],
                vec!["p".into(), child],
                vec!["p".into(), operator],
                vec!["stet_envelope".into(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_DELEGATION, tags, jcs_line)
        }
        "attestation" => {
            let target_id = obj
                .get("target_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let standing = obj
                .get("standing")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let tags = vec![
                vec!["stet".into(), "v1".into(), "attestation".into(), id],
                vec!["e".into(), target_id],
                vec!["l".into(), standing, "stet.standing".into()],
                vec!["stet_envelope".into(), jcs_line.clone()],
            ];
            (NOSTR_KIND_STET_ATTESTATION, tags, jcs_line)
        }
        other => {
            return Err(StoreError::InvalidInput(format!(
                "unsupported record kind `{other}`"
            )))
        }
    };

    let publisher_pubkey = identity::xonly_hex(signer);
    if let Some(author_pk) = wire_signer_pubkey(record) {
        if publisher_pubkey != author_pk {
            tags.push(vec!["author".into(), author_pk.to_owned()]);
        }
    }

    Ok(sign_nostr_event(
        signer,
        created_at_secs,
        kind,
        tags,
        content,
    ))
}

/// Recover and cryptographically verify the exact `stet-core/v1` wire JSON object embedded inside
/// a NIP-01 [`NostrEvent`]. Both outer NIP-01 and inner `stet-core/v1` signatures must verify.
pub fn nostr_to_wire(event: &NostrEvent) -> Result<Value, StoreError> {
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

    let record: Value = serde_json::from_str(raw_envelope).map_err(|err| {
        StoreError::InvalidInput(format!("Nostr event carries invalid stet envelope: {err}"))
    })?;
    protocol::verify_wire_record(&record).map_err(|reason| {
        StoreError::InvalidInput(format!(
            "inner stet-core/v1 envelope failed verification: {reason}"
        ))
    })?;
    Ok(record)
}

pub(crate) fn export_nostr_events_in_conn(
    conn: &Connection,
    include_staged: bool,
) -> Result<Vec<NostrEvent>, StoreError> {
    let outcome = protocol::export_jsonl_in_conn(conn, include_staged)?;
    let (_, seed) = root_seed(conn)?;
    let root_secret = identity::root_secret_key(&seed)?;

    let mut events = Vec::with_capacity(outcome.records.len());
    for record in &outcome.records {
        let signer_pk = wire_signer_pubkey(record).unwrap_or("");
        let signer = signing::secret_key_for_local_actor(conn, signer_pk)?.unwrap_or(root_secret);
        events.push(wire_to_nostr(record, &signer)?);
    }
    Ok(events)
}

impl Vault {
    /// Export verified `stet-core/v1` records wrapped as signed NIP-01 [`NostrEvent`]s.
    /// Never exports `vault_only` or pruned records.
    pub fn export_nostr_events(&self, include_staged: bool) -> Result<Vec<NostrEvent>, StoreError> {
        self.writer
            .read(move |conn| export_nostr_events_in_conn(conn, include_staged))
    }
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
