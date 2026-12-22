//! `stet-core/v1` + `stet-trace/v1` protocol primitives, non-destructive Essay Palette Editions,
//! v8 live pulse/burst ingestion, human arrow attestation/voting, DSH turn import, and
//! `.stet.jsonl` export/import.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::burst::{
    analyze, BurstEvent, BurstThresholds, L0Event, L0Kind, L1Edit, StructuralSignals,
};
use crate::store::StoreError;

use super::model::{
    canonical_heads, Arrow, ArrowRole, ArrowStatus, ArrowType, Attestation, AttestationStanding,
    AuthorRole, Delegation, DpoPair, LiveProjection, NewArrow, NewNode, Node, NodeKind,
    ProjectionKind, Visibility,
};
use super::{
    arrow_in_tx, ensure_derived_actor_in_tx, identity, insert_arrow_returning_id_in_tx,
    insert_node_with_local_meta_in_tx, node_in_tx, now_ms, root_seed, row_to_arrow, row_to_node,
    schema, signing, stored_err, SettledBlock, Vault, ARROW_COLUMNS, NODE_COLUMNS,
};

// ---- UTC session day & base64 helpers -----------------------------------------------------

pub(crate) fn utc_session_day(ms: i64) -> String {
    let days = ms.max(0).div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn decode_base64(input: &str) -> Result<Vec<u8>, StoreError> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    let val_of = |b: u8| -> Result<u8, StoreError> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(StoreError::InvalidInput(
                "automerge_doc_base64 contains invalid base64 character".into(),
            )),
        }
    };
    for chunk in cleaned.chunks(4) {
        match chunk.len() {
            1 => {
                return Err(StoreError::InvalidInput(
                    "automerge_doc_base64 has invalid length".into(),
                ))
            }
            2 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                out.push((a << 2) | (b >> 4));
            }
            3 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                let c = val_of(chunk[2])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
            }
            4 => {
                let a = val_of(chunk[0])?;
                let b = val_of(chunk[1])?;
                let c = val_of(chunk[2])?;
                let d = val_of(chunk[3])?;
                out.push((a << 2) | (b >> 4));
                out.push((b << 4) | (c >> 2));
                out.push((c << 6) | d);
            }
            _ => {}
        }
    }
    Ok(out)
}

fn shallow_merge_json_object(current_json: &str, patch: &Value) -> Result<String, StoreError> {
    let Value::Object(patch_map) = patch else {
        return Err(StoreError::InvalidInput(
            "local_meta patch must be a JSON object".into(),
        ));
    };
    let mut map = match serde_json::from_str::<Value>(current_json) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for (k, v) in patch_map {
        if v.is_null() {
            map.remove(k);
        } else {
            map.insert(k.clone(), v.clone());
        }
    }
    serde_json::to_string(&Value::Object(map))
        .map_err(|err| StoreError::Internal(format!("serialize local_meta_json: {err}")))
}

pub(crate) fn insert_root_attestation_in_tx(
    tx: &Transaction<'_>,
    target_id: &str,
    standing: AttestationStanding,
    valid_until: Option<i64>,
    created_at: i64,
) -> Result<Attestation, StoreError> {
    let (root_pubkey, seed) = root_seed(tx)?;
    let payload = signing::unsigned_attestation_payload(
        target_id,
        &root_pubkey,
        standing,
        valid_until,
        created_at,
    );
    let digest = signing::domain_content_id(signing::DOMAIN_ATTESTATION_V1, &payload);
    let id = hex::encode(digest);
    let root_sk = identity::root_secret_key(&seed)?;
    let sig = identity::sign_bip340(&root_sk, &digest);
    tx.execute(
        "INSERT INTO attestations(id, target_id, author_pubkey, standing, valid_until, \
                                  created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT(id) DO NOTHING",
        params![
            id,
            target_id,
            root_pubkey,
            standing.as_str(),
            valid_until,
            created_at,
            sig.as_slice()
        ],
    )?;
    Ok(Attestation {
        id,
        target_id: target_id.to_owned(),
        author_pubkey: root_pubkey,
        standing,
        valid_until,
        created_at,
        author_sig: hex::encode(sig),
    })
}

pub(crate) fn upsert_witness_if_source_node_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    arrow_id: &str,
    survived: bool,
    created_at: i64,
) -> Result<(), StoreError> {
    let is_node: Option<String> = tx
        .query_row(
            "SELECT id FROM nodes WHERE id = ?1",
            params![source_id],
            |row| row.get(0),
        )
        .optional()?;
    if is_node.is_some() {
        let day = utc_session_day(created_at);
        tx.execute(
            "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
               survived = excluded.survived, session_day = excluded.session_day, \
               created_at = excluded.created_at",
            params![source_id, arrow_id, survived as i64, day, created_at],
        )?;
    }
    Ok(())
}

// ---- Request & Outcome DTOs ---------------------------------------------------------------

/// `create_document`: create a root human-signed content-addressed `Node`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDocumentRequest {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub kind: Option<NodeKind>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    #[serde(default)]
    pub meta: Option<Value>,
    #[serde(default)]
    pub local_meta: Option<Value>,
}

/// One block in `save_essay_draft`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EssayDraftBlockInput {
    pub block_id: String,
    #[serde(default)]
    pub ordinal: Option<i64>,
    #[serde(default)]
    pub kind: Option<ProjectionKind>,
    pub content: String,
}

/// `save_essay_draft`: atomic multi-block draft save + optional `local_meta` merge.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveEssayDraftRequest {
    pub doc_id: String,
    pub blocks: Vec<EssayDraftBlockInput>,
    #[serde(default)]
    pub head_hash: Option<String>,
    #[serde(default)]
    pub automerge_doc_base64: Option<String>,
    #[serde(default)]
    pub local_meta: Option<Value>,
}

/// Outcome of `save_essay_draft`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveEssayDraftOutcome {
    pub doc_id: String,
    pub head_hash: String,
    pub updated_at: i64,
    pub blocks: Vec<LiveProjection>,
}

/// `stet-trace/v1` privacy-preserving composition summary (`docs/PROTOCOL.md` §3.4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceSummary {
    pub schema: String,
    pub edit_span_ms: i64,
    pub burst_count: i64,
    pub revision_count: i64,
    pub paste_ratio: f64,
    pub trace_root_hash: String,
}

/// Outcome of `ingest_v8_pulse`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IngestV8PulseOutcome {
    pub doc_id: String,
    pub accepted_events: usize,
    pub burst_count: usize,
    pub trace_summary: TraceSummary,
}

/// `settle_edition`: non-destructive Essay Palette checkpoint.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleEditionRequest {
    pub doc_id: String,
    #[serde(default)]
    pub trace: Option<Value>,
}

/// Outcome of `settle_edition`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettleEditionOutcome {
    pub doc_id: String,
    pub edition: i64,
    pub snapshot_id: String,
    pub minted_blocks: Vec<SettledBlock>,
    pub reused_block_ids: Vec<String>,
    pub superseded_arrow_ids: Vec<String>,
    pub trace: Option<Value>,
}

/// `create_arrow`: human root-signed content-addressed `canon` `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateArrowRequest {
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub valid_from: Option<i64>,
}

/// `propose_arrow`: derived-bot signed content-addressed `proposed` `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeArrowRequest {
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    pub rationale: String,
}

/// `attest_arrow`: human standing transition over an `Arrow`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttestArrowRequest {
    pub arrow_id: String,
    pub standing: AttestationStanding,
    #[serde(default)]
    pub valid_until: Option<i64>,
}

/// Outcome of `attest_arrow`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttestArrowOutcome {
    pub arrow: Arrow,
    pub attestation: Attestation,
}

/// `import_dsh_turn`: idempotent v8 turn import.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportDshTurnRequest {
    pub session_id: String,
    pub turn: i64,
    pub prompt_text: String,
    pub response_text: String,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
    pub outcome: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub prompt_event_seqs: Vec<i64>,
    #[serde(default)]
    pub response_event_seqs: Vec<i64>,
    #[serde(default)]
    pub prompt_message_ids: Vec<String>,
    #[serde(default)]
    pub response_message_ids: Vec<String>,
    #[serde(default)]
    pub extractor_version: Option<String>,
}

/// Outcome of `import_dsh_turn`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportDshTurnOutcome {
    pub prompt_node_id: String,
    pub response_node_id: String,
    pub already_imported: bool,
}

/// Outcome of `export_jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportJsonlOutcome {
    pub author_pubkey: String,
    pub record_count: usize,
    pub public_node_count: usize,
    pub jsonl: String,
    pub records: Vec<Value>,
}

/// Input to `import_jsonl`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportJsonlRequest {
    pub jsonl: String,
}

/// One rejected line during `import_jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidJsonlLine {
    pub line: usize,
    pub reason: String,
}

/// Outcome of `import_jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportJsonlOutcome {
    pub peer_pubkey: Option<String>,
    pub verified_count: usize,
    pub invalid_lines: Vec<InvalidJsonlLine>,
    pub nodes: Vec<Value>,
    pub arrows: Vec<Value>,
    pub delegations: Vec<Value>,
    pub attestations: Vec<Value>,
    pub trust: String,
}

// ---- Pulse conversion & trace computation -------------------------------------------------

struct ParsedPulseEvents {
    burst_events: Vec<BurstEvent>,
    paste_bytes: i64,
    typed_bytes: i64,
    min_hw_ts_us: Option<i64>,
    max_hw_ts_us: Option<i64>,
}

fn convert_pulse_events(doc_id: &str, events: &[Value]) -> Result<ParsedPulseEvents, StoreError> {
    let has_explicit_edits = events.iter().any(|ev| {
        ev.get("edit").is_some() || ev.get("kind").and_then(Value::as_str) == Some("beforeinput")
    });

    let mut burst_events = Vec::with_capacity(events.len());
    let mut paste_bytes: u64 = 0;
    let mut typed_bytes: u64 = 0;
    let mut min_ts: Option<u64> = None;
    let mut max_ts: Option<u64> = None;

    for (idx, ev) in events.iter().enumerate() {
        let obj = ev.as_object().ok_or_else(|| {
            StoreError::InvalidPulse(format!("event at index {idx} must be a JSON object"))
        })?;
        let hw_ts_us = obj.get("hw_ts_us").and_then(Value::as_u64).ok_or_else(|| {
            StoreError::InvalidPulse(format!(
                "event at index {idx} requires non-negative integer hw_ts_us"
            ))
        })?;
        min_ts = Some(min_ts.map_or(hw_ts_us, |cur| cur.min(hw_ts_us)));
        max_ts = Some(max_ts.map_or(hw_ts_us, |cur| cur.max(hw_ts_us)));

        let node_id = obj
            .get("node_id")
            .or_else(|| obj.get("block_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let tx_id = obj
            .get("tx_id")
            .or_else(|| obj.get("seq"))
            .and_then(Value::as_i64)
            .or(Some((idx + 1) as i64));

        let pulse: Option<L0Event> = if let Some(p_val) = obj.get("pulse") {
            if p_val.is_null() {
                None
            } else {
                Some(serde_json::from_value(p_val.clone()).map_err(|err| {
                    StoreError::InvalidPulse(format!("event {idx} invalid pulse: {err}"))
                })?)
            }
        } else if let Some(kind_val) = obj.get("kind") {
            let payload_val = obj.get("payload").cloned().unwrap_or_else(|| json!({}));
            Some(
                serde_json::from_value(json!({
                    "kind": kind_val,
                    "payload": payload_val,
                }))
                .map_err(|err| {
                    StoreError::InvalidPulse(format!("event {idx} invalid L0 kind/payload: {err}"))
                })?,
            )
        } else {
            None
        };

        let mut signals: StructuralSignals = obj
            .get("signals")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|err| StoreError::InvalidPulse(format!("event {idx} signals: {err}")))?
            .unwrap_or_default();

        let mut edit: Option<L1Edit> = obj
            .get("edit")
            .filter(|v| !v.is_null())
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()
            .map_err(|err| StoreError::InvalidPulse(format!("event {idx} edit: {err}")))?;

        let payload_obj = obj.get("payload").and_then(Value::as_object);

        if let Some(ref l0) = pulse {
            match l0.kind {
                L0Kind::Paste => {
                    let bytes = payload_obj
                        .and_then(|p| p.get("byte_length"))
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            payload_obj
                                .and_then(|p| p.get("text"))
                                .and_then(Value::as_str)
                                .map(|s| s.len() as u64)
                        })
                        .or_else(|| edit.as_ref().map(|e| e.inserted.len() as u64))
                        .unwrap_or(0);
                    paste_bytes = paste_bytes.saturating_add(bytes);
                    if edit.is_none() && bytes > 0 {
                        let inserted = payload_obj
                            .and_then(|p| p.get("text"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| "p".repeat(bytes.min(4096) as usize));
                        edit = Some(L1Edit {
                            inserted,
                            deleted: String::new(),
                        });
                    }
                }
                L0Kind::BeforeInput => {
                    let input_type = payload_obj
                        .and_then(|p| p.get("input_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let data = payload_obj
                        .and_then(|p| p.get("data"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if input_type == "insertParagraph" || input_type == "insertLineBreak" {
                        signals.enter = true;
                        typed_bytes = typed_bytes.saturating_add(1);
                        if edit.is_none() {
                            edit = Some(L1Edit {
                                inserted: "\n".into(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("insertFromPaste") {
                        // Tracked by `paste` event; if standalone beforeinput carries data:
                        if !data.is_empty() && edit.is_none() {
                            edit = Some(L1Edit {
                                inserted: data.to_owned(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("insert") && !data.is_empty() {
                        typed_bytes = typed_bytes.saturating_add(data.len() as u64);
                        if edit.is_none() {
                            edit = Some(L1Edit {
                                inserted: data.to_owned(),
                                deleted: String::new(),
                            });
                        }
                    } else if input_type.starts_with("delete") && edit.is_none() {
                        let del_chars = selection_span_chars(payload_obj).max(1);
                        edit = Some(L1Edit {
                            inserted: String::new(),
                            deleted: "x".repeat(del_chars.min(4096)),
                        });
                    }
                }
                L0Kind::KeyDown if !has_explicit_edits => {
                    let key = l0.payload.key.as_deref().unwrap_or("");
                    if key == "Enter" {
                        signals.enter = true;
                        typed_bytes = typed_bytes.saturating_add(1);
                        edit = Some(L1Edit {
                            inserted: "\n".into(),
                            deleted: String::new(),
                        });
                    } else if key == "Backspace" || key == "Delete" {
                        edit = Some(L1Edit {
                            inserted: String::new(),
                            deleted: "x".into(),
                        });
                    } else if l0.payload.is_typing_keydown()
                        || (key.chars().count() == 1
                            && !l0.payload.modifiers.ctrl
                            && !l0.payload.modifiers.meta
                            && !l0.payload.modifiers.alt)
                    {
                        let ins = if key.is_empty() { "x" } else { key };
                        typed_bytes = typed_bytes.saturating_add(ins.len() as u64);
                        edit = Some(L1Edit {
                            inserted: ins.to_owned(),
                            deleted: String::new(),
                        });
                    }
                }
                _ => {}
            }
        } else if let Some(ref e) = edit {
            typed_bytes = typed_bytes.saturating_add(e.inserted.len() as u64);
        }

        burst_events.push(BurstEvent {
            post_id: doc_id.to_owned(),
            node_id,
            tx_id,
            hw_ts_us,
            pulse,
            edit,
            signals,
        });
    }

    Ok(ParsedPulseEvents {
        burst_events,
        paste_bytes: paste_bytes.min(i64::MAX as u64) as i64,
        typed_bytes: typed_bytes.min(i64::MAX as u64) as i64,
        min_hw_ts_us: min_ts.map(|v| v.min(i64::MAX as u64) as i64),
        max_hw_ts_us: max_ts.map(|v| v.min(i64::MAX as u64) as i64),
    })
}

fn selection_span_chars(payload_obj: Option<&Map<String, Value>>) -> usize {
    let Some(range) = payload_obj
        .and_then(|p| p.get("range"))
        .and_then(Value::as_object)
    else {
        return 1;
    };
    let anchor_node = range
        .get("anchor")
        .and_then(|a| a.get("node_id"))
        .and_then(Value::as_str);
    let head_node = range
        .get("head")
        .and_then(|h| h.get("node_id"))
        .and_then(Value::as_str);
    if anchor_node.is_some() && anchor_node == head_node {
        let a_off = range
            .get("anchor")
            .and_then(|a| a.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let h_off = range
            .get("head")
            .and_then(|h| h.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        a_off.abs_diff(h_off) as usize
    } else {
        1
    }
}

fn rebuild_bursts_and_trace_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
    now: i64,
) -> Result<TraceSummary, StoreError> {
    struct StoredBatch {
        session_id: String,
        paste_bytes: i64,
        typed_bytes: i64,
        min_hw_ts_us: Option<i64>,
        max_hw_ts_us: Option<i64>,
        batch_hash: String,
        events_json: String,
    }

    let mut stmt = tx.prepare(
        "SELECT session_id, paste_bytes, typed_bytes, min_hw_ts_us, max_hw_ts_us, \
                batch_hash, events_json \
         FROM v8_pulse_batches WHERE doc_id = ?1 ORDER BY id",
    )?;
    let batches: Vec<StoredBatch> = stmt
        .query_map(params![doc_id], |row| {
            Ok(StoredBatch {
                session_id: row.get(0)?,
                paste_bytes: row.get(1)?,
                typed_bytes: row.get(2)?,
                min_hw_ts_us: row.get(3)?,
                max_hw_ts_us: row.get(4)?,
                batch_hash: row.get(5)?,
                events_json: row.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut all_events: Vec<BurstEvent> = Vec::new();
    let mut session_spans: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut total_paste_bytes: i64 = 0;
    let mut total_typed_bytes: i64 = 0;
    let mut max_ts_us: u64 = 0;

    for batch in &batches {
        total_paste_bytes = total_paste_bytes.saturating_add(batch.paste_bytes);
        total_typed_bytes = total_typed_bytes.saturating_add(batch.typed_bytes);
        if let (Some(b_min), Some(b_max)) = (batch.min_hw_ts_us, batch.max_hw_ts_us) {
            session_spans
                .entry(batch.session_id.clone())
                .and_modify(|(s_min, s_max)| {
                    *s_min = (*s_min).min(b_min);
                    *s_max = (*s_max).max(b_max);
                })
                .or_insert((b_min, b_max));
        }
        let raw_events: Vec<Value> = serde_json::from_str(&batch.events_json)
            .map_err(|err| StoreError::InvalidStoredValue(err.to_string()))?;
        let parsed = convert_pulse_events(doc_id, &raw_events)?;
        for ev in parsed.burst_events {
            max_ts_us = max_ts_us.max(ev.hw_ts_us);
            all_events.push(ev);
        }
    }

    let thresholds = BurstThresholds::default();
    let flush_hw_us = max_ts_us.saturating_add(thresholds.pause_us + 1);
    let drafts = if all_events.is_empty() {
        Vec::new()
    } else {
        analyze(&all_events, &thresholds, flush_hw_us)
    };

    // Replace `doc_id`'s rows in `v8_bursts` with the deterministic snapshots.
    tx.execute("DELETE FROM v8_bursts WHERE doc_id = ?1", params![doc_id])?;

    let mut hasher = Sha256::new();
    hasher.update(b"stet.trace.root.v1\0");
    hasher.update(doc_id.as_bytes());
    hasher.update(b"\0batches\0");
    for batch in &batches {
        hasher.update(batch.batch_hash.as_bytes());
        hasher.update(b"\n");
    }
    hasher.update(b"\0bursts\0");

    let mut revision_count: i64 = 0;
    for (idx, draft) in drafts.iter().enumerate() {
        let is_rev = draft.is_revision() || draft.undo_count > 0;
        if is_rev {
            revision_count += 1;
        }
        let close_reason = serde_json::to_value(draft.close_reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "pause".to_owned());
        let block_id = draft.node_id.clone().unwrap_or_default();
        let tx_first = draft.tx_first.unwrap_or(0);
        let tx_last = draft.tx_last.unwrap_or(tx_first);
        let t_start = draft.t_start_hw_us.min(i64::MAX as u64) as i64;
        let t_end = draft.t_end_hw_us.min(i64::MAX as u64) as i64;

        // Commit draft JCS into trace_root_hash before assigning DB burst_id so root hash is
        // pure over the document's edits regardless of table rowids.
        let draft_val = serde_json::to_value(draft)
            .map_err(|err| StoreError::Internal(format!("serialize burst draft: {err}")))?;
        let draft_jcs = signing::canonicalize_jcs(&draft_val);
        hasher.update(draft_jcs.as_bytes());
        hasher.update(b"\n");

        tx.execute(
            "INSERT INTO v8_bursts(doc_id, block_id, tx_first, tx_last, t_start_hw_us, \
                                   t_end_hw_us, close_reason, high_friction, is_revision, \
                                   paste_bytes, snapshot_json, created_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?11)",
            params![
                doc_id,
                block_id,
                tx_first,
                tx_last,
                t_start,
                t_end,
                close_reason,
                draft.high_friction as i64,
                is_rev as i64,
                draft_jcs,
                now + idx as i64
            ],
        )?;
    }

    let edit_span_us: i64 = session_spans
        .values()
        .map(|(s_min, s_max)| s_max.saturating_sub(*s_min))
        .fold(0i64, i64::saturating_add);
    let edit_span_ms = edit_span_us / 1_000;
    let total_input_bytes = total_paste_bytes.saturating_add(total_typed_bytes);
    let paste_ratio = if total_input_bytes <= 0 {
        0.0
    } else {
        let raw = (total_paste_bytes as f64 / total_input_bytes as f64).clamp(0.0, 1.0);
        (raw * 10_000.0).round() / 10_000.0
    };
    let trace_root_hash = hex::encode(hasher.finalize());

    Ok(TraceSummary {
        schema: "stet.trace.v1".to_owned(),
        edit_span_ms,
        burst_count: drafts.len() as i64,
        revision_count,
        paste_ratio,
        trace_root_hash,
    })
}

fn compute_existing_doc_trace_in_tx(
    tx: &Transaction<'_>,
    doc_id: &str,
) -> Result<Option<Value>, StoreError> {
    let batch_count: i64 = tx.query_row(
        "SELECT count(*) FROM v8_pulse_batches WHERE doc_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    if batch_count == 0 {
        return Ok(None);
    }
    let summary = rebuild_bursts_and_trace_in_tx(tx, doc_id, now_ms())?;
    let val = serde_json::to_value(summary)
        .map_err(|err| StoreError::Internal(format!("serialize trace summary: {err}")))?;
    Ok(Some(val))
}

// ---- Vault methods ------------------------------------------------------------------------

impl Vault {
    /// List all root-signed `stet.delegation.v1` records in creation order.
    pub fn list_delegations(&self) -> Result<Vec<Delegation>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, operator_pubkey, child_pubkey, author_role, label, created_at, \
                        expires_at, author_sig \
                 FROM delegations ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Delegation {
                    id: row.get(0)?,
                    operator_pubkey: row.get(1)?,
                    child_pubkey: row.get(2)?,
                    author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?)
                        .map_err(stored_err)?,
                    label: row.get(4)?,
                    created_at: row.get(5)?,
                    expires_at: row.get(6)?,
                    author_sig: hex::encode(row.get::<_, Vec<u8>>(7)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// List all root-signed `stet.attestation.v1` records in creation order.
    pub fn list_attestations(&self) -> Result<Vec<Attestation>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, target_id, author_pubkey, standing, valid_until, created_at, author_sig \
                 FROM attestations ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(Attestation {
                    id: row.get(0)?,
                    target_id: row.get(1)?,
                    author_pubkey: row.get(2)?,
                    standing: AttestationStanding::from_stored(&row.get::<_, String>(3)?)
                        .map_err(stored_err)?,
                    valid_until: row.get(4)?,
                    created_at: row.get(5)?,
                    author_sig: hex::encode(row.get::<_, Vec<u8>>(6)?),
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// List all local `dpo_pairs` rows in creation order.
    pub fn list_dpo_pairs(&self) -> Result<Vec<DpoPair>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, meme_or_node_id, prompt_context, preferred_text, rejected_text, \
                        signal_source, weight, created_at \
                 FROM dpo_pairs ORDER BY created_at, id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DpoPair {
                    id: row.get(0)?,
                    meme_or_node_id: row.get(1)?,
                    prompt_context: row.get(2)?,
                    preferred_text: row.get(3)?,
                    rejected_text: row.get(4)?,
                    signal_source: row.get(5)?,
                    weight: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// `create_document`: create a root human-signed content-addressed `Node`.
    pub fn create_document(&self, request: CreateDocumentRequest) -> Result<Node, StoreError> {
        let text = request.text.trim().to_owned();
        if text.is_empty() {
            return Err(StoreError::InvalidInput(
                "text must be a non-empty string".into(),
            ));
        }
        let kind = request.kind.unwrap_or(NodeKind::Block);
        let visibility = request.visibility.unwrap_or(Visibility::Staged);
        let (extra_meta_json, candidate_meta_json) = match request.meta {
            None | Some(Value::Null) => (None, r#"{"head_hash":"","heads":[]}"#.to_owned()),
            Some(Value::Object(mut map)) => {
                let extra = serde_json::to_string(&Value::Object(map.clone()))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;
                map.entry("head_hash".to_owned())
                    .or_insert_with(|| Value::String(String::new()));
                map.entry("heads".to_owned())
                    .or_insert_with(|| Value::Array(Vec::new()));
                let merged = serde_json::to_string(&Value::Object(map))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;
                (Some(extra), merged)
            }
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "meta must be a JSON object".into(),
                ))
            }
        };
        let local_meta_json = match request.local_meta {
            None | Some(Value::Null) => "{}".to_owned(),
            Some(Value::Object(map)) => serde_json::to_string(&Value::Object(map))
                .map_err(|err| StoreError::Internal(err.to_string()))?,
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "local_meta must be a JSON object".into(),
                ))
            }
        };
        self.writer.write_value(move |tx| {
            let (root_pubkey, _) = root_seed(tx)?;
            let mut created_at = now_ms();
            let mut input = NewNode {
                id: String::new(),
                kind,
                author_pubkey: root_pubkey,
                parent_id: None,
                span: None,
                content: text,
                visibility,
                publish_after: None,
                heads: Vec::new(),
                meta_json: extra_meta_json,
                created_at,
            };
            // Guard sub-millisecond identical document creation from primary-key collision.
            loop {
                let candidate_id =
                    signing::compute_node_id(&input, AuthorRole::Human, &candidate_meta_json);
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM nodes WHERE id = ?1",
                        params![candidate_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    break;
                }
                created_at += 1;
                input.created_at = created_at;
            }
            let node_id = insert_node_with_local_meta_in_tx(tx, &input, &local_meta_json)?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("created document node vanished".into()))
        })
    }

    /// `save_essay_draft`: atomically upsert ordered live projection blocks, remove deleted blocks,
    /// and optionally shallow-merge `local_meta` onto the document node.
    pub fn save_essay_draft(
        &self,
        request: SaveEssayDraftRequest,
    ) -> Result<SaveEssayDraftOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let mut seen_ids = BTreeSet::new();
        for block in &request.blocks {
            let bid = block.block_id.trim();
            if bid.is_empty() {
                return Err(StoreError::InvalidInput(
                    "block_id must not be empty".into(),
                ));
            }
            if !seen_ids.insert(bid.to_owned()) {
                return Err(StoreError::InvalidInput(format!(
                    "duplicate block_id `{bid}` in blocks"
                )));
            }
        }
        if let Some(ref patch) = request.local_meta {
            if !patch.is_null() && !patch.is_object() {
                return Err(StoreError::InvalidInput(
                    "local_meta must be a JSON object".into(),
                ));
            }
        }
        let automerge_bytes = match request.automerge_doc_base64.as_deref().map(str::trim) {
            Some(b64) if !b64.is_empty() => Some(decode_base64(b64)?),
            _ => None,
        };
        let joined_text = request
            .blocks
            .iter()
            .map(|b| b.content.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let head_hash = match request.head_hash.as_deref().map(str::trim) {
            Some(h) if !h.is_empty() => h.to_ascii_lowercase(),
            _ => schema::sha256_hex(joined_text.as_bytes()),
        };

        self.writer.write_value(move |tx| {
            let doc_row: Option<(String, String)> = tx
                .query_row(
                    "SELECT visibility, local_meta_json FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((doc_vis, current_local_meta)) = doc_row else {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            };
            let max_prev_updated: i64 = tx.query_row(
                "SELECT COALESCE(MAX(updated_at), 0) FROM live_projections WHERE doc_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let updated_at = now_ms().max(max_prev_updated + 1).max(1);

            for (idx, block) in request.blocks.iter().enumerate() {
                let block_id = block.block_id.trim();
                let ordinal = block.ordinal.unwrap_or(idx as i64);
                let kind = block.kind.unwrap_or(ProjectionKind::Paragraph);
                let am_blob = if idx == 0 {
                    automerge_bytes.as_deref()
                } else {
                    None
                };
                tx.execute(
                    "INSERT INTO live_projections(doc_id, block_id, ordinal, kind, content, \
                                                  head_hash, updated_at, automerge_doc, visibility) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                     ON CONFLICT(doc_id, block_id) DO UPDATE SET \
                       ordinal = excluded.ordinal, \
                       kind = excluded.kind, \
                       content = excluded.content, \
                       head_hash = excluded.head_hash, \
                       updated_at = excluded.updated_at, \
                       automerge_doc = COALESCE(excluded.automerge_doc, live_projections.automerge_doc), \
                       visibility = excluded.visibility",
                    params![
                        doc_id,
                        block_id,
                        ordinal,
                        kind.as_str(),
                        block.content,
                        head_hash,
                        updated_at,
                        am_blob,
                        doc_vis
                    ],
                )?;
            }

            if !request.blocks.is_empty() {
                let keep_ids: BTreeSet<String> = request
                    .blocks
                    .iter()
                    .map(|b| b.block_id.trim().to_owned())
                    .collect();
                let existing_ids: Vec<String> = {
                    let mut stmt = tx
                        .prepare("SELECT block_id FROM live_projections WHERE doc_id = ?1")?;
                    let rows = stmt.query_map(params![doc_id], |row| row.get(0))?;
                    rows.collect::<rusqlite::Result<Vec<_>>>()?
                };
                for existing_id in existing_ids {
                    if !keep_ids.contains(&existing_id) {
                        tx.execute(
                            "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                            params![doc_id, existing_id],
                        )?;
                    }
                }
            }

            if let Some(ref patch) = request.local_meta {
                if !patch.is_null() {
                    let merged = shallow_merge_json_object(&current_local_meta, patch)?;
                    tx.execute(
                        "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                        params![merged, doc_id],
                    )?;
                }
            }

            let blocks = {
                let mut stmt = tx.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |row| {
                    Ok(LiveProjection {
                        doc_id: row.get(0)?,
                        block_id: row.get(1)?,
                        ordinal: row.get(2)?,
                        kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                            .map_err(stored_err)?,
                        content: row.get(4)?,
                        head_hash: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            Ok(SaveEssayDraftOutcome {
                doc_id,
                head_hash,
                updated_at,
                blocks,
            })
        })
    }

    /// `ingest_v8_pulse`: persist a `@stet/pulse` `PulseBatch`, run deterministic burst analysis,
    /// store `v8_bursts`, and return the updated `stet.trace.v1` summary.
    pub fn ingest_v8_pulse(&self, params: Value) -> Result<IngestV8PulseOutcome, StoreError> {
        let batch_val = match params.get("batch") {
            Some(inner) if inner.is_object() => inner.clone(),
            _ => params,
        };
        let batch_obj = batch_val
            .as_object()
            .ok_or_else(|| StoreError::InvalidPulse("pulse batch must be a JSON object".into()))?;
        let doc_id = batch_obj
            .get("doc_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| StoreError::InvalidInput("doc_id must be a non-empty string".into()))?
            .to_owned();
        let session_id = match batch_obj.get("session_id") {
            Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
            Some(_) => {
                return Err(StoreError::InvalidPulse(
                    "session_id must be a non-empty string".into(),
                ))
            }
            None => "default".to_owned(),
        };
        let explicit_batch_seq = match batch_obj.get("batch_seq") {
            Some(v) => {
                let seq = v.as_i64().ok_or_else(|| {
                    StoreError::InvalidPulse("batch_seq must be an integer >= 0".into())
                })?;
                if seq < 0 {
                    return Err(StoreError::InvalidPulse("batch_seq must be >= 0".into()));
                }
                Some(seq)
            }
            None => None,
        };
        let events_val = batch_obj
            .get("events")
            .ok_or_else(|| StoreError::InvalidPulse("events array is required".into()))?;
        let events = events_val
            .as_array()
            .ok_or_else(|| StoreError::InvalidPulse("events must be a JSON array".into()))?
            .clone();

        let parsed = convert_pulse_events(&doc_id, &events)?;
        let accepted_events = parsed.burst_events.len();
        let events_jcs = signing::canonicalize_jcs(&Value::Array(events));
        let batch_hash = schema::sha256_hex(events_jcs.as_bytes());

        self.writer.write_value(move |tx| {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            }
            let batch_seq = match explicit_batch_seq {
                Some(seq) => seq,
                None => tx.query_row(
                    "SELECT COALESCE(MAX(batch_seq), -1) + 1 FROM v8_pulse_batches \
                     WHERE session_id = ?1 AND doc_id = ?2",
                    params![session_id, doc_id],
                    |row| row.get(0),
                )?,
            };
            let now = now_ms();
            tx.execute(
                "INSERT INTO v8_pulse_batches(doc_id, session_id, batch_seq, event_count, \
                                              paste_bytes, typed_bytes, min_hw_ts_us, \
                                              max_hw_ts_us, batch_hash, events_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) \
                 ON CONFLICT(session_id, doc_id, batch_seq) DO NOTHING",
                params![
                    doc_id,
                    session_id,
                    batch_seq,
                    accepted_events as i64,
                    parsed.paste_bytes,
                    parsed.typed_bytes,
                    parsed.min_hw_ts_us,
                    parsed.max_hw_ts_us,
                    batch_hash,
                    events_jcs,
                    now
                ],
            )?;

            let trace_summary = rebuild_bursts_and_trace_in_tx(tx, &doc_id, now)?;
            let burst_count = trace_summary.burst_count.max(0) as usize;
            Ok(IngestV8PulseOutcome {
                doc_id,
                accepted_events,
                burst_count,
                trace_summary,
            })
        })
    }

    /// `settle_edition`: non-destructive Essay Palette checkpoint that mints/reuses signed
    /// content-addressed `block` nodes, emits `associative.supersedes` arrows for edited blocks,
    /// mints one `snapshot` node, and leaves `live_projections` intact.
    pub fn settle_edition(
        &self,
        request: SettleEditionRequest,
    ) -> Result<SettleEditionOutcome, StoreError> {
        let doc_id = request.doc_id.trim().to_owned();
        if doc_id.is_empty() {
            return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
        }
        let explicit_trace = match request.trace {
            None | Some(Value::Null) => None,
            Some(Value::Object(mut map)) => {
                map.entry("schema".to_owned())
                    .or_insert_with(|| Value::String("stet.trace.v1".to_owned()));
                Some(Value::Object(map))
            }
            Some(_) => {
                return Err(StoreError::InvalidInput(
                    "trace must be a JSON object when provided".into(),
                ))
            }
        };

        self.writer.write_value(move |tx| {
            let doc_exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .optional()?;
            if doc_exists.is_none() {
                return Err(StoreError::PostNotFound(doc_id.clone()));
            }

            let effective: String = tx.query_row(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                params![doc_id],
                |row| row.get(0),
            )?;
            let visibility = Visibility::from_stored(&effective)?;

            let live_blocks: Vec<LiveProjection> = {
                let mut stmt = tx.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id",
                )?;
                let rows = stmt.query_map(params![doc_id], |row| {
                    Ok(LiveProjection {
                        doc_id: row.get(0)?,
                        block_id: row.get(1)?,
                        ordinal: row.get(2)?,
                        kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                            .map_err(stored_err)?,
                        content: row.get(4)?,
                        head_hash: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            if live_blocks.is_empty() {
                return Err(StoreError::InvalidInput(format!(
                    "document `{doc_id}` has no live blocks to settle"
                )));
            }

            // Determine next edition and locate latest prior edition's settled block nodes.
            let prior_snapshots: Vec<Node> = {
                let mut stmt = tx.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'snapshot' ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut max_edition: i64 = 0;
            let mut latest_snapshot: Option<Node> = None;
            for snap in prior_snapshots {
                if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&snap.meta_json) {
                    if let Some(ed) = meta.get("edition").and_then(Value::as_i64) {
                        if ed >= max_edition {
                            max_edition = ed;
                            latest_snapshot = Some(snap);
                        }
                    }
                }
            }
            let edition = max_edition + 1;

            let mut prior_blocks: BTreeMap<String, Node> = BTreeMap::new();
            if let Some(ref snap) = latest_snapshot {
                if let Ok(Value::Object(meta)) = serde_json::from_str::<Value>(&snap.meta_json) {
                    let block_ids = meta
                        .get("block_ids")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let block_node_ids = meta
                        .get("block_node_ids")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for (bid_val, nid_val) in block_ids.iter().zip(block_node_ids.iter()) {
                        if let (Some(bid), Some(nid)) = (bid_val.as_str(), nid_val.as_str()) {
                            if let Some(prev_node) = node_in_tx(tx, nid)? {
                                prior_blocks.insert(bid.to_owned(), prev_node);
                            }
                        }
                    }
                }
            }
            if prior_blocks.is_empty() {
                // Fallback to any prior settled block nodes under `doc_id`.
                let mut stmt = tx.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes \
                     WHERE parent_id = ?1 AND kind = 'block' ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map(params![doc_id], row_to_node)?;
                for row in rows {
                    let prev_node = row?;
                    if let Ok(Value::Object(meta)) =
                        serde_json::from_str::<Value>(&prev_node.meta_json)
                    {
                        if let Some(bid) = meta
                            .get("settled_from")
                            .and_then(|sf| sf.get("block_id"))
                            .and_then(Value::as_str)
                        {
                            prior_blocks.insert(bid.to_owned(), prev_node);
                        }
                    }
                }
            }

            let trace = match explicit_trace {
                Some(val) => Some(val),
                None => compute_existing_doc_trace_in_tx(tx, &doc_id)?,
            };

            let max_prior_ts: i64 = tx.query_row(
                "SELECT COALESCE(MAX(created_at), 0) FROM ( \
                   SELECT created_at FROM nodes WHERE id = ?1 OR parent_id = ?1 \
                   UNION ALL \
                   SELECT valid_from AS created_at FROM arrows WHERE source_id = ?1 \
                 )",
                params![doc_id],
                |row| row.get(0),
            )?;
            let now = now_ms().max(max_prior_ts + 1);
            let (root_pubkey, _) = root_seed(tx)?;

            let mut minted_blocks = Vec::new();
            let mut reused_block_ids = Vec::new();
            let mut superseded_arrow_ids = Vec::new();
            let mut edition_block_ids = Vec::with_capacity(live_blocks.len());
            let mut edition_block_node_ids = Vec::with_capacity(live_blocks.len());

            for live in &live_blocks {
                edition_block_ids.push(live.block_id.clone());
                if let Some(prior_node) = prior_blocks.get(&live.block_id) {
                    if prior_node.content == live.content {
                        reused_block_ids.push(prior_node.id.clone());
                        edition_block_node_ids.push(prior_node.id.clone());
                        continue;
                    }
                }

                let heads: Vec<String> = live
                    .head_hash
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                    .map(str::to_owned)
                    .collect();
                let canonical = canonical_heads(&heads);
                let mut meta_map = Map::new();
                meta_map.insert(
                    "settled_from".into(),
                    json!({
                        "doc_id": doc_id,
                        "block_id": live.block_id,
                        "edition": edition,
                        "kind": live.kind.as_str(),
                        "ordinal": live.ordinal,
                        "projection_updated_at": live.updated_at,
                        "projection_head_hash": live.head_hash,
                    }),
                );
                if let Some(ref trace_val) = trace {
                    meta_map.insert("trace".into(), trace_val.clone());
                }
                let meta_str = serde_json::to_string(&Value::Object(meta_map))
                    .map_err(|err| StoreError::Internal(err.to_string()))?;

                let block_node_id = insert_node_with_local_meta_in_tx(
                    tx,
                    &NewNode {
                        id: String::new(),
                        kind: NodeKind::Block,
                        author_pubkey: root_pubkey.clone(),
                        parent_id: Some(doc_id.clone()),
                        span: None,
                        content: live.content.clone(),
                        visibility,
                        publish_after: None,
                        heads: canonical.heads.clone(),
                        meta_json: Some(meta_str),
                        created_at: now,
                    },
                    "{}",
                )?;

                let contains_arrow_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: doc_id.clone(),
                        target_id: block_node_id.clone(),
                        role: ArrowRole::Structural,
                        arrow_type: ArrowType::Contains,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!(
                            "edition {edition} settled from live block `{}`",
                            live.block_id
                        )),
                        meta_json: Some(
                            json!({
                                "edition": edition,
                                "block_id": live.block_id,
                                "ordinal": live.ordinal,
                            })
                            .to_string(),
                        ),
                        valid_from: now,
                        valid_until: None,
                        created_at: now,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &contains_arrow_id,
                    AttestationStanding::Canon,
                    None,
                    now,
                )?;
                upsert_witness_if_source_node_in_tx(tx, &doc_id, &contains_arrow_id, true, now)?;

                if let Some(prior_node) = prior_blocks.get(&live.block_id) {
                    let max_prior_arrow_vf: i64 = tx.query_row(
                        "SELECT COALESCE(MAX(valid_from), 0) FROM arrows WHERE source_id = ?1",
                        params![prior_node.id],
                        |row| row.get(0),
                    )?;
                    let supersedes_vf = now.max(max_prior_arrow_vf + 1);
                    let sup_arrow_id = insert_arrow_returning_id_in_tx(
                        tx,
                        &NewArrow {
                            id: String::new(),
                            source_id: block_node_id.clone(),
                            target_id: prior_node.id.clone(),
                            role: ArrowRole::Associative,
                            arrow_type: ArrowType::Supersedes,
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(format!(
                                "edition {edition} supersedes prior block `{}`",
                                live.block_id
                            )),
                            meta_json: Some(
                                json!({
                                    "edition": edition,
                                    "block_id": live.block_id,
                                })
                                .to_string(),
                            ),
                            valid_from: supersedes_vf,
                            valid_until: None,
                            created_at: supersedes_vf,
                        },
                    )?;
                    insert_root_attestation_in_tx(
                        tx,
                        &sup_arrow_id,
                        AttestationStanding::Canon,
                        None,
                        supersedes_vf,
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &block_node_id,
                        &sup_arrow_id,
                        true,
                        supersedes_vf,
                    )?;
                    superseded_arrow_ids.push(sup_arrow_id);
                }

                edition_block_node_ids.push(block_node_id.clone());
                minted_blocks.push(SettledBlock {
                    block_id: live.block_id.clone(),
                    node_id: block_node_id,
                    arrow_id: contains_arrow_id,
                    projection_head_hash: live.head_hash.clone(),
                    head_hash: canonical.head_hash,
                    heads: canonical.heads,
                });
            }

            let snapshot_content = live_blocks
                .iter()
                .map(|b| b.content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n");
            let mut snap_meta = Map::new();
            snap_meta.insert("edition".into(), json!(edition));
            snap_meta.insert("doc_id".into(), json!(doc_id));
            snap_meta.insert("block_node_ids".into(), json!(edition_block_node_ids));
            snap_meta.insert("block_ids".into(), json!(edition_block_ids));
            if let Some(ref trace_val) = trace {
                snap_meta.insert("trace".into(), trace_val.clone());
            }
            let snap_meta_str = serde_json::to_string(&Value::Object(snap_meta))
                .map_err(|err| StoreError::Internal(err.to_string()))?;

            let snapshot_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::Snapshot,
                    author_pubkey: root_pubkey.clone(),
                    parent_id: Some(doc_id.clone()),
                    span: None,
                    content: snapshot_content,
                    visibility,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(snap_meta_str),
                    created_at: now,
                },
                "{}",
            )?;

            for (idx, block_node_id) in edition_block_node_ids.iter().enumerate() {
                let snap_contains_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: snapshot_id.clone(),
                        target_id: block_node_id.clone(),
                        role: ArrowRole::Structural,
                        arrow_type: ArrowType::Contains,
                        author_pubkey: root_pubkey.clone(),
                        status: ArrowStatus::Canon,
                        rationale: Some(format!("edition {edition} snapshot block {idx}")),
                        meta_json: Some(
                            json!({
                                "ordinal": idx,
                                "edition": edition,
                                "block_id": edition_block_ids[idx],
                            })
                            .to_string(),
                        ),
                        valid_from: now,
                        valid_until: None,
                        created_at: now,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &snap_contains_id,
                    AttestationStanding::Canon,
                    None,
                    now,
                )?;
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &snapshot_id,
                    &snap_contains_id,
                    true,
                    now,
                )?;
            }

            Ok(SettleEditionOutcome {
                doc_id,
                edition,
                snapshot_id,
                minted_blocks,
                reused_block_ids,
                superseded_arrow_ids,
                trace,
            })
        })
    }

    /// `set_visibility`: update a node's own visibility (plus its live scratchpad and any settled
    /// edition children that shared the document's previous visibility) and return the updated `Node`.
    pub fn set_visibility(
        &self,
        node_id: &str,
        visibility: Visibility,
    ) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        self.writer.write_value(move |tx| {
            let old_vis: Option<String> = tx
                .query_row(
                    "SELECT visibility FROM nodes WHERE id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(old_vis) = old_vis else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            tx.execute(
                "UPDATE nodes SET visibility = ?1 WHERE id = ?2",
                params![visibility.as_str(), node_id],
            )?;
            // Propagate visibility change to settled edition children (`block` / `snapshot`) that
            // inherited the document's previous visibility so `node_effective_visibility` over
            // bidirectional `structural.contains` links reflects the document's new standing,
            // without ever declassifying an explicitly `vault_only` child.
            tx.execute(
                "UPDATE nodes SET visibility = ?1 \
                 WHERE parent_id = ?2 AND visibility = ?3 \
                   AND (json_extract(meta_json, '$.settled_from.doc_id') = ?2 \
                        OR json_extract(meta_json, '$.doc_id') = ?2)",
                params![visibility.as_str(), node_id, old_vis],
            )?;
            tx.execute(
                "UPDATE live_projections SET visibility = ?1 WHERE doc_id = ?2",
                params![visibility.as_str(), node_id],
            )?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))
        })
    }

    /// `update_local_meta`: shallow-merge `patch` into `nodes.local_meta_json` without touching
    /// signed `meta_json` or breaking `author_sig`.
    pub fn update_local_meta(&self, node_id: &str, patch: Value) -> Result<Node, StoreError> {
        let node_id = node_id.trim().to_owned();
        if node_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        if !patch.is_object() {
            return Err(StoreError::InvalidInput(
                "patch must be a JSON object".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let current: Option<String> = tx
                .query_row(
                    "SELECT local_meta_json FROM nodes WHERE id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(current) = current else {
                return Err(StoreError::PostNotFound(node_id.clone()));
            };
            let merged = shallow_merge_json_object(&current, &patch)?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![merged, node_id],
            )?;
            node_in_tx(tx, &node_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))
        })
    }

    /// `create_arrow`: mint a human root-signed content-addressed `canon` `Arrow` together with
    /// a root-signed `canon` `Attestation` and `ArrowWitness` (when `source_id` is a node).
    pub fn create_arrow(&self, request: CreateArrowRequest) -> Result<Arrow, StoreError> {
        let source_id = request.source_id.trim().to_owned();
        let target_id = request.target_id.trim().to_owned();
        if source_id.is_empty() || target_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "source_id and target_id must not be empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let (root_pubkey, _) = root_seed(tx)?;
            let now = now_ms();
            let valid_from = request.valid_from.unwrap_or(now);
            let arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: source_id.clone(),
                    target_id,
                    role: request.role,
                    arrow_type: request.arrow_type,
                    author_pubkey: root_pubkey,
                    status: ArrowStatus::Canon,
                    rationale: request.rationale,
                    meta_json: None,
                    valid_from,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            insert_root_attestation_in_tx(tx, &arrow_id, AttestationStanding::Canon, None, now)?;
            upsert_witness_if_source_node_in_tx(tx, &source_id, &arrow_id, true, now)?;
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("created arrow vanished".into()))
        })
    }

    /// `propose_arrow`: mint a derived-bot signed content-addressed `proposed` `Arrow`.
    pub fn propose_arrow(&self, request: ProposeArrowRequest) -> Result<Arrow, StoreError> {
        let source_id = request.source_id.trim().to_owned();
        let target_id = request.target_id.trim().to_owned();
        let rationale = request.rationale.trim().to_owned();
        if source_id.is_empty() || target_id.is_empty() || rationale.is_empty() {
            return Err(StoreError::InvalidInput(
                "source_id, target_id, and rationale must be non-empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let bot = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, "stet-mcp")?;
            let now = now_ms();
            let arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id,
                    target_id,
                    role: request.role,
                    arrow_type: request.arrow_type,
                    author_pubkey: bot.pubkey,
                    status: ArrowStatus::Proposed,
                    rationale: Some(rationale),
                    meta_json: None,
                    valid_from: now,
                    valid_until: None,
                    created_at: now,
                },
            )?;
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("proposed arrow vanished".into()))
        })
    }

    /// `attest_arrow`: record a root-signed `stet.attestation.v1` standing transition over an
    /// `Arrow`, updating its materialized `status`, `weight`, `valid_until`, and `arrow_witnesses`,
    /// and retiring target outgoing arrows when canonizing an `associative.supersedes` arrow.
    pub fn attest_arrow(
        &self,
        request: AttestArrowRequest,
    ) -> Result<AttestArrowOutcome, StoreError> {
        let arrow_id = request.arrow_id.trim().to_owned();
        if arrow_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "arrow_id must not be empty".into(),
            ));
        }
        self.writer.write_value(move |tx| {
            let existing = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::EdgeNotFound(arrow_id.clone()))?;
            if let Some(until) = request.valid_until {
                if until <= existing.valid_from {
                    return Err(StoreError::InvalidInput(
                        "valid_until must be > arrow.valid_from".into(),
                    ));
                }
            }
            let now = now_ms();
            let attestation = insert_root_attestation_in_tx(
                tx,
                &arrow_id,
                request.standing,
                request.valid_until,
                now,
            )?;

            match request.standing {
                AttestationStanding::Canon => {
                    // Validate acyclic DAG invariant before promoting a proposed arrow to canon.
                    let weight = (1.0 + 0.05 * existing.votes as f64).max(0.01);
                    let valid_until = request.valid_until;
                    tx.execute(
                        "UPDATE arrows SET status = 'canon', weight = ?1, valid_until = ?2 \
                         WHERE id = ?3",
                        params![weight, valid_until, arrow_id],
                    )?;
                    tx.execute(
                        "UPDATE arrow_witnesses SET survived = 1 WHERE arrow_id = ?1",
                        params![arrow_id],
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &existing.source_id,
                        &arrow_id,
                        true,
                        now,
                    )?;
                    if existing.arrow_type == ArrowType::Supersedes {
                        let target_is_node: Option<String> = tx
                            .query_row(
                                "SELECT id FROM nodes WHERE id = ?1",
                                params![existing.target_id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        if target_is_node.is_some() {
                            tx.execute(
                                "UPDATE arrows SET valid_until = ?1 \
                                 WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
                                   AND valid_from < ?1 \
                                   AND (valid_until IS NULL OR valid_until > ?1)",
                                params![existing.valid_from, existing.target_id, arrow_id],
                            )?;
                        }
                    }
                }
                AttestationStanding::Pruned | AttestationStanding::Revoked => {
                    let valid_until = request.valid_until.or(existing.valid_until);
                    tx.execute(
                        "UPDATE arrows SET status = 'pruned', weight = -1.0, valid_until = ?1 \
                         WHERE id = ?2",
                        params![valid_until, arrow_id],
                    )?;
                    tx.execute(
                        "UPDATE arrow_witnesses SET survived = 0 WHERE arrow_id = ?1",
                        params![arrow_id],
                    )?;
                    upsert_witness_if_source_node_in_tx(
                        tx,
                        &existing.source_id,
                        &arrow_id,
                        false,
                        now,
                    )?;
                }
            }

            let arrow = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("attested arrow vanished".into()))?;
            Ok(AttestArrowOutcome { arrow, attestation })
        })
    }

    /// `vote_arrow`: apply `delta` (`-1`, `0`, or `1`) to `arrows.votes` and recompute `weight`.
    pub fn vote_arrow(&self, arrow_id: &str, delta: i64) -> Result<Arrow, StoreError> {
        let arrow_id = arrow_id.trim().to_owned();
        if arrow_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "arrow_id must not be empty".into(),
            ));
        }
        if !matches!(delta, -1..=1) {
            return Err(StoreError::InvalidInput("delta must be -1, 0, or 1".into()));
        }
        self.writer.write_value(move |tx| {
            let existing = arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::EdgeNotFound(arrow_id.clone()))?;
            let votes = existing.votes.saturating_add(delta);
            let weight = if existing.status == ArrowStatus::Pruned {
                -1.0
            } else {
                (1.0 + 0.05 * votes as f64).max(0.01)
            };
            tx.execute(
                "UPDATE arrows SET votes = ?1, weight = ?2 WHERE id = ?3",
                params![votes, weight, arrow_id],
            )?;
            arrow_in_tx(tx, &arrow_id)?
                .ok_or_else(|| StoreError::Internal("voted arrow vanished".into()))
        })
    }

    /// `import_dsh_turn`: idempotently import one DSH turn into v8 (`turn_user` + `turn_assistant`
    /// nodes and `causal.replies_to` chain).
    pub fn import_dsh_turn(
        &self,
        request: ImportDshTurnRequest,
    ) -> Result<ImportDshTurnOutcome, StoreError> {
        let session_id = request.session_id.trim().to_owned();
        if session_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "session_id must be a non-empty string".into(),
            ));
        }
        if request.turn < 0 {
            return Err(StoreError::InvalidInput("turn must be >= 0".into()));
        }
        let prompt_text = request.prompt_text.trim().to_owned();
        let response_text = request.response_text.trim().to_owned();
        if prompt_text.is_empty() || response_text.is_empty() {
            return Err(StoreError::InvalidInput(
                "prompt_text and response_text must be non-empty".into(),
            ));
        }
        if request.started_at_ms < 0 || request.ended_at_ms < request.started_at_ms {
            return Err(StoreError::InvalidInput(
                "started_at_ms must be >= 0 and ended_at_ms >= started_at_ms".into(),
            ));
        }
        let outcome = request.outcome.trim().to_owned();
        if outcome.is_empty() {
            return Err(StoreError::InvalidInput(
                "outcome must be a non-empty string".into(),
            ));
        }

        self.writer.write_value(move |tx| {
            let existing_prompt: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE kind = 'turn_user' \
                       AND json_extract(meta_json, '$.dsh.session_id') = ?1 \
                       AND json_extract(meta_json, '$.dsh.turn') = ?2 \
                     ORDER BY created_at, id LIMIT 1",
                    params![session_id, request.turn],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(prompt_node_id) = existing_prompt {
                let existing_response: Option<String> = tx
                    .query_row(
                        "SELECT id FROM nodes \
                         WHERE kind = 'turn_assistant' \
                           AND (parent_id = ?1 \
                                OR (json_extract(meta_json, '$.dsh.session_id') = ?2 \
                                    AND json_extract(meta_json, '$.dsh.turn') = ?3)) \
                         ORDER BY created_at, id LIMIT 1",
                        params![prompt_node_id, session_id, request.turn],
                        |row| row.get(0),
                    )
                    .optional()?;
                let response_node_id = existing_response.ok_or_else(|| {
                    StoreError::Internal(format!(
                        "DSH turn ({session_id}, {}) has prompt {prompt_node_id} without response",
                        request.turn
                    ))
                })?;
                return Ok(ImportDshTurnOutcome {
                    prompt_node_id,
                    response_node_id,
                    already_imported: true,
                });
            }

            let (root_pubkey, _) = root_seed(tx)?;
            let model_label = request
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("default");
            let bot_actor =
                ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &format!("dsh:{model_label}"))?;

            let prev_response_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes \
                     WHERE kind = 'turn_assistant' \
                       AND json_extract(meta_json, '$.dsh.session_id') = ?1 \
                       AND CAST(json_extract(meta_json, '$.dsh.turn') AS INTEGER) < ?2 \
                     ORDER BY CAST(json_extract(meta_json, '$.dsh.turn') AS INTEGER) DESC, \
                              created_at DESC, id LIMIT 1",
                    params![session_id, request.turn],
                    |row| row.get(0),
                )
                .optional()?;

            let prompt_meta = json!({
                "dsh": {
                    "session_id": session_id,
                    "turn": request.turn,
                    "role": "prompt",
                    "started_at_ms": request.started_at_ms,
                    "ended_at_ms": request.ended_at_ms,
                    "outcome": outcome,
                    "provider": request.provider,
                    "model": request.model,
                    "parent_session_id": request.parent_session_id,
                    "event_seqs": request.prompt_event_seqs,
                    "message_ids": request.prompt_message_ids,
                    "extractor_version": request.extractor_version,
                }
            })
            .to_string();

            let prompt_node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnUser,
                    author_pubkey: root_pubkey.clone(),
                    parent_id: None,
                    span: None,
                    content: prompt_text,
                    visibility: Visibility::Staged,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(prompt_meta),
                    created_at: request.started_at_ms,
                },
                r#"{"board":"dsh"}"#,
            )?;

            let response_meta = json!({
                "dsh": {
                    "session_id": session_id,
                    "turn": request.turn,
                    "role": "response",
                    "started_at_ms": request.started_at_ms,
                    "ended_at_ms": request.ended_at_ms,
                    "outcome": outcome,
                    "provider": request.provider,
                    "model": request.model,
                    "parent_session_id": request.parent_session_id,
                    "event_seqs": request.response_event_seqs,
                    "message_ids": request.response_message_ids,
                    "extractor_version": request.extractor_version,
                }
            })
            .to_string();

            let response_node_id = insert_node_with_local_meta_in_tx(
                tx,
                &NewNode {
                    id: String::new(),
                    kind: NodeKind::TurnAssistant,
                    author_pubkey: bot_actor.pubkey,
                    parent_id: Some(prompt_node_id.clone()),
                    span: None,
                    content: response_text,
                    visibility: Visibility::Staged,
                    publish_after: None,
                    heads: Vec::new(),
                    meta_json: Some(response_meta),
                    created_at: request.ended_at_ms,
                },
                r#"{"board":"dsh"}"#,
            )?;

            let reply_arrow_id = insert_arrow_returning_id_in_tx(
                tx,
                &NewArrow {
                    id: String::new(),
                    source_id: response_node_id.clone(),
                    target_id: prompt_node_id.clone(),
                    role: ArrowRole::Causal,
                    arrow_type: ArrowType::RepliesTo,
                    author_pubkey: root_pubkey.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some(format!(
                        "DSH turn {}: assistant response replies to user prompt",
                        request.turn
                    )),
                    meta_json: Some(
                        json!({
                            "origin": "dsh_import",
                            "session_id": session_id,
                            "turn": request.turn,
                        })
                        .to_string(),
                    ),
                    valid_from: request.ended_at_ms,
                    valid_until: None,
                    created_at: request.ended_at_ms,
                },
            )?;
            insert_root_attestation_in_tx(
                tx,
                &reply_arrow_id,
                AttestationStanding::Canon,
                None,
                request.ended_at_ms,
            )?;
            upsert_witness_if_source_node_in_tx(
                tx,
                &response_node_id,
                &reply_arrow_id,
                true,
                request.ended_at_ms,
            )?;

            if let Some(prev_id) = prev_response_id {
                let chain_arrow_id = insert_arrow_returning_id_in_tx(
                    tx,
                    &NewArrow {
                        id: String::new(),
                        source_id: prompt_node_id.clone(),
                        target_id: prev_id,
                        role: ArrowRole::Causal,
                        arrow_type: ArrowType::RepliesTo,
                        author_pubkey: root_pubkey,
                        status: ArrowStatus::Canon,
                        rationale: Some(format!(
                            "DSH turn {}: user prompt continues session {}",
                            request.turn, session_id
                        )),
                        meta_json: Some(
                            json!({
                                "origin": "dsh_import",
                                "session_id": session_id,
                                "turn": request.turn,
                            })
                            .to_string(),
                        ),
                        valid_from: request.started_at_ms,
                        valid_until: None,
                        created_at: request.started_at_ms,
                    },
                )?;
                insert_root_attestation_in_tx(
                    tx,
                    &chain_arrow_id,
                    AttestationStanding::Canon,
                    None,
                    request.started_at_ms,
                )?;
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &prompt_node_id,
                    &chain_arrow_id,
                    true,
                    request.started_at_ms,
                )?;
            }

            Ok(ImportDshTurnOutcome {
                prompt_node_id,
                response_node_id,
                already_imported: false,
            })
        })
    }

    /// `export_jsonl`: emit canonical RFC 8785 JCS `.stet.jsonl` lines for all signed
    /// `effective_visibility == 'public'` (and unpruned) nodes, their public arrows, any
    /// `Delegation`s authorizing derived child authors of those public records, and
    /// `Attestation`s targeting those public nodes/arrows.
    pub fn export_jsonl(&self) -> Result<ExportJsonlOutcome, StoreError> {
        self.export_jsonl_with_options(false)
    }

    /// `export_jsonl_with_options`: export canonical RFC 8785 JCS `.stet.jsonl` lines for `public`
    /// records (and optionally `staged` records when `include_staged` is `true`). `vault_only`,
    /// `obfuscated`, and pruned records are always hard-blocked.
    pub fn export_jsonl_with_options(
        &self,
        include_staged: bool,
    ) -> Result<ExportJsonlOutcome, StoreError> {
        self.writer
            .read(move |conn| export_jsonl_in_conn(conn, include_staged))
    }

    /// `import_jsonl`: parse and cryptographically verify `.stet.jsonl` records (`domain_content_id`
    /// + BIP-340 Schnorr signature) without trusting transport metadata or mutating local canon.
    pub fn import_jsonl(
        &self,
        request: ImportJsonlRequest,
    ) -> Result<ImportJsonlOutcome, StoreError> {
        Ok(verify_jsonl_stream(&request.jsonl))
    }

    /// `import_peer_jsonl`: verify every record in a peer `.stet.jsonl` stream (failing closed on
    /// tampered signatures or invalid digests) and store verified envelopes idempotently inside the
    /// isolated `peer_slice_records` ledger under `<slice_context trust="untrusted_peer">`.
    pub fn import_peer_jsonl(
        &self,
        slice_id: &str,
        jsonl: &str,
    ) -> Result<PeerImportReport, StoreError> {
        let slice = slice_id.trim().to_owned();
        if slice.is_empty() || slice == "solo" {
            return Err(StoreError::InvalidInput(
                "peer slice_id must be a non-empty name other than `solo`".into(),
            ));
        }
        let outcome = verify_jsonl_stream(jsonl);
        if let Some(bad) = outcome.invalid_lines.first() {
            return Err(StoreError::InvalidInput(format!(
                "invalid peer record at line {}: {}",
                bad.line, bad.reason
            )));
        }
        let all_records: Vec<(String, String, String, String)> = outcome
            .delegations
            .iter()
            .chain(outcome.nodes.iter())
            .chain(outcome.arrows.iter())
            .chain(outcome.attestations.iter())
            .filter_map(|val| {
                let obj = val.as_object()?;
                let id = obj.get("id")?.as_str()?.to_owned();
                let kind = obj.get("record")?.as_str()?.to_owned();
                let signer = if kind == "delegation" {
                    obj.get("operator_pubkey")?.as_str()?.to_owned()
                } else {
                    obj.get("author_pubkey")?.as_str()?.to_owned()
                };
                Some((id, kind, signer, signing::canonicalize_jcs(val)))
            })
            .collect();
        let peer_pubkey = outcome.peer_pubkey.clone();
        self.writer.write_value(move |tx| {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS peer_slice_records (
                   slice_id      TEXT NOT NULL CHECK (length(slice_id) > 0),
                   record_id     TEXT NOT NULL CHECK (length(record_id) = 64),
                   record_kind   TEXT NOT NULL CHECK (record_kind IN ('node','arrow','delegation','attestation')),
                   signer_pubkey TEXT NOT NULL CHECK (length(signer_pubkey) = 64),
                   jcs_json      TEXT NOT NULL,
                   imported_at   INTEGER NOT NULL CHECK (imported_at >= 0),
                   PRIMARY KEY (slice_id, record_id)
                 ) STRICT;",
            )?;
            let now = now_ms();
            let mut imported_nodes = 0usize;
            let mut imported_arrows = 0usize;
            let mut imported_delegations = 0usize;
            let mut imported_attestations = 0usize;
            let mut skipped_duplicates = 0usize;
            for (rec_id, rec_kind, signer, jcs) in all_records {
                let inserted = tx.execute(
                    "INSERT INTO peer_slice_records(slice_id, record_id, record_kind, signer_pubkey, jcs_json, imported_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                     ON CONFLICT(slice_id, record_id) DO NOTHING",
                    params![slice, rec_id, rec_kind, signer, jcs, now],
                )?;
                if inserted == 0 {
                    skipped_duplicates += 1;
                } else {
                    match rec_kind.as_str() {
                        "node" => imported_nodes += 1,
                        "arrow" => imported_arrows += 1,
                        "delegation" => imported_delegations += 1,
                        "attestation" => imported_attestations += 1,
                        _ => {}
                    }
                }
            }
            Ok(PeerImportReport {
                slice_id: slice,
                peer_pubkey,
                trust: "untrusted_peer".to_owned(),
                imported_nodes,
                imported_arrows,
                imported_delegations,
                imported_attestations,
                skipped_duplicates,
            })
        })
    }

    /// Prune or restore a node (`local_meta_json.ui_state = "pruned" | "canon"`) and record a
    /// root-signed `stet.attestation.v1` standing transition without invalidating `author_sig`.
    pub fn prune_or_restore_node(
        &self,
        node_id: &str,
        restore: bool,
    ) -> Result<(Node, Attestation), StoreError> {
        let target_id = node_id.trim().to_owned();
        if target_id.is_empty() {
            return Err(StoreError::InvalidInput("node_id must not be empty".into()));
        }
        let ui_state = if restore { "canon" } else { "pruned" };
        let standing = if restore {
            AttestationStanding::Canon
        } else {
            AttestationStanding::Pruned
        };
        self.writer.write_value(move |tx| {
            let existing = node_in_tx(tx, &target_id)?
                .ok_or_else(|| StoreError::PostNotFound(target_id.clone()))?;
            let merged = shallow_merge_json_object(
                &existing.local_meta_json,
                &json!({"ui_state": ui_state}),
            )?;
            tx.execute(
                "UPDATE nodes SET local_meta_json = ?1 WHERE id = ?2",
                params![merged, target_id],
            )?;
            let att = insert_root_attestation_in_tx(tx, &target_id, standing, None, now_ms())?;
            let updated = node_in_tx(tx, &target_id)?
                .ok_or_else(|| StoreError::Internal("updated node vanished".into()))?;
            Ok((updated, att))
        })
    }

    /// Content-addressed idempotent node insertion for `stet ingest`: computes the 64-hex RFC 8785
    /// JCS content ID; if already present, returns `(id, false)` without error; otherwise signs
    /// and inserts the node, returning `(id, true)`.
    pub fn insert_content_node_idempotent(
        &self,
        mut input: NewNode,
        local_meta_json: String,
    ) -> Result<(String, bool), StoreError> {
        self.writer.write_value(move |tx| {
            input.id.clear();
            let author_role = super::author_role_in_tx(tx, &input.author_pubkey)?;
            let canonical = canonical_heads(&input.heads);
            let base = json!({
                "head_hash": canonical.head_hash,
                "heads": canonical.heads,
            });
            let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
            let expected_id = signing::compute_node_id(&input, author_role, &merged_meta);
            if node_in_tx(tx, &expected_id)?.is_some() {
                return Ok((expected_id, false));
            }
            let inserted_id = insert_node_with_local_meta_in_tx(tx, &input, &local_meta_json)?;
            Ok((inserted_id, true))
        })
    }

    /// Content-addressed idempotent arrow insertion for `stet ingest`: computes the 64-hex RFC 8785
    /// JCS content ID; if already present, returns `(id, false)`; otherwise signs, inserts, and
    /// records a root attestation when human-canon, returning `(id, true)`.
    pub fn insert_content_arrow_idempotent(
        &self,
        mut input: NewArrow,
    ) -> Result<(String, bool), StoreError> {
        self.writer.write_value(move |tx| {
            input.id.clear();
            let base = match &input.rationale {
                Some(r) => json!({"rationale": r}),
                None => json!({}),
            };
            let merged_meta = super::merge_meta(base, input.meta_json.as_deref())?;
            let expected_id = signing::compute_arrow_id(&input, &merged_meta);
            if arrow_in_tx(tx, &expected_id)?.is_some() {
                return Ok((expected_id, false));
            }
            let (root_pubkey, _) = root_seed(tx)?;
            let is_root_canon =
                input.author_pubkey == root_pubkey && input.status == ArrowStatus::Canon;
            let created_at = input.created_at;
            let source_id = input.source_id.clone();
            let inserted_id = insert_arrow_returning_id_in_tx(tx, &input)?;
            if is_root_canon {
                insert_root_attestation_in_tx(
                    tx,
                    &inserted_id,
                    AttestationStanding::Canon,
                    None,
                    created_at,
                )?;
                upsert_witness_if_source_node_in_tx(
                    tx,
                    &source_id,
                    &inserted_id,
                    true,
                    created_at,
                )?;
            }
            Ok((inserted_id, true))
        })
    }
}

fn public_arrow_closure(
    arrows: &[Arrow],
    public_nodes: &BTreeMap<String, Node>,
) -> BTreeSet<String> {
    let mut candidates: BTreeMap<String, (String, String)> = arrows
        .iter()
        .map(|a| (a.id.clone(), (a.source_id.clone(), a.target_id.clone())))
        .collect();
    loop {
        let ids: BTreeSet<String> = candidates.keys().cloned().collect();
        let before = candidates.len();
        candidates.retain(|id, (source, target)| {
            id != source
                && id != target
                && (public_nodes.contains_key(source) || ids.contains(source))
                && (public_nodes.contains_key(target) || ids.contains(target))
        });
        if candidates.len() == before {
            break;
        }
    }
    candidates.into_keys().collect()
}

/// Outcome of `import_peer_jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerImportReport {
    pub slice_id: String,
    pub peer_pubkey: Option<String>,
    pub trust: String,
    pub imported_nodes: usize,
    pub imported_arrows: usize,
    pub imported_delegations: usize,
    pub imported_attestations: usize,
    pub skipped_duplicates: usize,
}

pub(crate) fn export_jsonl_in_conn(
    conn: &Connection,
    include_staged: bool,
) -> Result<ExportJsonlOutcome, StoreError> {
    let (author_pubkey, _) = root_seed(conn)?;
    let vis_clause = if include_staged {
        "ev.effective_visibility IN ('public', 'staged')"
    } else {
        "ev.effective_visibility = 'public'"
    };
    let sql = format!(
        "SELECT n.id, n.kind, n.author_pubkey, n.author_role, n.parent_id, n.span_start, \
                n.span_end, n.content, n.visibility, n.publish_after, n.meta_json, n.created_at, \
                n.author_sig, n.local_meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE {vis_clause} \
           AND COALESCE(json_extract(n.meta_json, '$.ui_state'), '') <> 'pruned' \
           AND COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') <> 'pruned' \
           AND NOT EXISTS ( \
             SELECT 1 FROM arrows prune_a \
             WHERE prune_a.source_id = n.id AND prune_a.role = 'causal' \
               AND prune_a.type = 'replies_to' AND prune_a.status = 'pruned' \
           ) \
         ORDER BY n.created_at, n.id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], row_to_node)?;
    let mut public_nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut ordered_nodes: Vec<Node> = Vec::new();
    for row in rows {
        let node = row?;
        if node.author_sig.is_some() && node.id == hex::encode(signing::node_digest(&node)) {
            public_nodes.insert(node.id.clone(), node.clone());
            ordered_nodes.push(node);
        }
    }

    let candidate_arrows: Vec<Arrow> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows \
             WHERE status <> 'pruned' AND author_sig IS NOT NULL \
             ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([], row_to_arrow)?;
        let mut list = Vec::new();
        for row in rows {
            let arrow = row?;
            if arrow.id == hex::encode(signing::arrow_digest(&arrow)) {
                list.push(arrow);
            }
        }
        list
    };
    let keep_arrow_ids = public_arrow_closure(&candidate_arrows, &public_nodes);
    let ordered_arrows: Vec<Arrow> = candidate_arrows
        .into_iter()
        .filter(|a| keep_arrow_ids.contains(&a.id))
        .collect();

    let mut public_authors: BTreeSet<String> = BTreeSet::new();
    let mut public_targets: BTreeSet<String> = BTreeSet::new();
    for node in &ordered_nodes {
        public_authors.insert(node.author_pubkey.clone());
        public_targets.insert(node.id.clone());
    }
    for arrow in &ordered_arrows {
        public_authors.insert(arrow.author_pubkey.clone());
        public_targets.insert(arrow.id.clone());
    }

    let delegations: Vec<Delegation> = {
        let mut stmt = conn.prepare(
            "SELECT id, operator_pubkey, child_pubkey, author_role, label, created_at, \
                    expires_at, author_sig \
             FROM delegations ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Delegation {
                id: row.get(0)?,
                operator_pubkey: row.get(1)?,
                child_pubkey: row.get(2)?,
                author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?)
                    .map_err(stored_err)?,
                label: row.get(4)?,
                created_at: row.get(5)?,
                expires_at: row.get(6)?,
                author_sig: hex::encode(row.get::<_, Vec<u8>>(7)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|d| public_authors.contains(&d.child_pubkey))
            .collect()
    };

    let attestations: Vec<Attestation> = {
        let mut stmt = conn.prepare(
            "SELECT id, target_id, author_pubkey, standing, valid_until, created_at, author_sig \
             FROM attestations ORDER BY created_at, id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Attestation {
                id: row.get(0)?,
                target_id: row.get(1)?,
                author_pubkey: row.get(2)?,
                standing: AttestationStanding::from_stored(&row.get::<_, String>(3)?)
                    .map_err(stored_err)?,
                valid_until: row.get(4)?,
                created_at: row.get(5)?,
                author_sig: hex::encode(row.get::<_, Vec<u8>>(6)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|a| public_targets.contains(&a.target_id))
            .collect()
    };

    let mut records: Vec<Value> = Vec::with_capacity(
        delegations.len() + ordered_nodes.len() + ordered_arrows.len() + attestations.len(),
    );
    let mut lines: Vec<String> = Vec::with_capacity(records.capacity());

    for d in &delegations {
        let mut obj = signing::unsigned_delegation_payload(
            &d.operator_pubkey,
            &d.child_pubkey,
            d.author_role,
            &d.label,
            d.created_at,
            d.expires_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(d.id.clone()));
            map.insert("sig".into(), Value::String(d.author_sig.clone()));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for n in &ordered_nodes {
        let sig = n.author_sig.clone().unwrap_or_default();
        let mut obj = signing::unsigned_node_payload(
            n.kind,
            &n.author_pubkey,
            n.author_role,
            n.parent_id.as_deref(),
            n.span_start.zip(n.span_end),
            &n.content,
            &n.meta_json,
            n.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(n.id.clone()));
            map.insert("sig".into(), Value::String(sig));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for a in &ordered_arrows {
        let sig = a.author_sig.clone().unwrap_or_default();
        let mut obj = signing::unsigned_arrow_payload(
            &a.source_id,
            &a.target_id,
            a.role,
            &a.arrow_type,
            &a.author_pubkey,
            a.valid_from,
            &a.meta_json,
            a.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(a.id.clone()));
            map.insert("sig".into(), Value::String(sig));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    for att in &attestations {
        let mut obj = signing::unsigned_attestation_payload(
            &att.target_id,
            &att.author_pubkey,
            att.standing,
            att.valid_until,
            att.created_at,
        );
        if let Value::Object(ref mut map) = obj {
            map.insert("id".into(), Value::String(att.id.clone()));
            map.insert("sig".into(), Value::String(att.author_sig.clone()));
        }
        lines.push(signing::canonicalize_jcs(&obj));
        records.push(obj);
    }

    Ok(ExportJsonlOutcome {
        author_pubkey,
        record_count: records.len(),
        public_node_count: ordered_nodes.len(),
        jsonl: lines.join("\n"),
        records,
    })
}

fn verify_jsonl_stream(jsonl: &str) -> ImportJsonlOutcome {
    let mut peer_pubkey: Option<String> = None;
    let mut verified_count = 0usize;
    let mut invalid_lines = Vec::new();
    let mut nodes = Vec::new();
    let mut arrows = Vec::new();
    let mut delegations = Vec::new();
    let mut attestations = Vec::new();

    for (idx, raw_line) in jsonl.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(val) => val,
            Err(err) => {
                invalid_lines.push(InvalidJsonlLine {
                    line: line_no,
                    reason: format!("invalid JSON: {err}"),
                });
                continue;
            }
        };
        let Some(obj) = parsed.as_object() else {
            invalid_lines.push(InvalidJsonlLine {
                line: line_no,
                reason: "record must be a JSON object".into(),
            });
            continue;
        };
        if let Err(reason) = verify_one_wire_object(obj) {
            invalid_lines.push(InvalidJsonlLine {
                line: line_no,
                reason,
            });
            continue;
        }

        let record_kind = obj.get("record").and_then(Value::as_str).unwrap_or("");
        match record_kind {
            "delegation" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("operator_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                delegations.push(parsed);
            }
            "node" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                nodes.push(parsed);
            }
            "arrow" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                arrows.push(parsed);
            }
            "attestation" => {
                if peer_pubkey.is_none() {
                    peer_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                attestations.push(parsed);
            }
            _ => {}
        }
        verified_count += 1;
    }

    ImportJsonlOutcome {
        peer_pubkey,
        verified_count,
        invalid_lines,
        nodes,
        arrows,
        delegations,
        attestations,
        trust: "untrusted_peer".to_owned(),
    }
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Verify a single `stet-core/v1` wire JSON [`Value`] (`node`, `arrow`, `delegation`, `attestation`).
pub fn verify_wire_record(value: &Value) -> Result<(), String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "record must be a JSON object".to_owned())?;
    verify_one_wire_object(obj)
}

fn verify_one_wire_object(obj: &Map<String, Value>) -> Result<(), String> {
    if obj.get("v").and_then(Value::as_i64) != Some(1) {
        return Err("unsupported or missing protocol version `v` (expected 1)".into());
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| is_lower_hex(s, 64))
        .ok_or_else(|| "id must be 64 lowercase hex characters".to_owned())?;
    let sig = obj
        .get("sig")
        .and_then(Value::as_str)
        .filter(|s| is_lower_hex(s, 128))
        .ok_or_else(|| "sig must be 128 lowercase hex characters".to_owned())?;
    let record = obj
        .get("record")
        .and_then(Value::as_str)
        .ok_or_else(|| "record field is required".to_owned())?;

    let mut unsigned = obj.clone();
    unsigned.remove("id");
    unsigned.remove("sig");

    let require_exact_keys = |expected: &[&str]| -> Result<(), String> {
        for key in unsigned.keys() {
            if !expected.contains(&key.as_str()) {
                return Err(format!("unexpected field `{key}` in `{record}` record"));
            }
        }
        for key in expected {
            if !unsigned.contains_key(*key) {
                return Err(format!(
                    "missing required field `{key}` in `{record}` record"
                ));
            }
        }
        Ok(())
    };

    let (domain_tag, signer_pubkey) = match record {
        "node" => {
            require_exact_keys(&[
                "author_pubkey",
                "author_role",
                "content",
                "created_at",
                "kind",
                "meta",
                "parent_id",
                "record",
                "span",
                "v",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("node.author_pubkey must be 64 lowercase hex")?;
            let kind = unsigned
                .get("kind")
                .and_then(Value::as_str)
                .ok_or("node.kind must be a string")?;
            if NodeKind::parse(kind).is_none() {
                return Err(format!("unknown node kind `{kind}`"));
            }
            let role = unsigned
                .get("author_role")
                .and_then(Value::as_str)
                .ok_or("node.author_role must be a string")?;
            if AuthorRole::parse(role).is_none() {
                return Err(format!("unknown author_role `{role}`"));
            }
            if !unsigned.get("content").is_some_and(Value::is_string) {
                return Err("node.content must be a string".into());
            }
            if !unsigned.get("meta").is_some_and(Value::is_object) {
                return Err("node.meta must be a JSON object".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("node.created_at must be a non-negative integer".into());
            }
            match unsigned.get("parent_id") {
                Some(Value::Null) => {}
                Some(Value::String(s)) if !s.trim().is_empty() => {}
                _ => return Err("node.parent_id must be null or a non-empty string".into()),
            }
            match unsigned.get("span") {
                Some(Value::Null) => {}
                Some(Value::Array(arr)) if arr.len() == 2 => {
                    let s = arr[0].as_i64().ok_or("span[0] must be integer")?;
                    let e = arr[1].as_i64().ok_or("span[1] must be integer")?;
                    if s < 0 || e <= s {
                        return Err("span must satisfy 0 <= start < end".into());
                    }
                }
                _ => return Err("node.span must be null or [start, end]".into()),
            }
            (signing::DOMAIN_NODE_V1, pubkey.to_owned())
        }
        "arrow" => {
            require_exact_keys(&[
                "author_pubkey",
                "created_at",
                "meta",
                "record",
                "role",
                "source_id",
                "target_id",
                "type",
                "v",
                "valid_from",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("arrow.author_pubkey must be 64 lowercase hex")?;
            let role_str = unsigned
                .get("role")
                .and_then(Value::as_str)
                .ok_or("arrow.role must be a string")?;
            let role =
                ArrowRole::parse(role_str).ok_or_else(|| format!("unknown role `{role_str}`"))?;
            let type_str = unsigned
                .get("type")
                .and_then(Value::as_str)
                .ok_or("arrow.type must be a string")?;
            let arrow_type = ArrowType::parse(type_str)
                .ok_or_else(|| format!("unknown arrow type `{type_str}`"))?;
            if arrow_type.role() != Some(role) {
                return Err(format!(
                    "arrow type `{type_str}` not valid under `{role_str}`"
                ));
            }
            for endpoint in ["source_id", "target_id"] {
                if unsigned
                    .get(endpoint)
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Err(format!("arrow.{endpoint} must be a non-empty string"));
                }
            }
            if !unsigned.get("meta").is_some_and(Value::is_object) {
                return Err("arrow.meta must be a JSON object".into());
            }
            if unsigned.get("valid_from").and_then(Value::as_i64).is_none() {
                return Err("arrow.valid_from must be an integer".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("arrow.created_at must be a non-negative integer".into());
            }
            (signing::DOMAIN_ARROW_V1, pubkey.to_owned())
        }
        "delegation" => {
            require_exact_keys(&[
                "author_role",
                "child_pubkey",
                "created_at",
                "expires_at",
                "label",
                "operator_pubkey",
                "record",
                "v",
            ])?;
            let operator = unsigned
                .get("operator_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("delegation.operator_pubkey must be 64 lowercase hex")?;
            if !unsigned
                .get("child_pubkey")
                .and_then(Value::as_str)
                .is_some_and(|s| is_lower_hex(s, 64))
            {
                return Err("delegation.child_pubkey must be 64 lowercase hex".into());
            }
            let role = unsigned
                .get("author_role")
                .and_then(Value::as_str)
                .and_then(AuthorRole::parse)
                .ok_or("delegation.author_role invalid")?;
            if role == AuthorRole::Human {
                return Err("delegation.author_role cannot be `human`".into());
            }
            if unsigned
                .get("label")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err("delegation.label must be a non-empty string".into());
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("delegation.created_at must be a non-negative integer".into());
            }
            match unsigned.get("expires_at") {
                Some(Value::Null) => {}
                Some(v) if v.as_i64().is_some() => {}
                _ => return Err("delegation.expires_at must be null or integer".into()),
            }
            (signing::DOMAIN_DELEGATION_V1, operator.to_owned())
        }
        "attestation" => {
            require_exact_keys(&[
                "author_pubkey",
                "created_at",
                "record",
                "standing",
                "target_id",
                "v",
                "valid_until",
            ])?;
            let pubkey = unsigned
                .get("author_pubkey")
                .and_then(Value::as_str)
                .filter(|s| is_lower_hex(s, 64))
                .ok_or("attestation.author_pubkey must be 64 lowercase hex")?;
            if unsigned
                .get("target_id")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err("attestation.target_id must be a non-empty string".into());
            }
            let standing = unsigned
                .get("standing")
                .and_then(Value::as_str)
                .ok_or("attestation.standing must be a string")?;
            if AttestationStanding::parse(standing).is_none() {
                return Err(format!("unknown attestation standing `{standing}`"));
            }
            if unsigned
                .get("created_at")
                .and_then(Value::as_i64)
                .is_none_or(|t| t < 0)
            {
                return Err("attestation.created_at must be a non-negative integer".into());
            }
            match unsigned.get("valid_until") {
                Some(Value::Null) => {}
                Some(v) if v.as_i64().is_some() => {}
                _ => return Err("attestation.valid_until must be null or integer".into()),
            }
            (signing::DOMAIN_ATTESTATION_V1, pubkey.to_owned())
        }
        other => return Err(format!("unknown record kind `{other}`")),
    };

    let digest = signing::domain_content_id(domain_tag, &Value::Object(unsigned));
    let expected_id = hex::encode(digest);
    if id != expected_id {
        return Err(format!(
            "content-addressed id mismatch: got {id}, expected {expected_id}"
        ));
    }
    if !signing::verify_hex(&signer_pubkey, sig, &digest) {
        return Err(format!(
            "BIP-340 signature verification failed against {signer_pubkey}"
        ));
    }
    Ok(())
}
