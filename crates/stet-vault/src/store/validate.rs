//! Store-level validation of canonical L0 pulse payloads and L2 DiffSnapshot rows.

use serde_json::{Map, Value};

use super::error::StoreError;
use super::model::NewBurst;

/// The only pulse batch schema the store accepts.
pub const PULSE_BATCH_SCHEMA: &str = "stet.pulse.batch.v1";
/// The only DiffSnapshot schema the store accepts.
pub const BURST_SNAPSHOT_SCHEMA: &str = "stet.burst.v1";

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

const EVENT_KINDS: [&str; 11] = [
    "keydown",
    "keyup",
    "beforeinput",
    "selectionchange",
    "paste",
    "cut",
    "undo",
    "redo",
    "compositionstart",
    "compositionupdate",
    "compositionend",
];

const BATCH_ADAPTERS: [&str; 4] = ["codemirror6", "textarea", "dsh-slot", "tauri-webview"];
const BATCH_CLOSE_REASONS: [&str; 5] = ["threshold", "interval", "blur", "manual", "detach"];
const CLOCK_SOURCES: [&str; 2] = ["event_timeStamp", "performance_fallback"];

fn invalid(message: impl Into<String>) -> StoreError {
    StoreError::InvalidPulse(message.into())
}

fn event_object<'a>(value: &'a Value, context: &str) -> Result<&'a Map<String, Value>, StoreError> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("{context} must be a JSON object")))
}

fn required_str<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<&'a str, StoreError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{context}: {key} must be a string")))
}

fn required_int(object: &Map<String, Value>, key: &str, context: &str) -> Result<i64, StoreError> {
    object
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid(format!("{context}: {key} must be an integer")))
}

fn required_safe_timestamp(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<i64, StoreError> {
    let value = required_int(object, key, context)?;
    if !(0..=MAX_SAFE_INTEGER).contains(&value) {
        return Err(invalid(format!(
            "{context}: {key} must be a non-negative safe integer"
        )));
    }
    Ok(value)
}

/// The columns the store derives from a validated L0 payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedPulseBatch {
    pub session_id: String,
    pub batch_seq: i64,
    /// `seq` of the first event in this batch, if it has any events.
    pub first_event_seq: Option<i64>,
}

/// Validate a canonical `stet.pulse.batch.v1` payload against its target post.
///
/// Checks the batch schema/enum values, `doc_id == post_id`, `session_id` consistency between the
/// batch and every event, strictly increasing event `seq` (gaps are legal because dropped ranges
/// expose them), non-negative safe timestamps, and the payload `clock_source` enum. Session and
/// batch ordering against existing rows is checked separately inside the write transaction.
pub(crate) fn parse_pulse_batch(
    post_id: &str,
    payload: &str,
) -> Result<ParsedPulseBatch, StoreError> {
    let value: Value = serde_json::from_str(payload)
        .map_err(|err| invalid(format!("payload is not valid JSON: {err}")))?;
    let batch = event_object(&value, "batch")?;

    let schema = required_str(batch, "schema", "batch")?;
    if schema != PULSE_BATCH_SCHEMA {
        return Err(invalid(format!(
            "batch.schema must be {PULSE_BATCH_SCHEMA:?}, got {schema:?}"
        )));
    }

    let doc_id = required_str(batch, "doc_id", "batch")?;
    if doc_id != post_id {
        return Err(invalid(format!(
            "batch.doc_id {doc_id:?} does not match post_id {post_id:?}"
        )));
    }

    let session_id = required_str(batch, "session_id", "batch")?;
    if session_id.is_empty() {
        return Err(invalid("batch.session_id must be non-empty"));
    }

    let batch_seq = required_int(batch, "batch_seq", "batch")?;
    if batch_seq < 1 {
        return Err(invalid("batch.batch_seq must be >= 1"));
    }

    let adapter = required_str(batch, "adapter", "batch")?;
    if !BATCH_ADAPTERS.contains(&adapter) {
        return Err(invalid(format!(
            "batch.adapter has unknown value {adapter:?}"
        )));
    }

    required_safe_timestamp(batch, "flushed_at_hw_us", "batch")?;

    let close_reason = required_str(batch, "close_reason", "batch")?;
    if !BATCH_CLOSE_REASONS.contains(&close_reason) {
        return Err(invalid(format!(
            "batch.close_reason has unknown value {close_reason:?}"
        )));
    }

    let events = batch
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("batch.events must be an array"))?;

    let mut previous_seq = 0_i64;
    let mut first_event_seq: Option<i64> = None;
    for (index, event) in events.iter().enumerate() {
        let context = format!("batch.events[{index}]");
        let event = event_object(event, &context)?;

        let event_session = required_str(event, "session_id", &context)?;
        if event_session != session_id {
            return Err(invalid(format!(
                "{context}.session_id does not match the batch session_id"
            )));
        }
        let event_doc = required_str(event, "doc_id", &context)?;
        if event_doc != post_id {
            return Err(invalid(format!(
                "{context}.doc_id {event_doc:?} does not match post_id {post_id:?}"
            )));
        }

        let seq = required_int(event, "seq", &context)?;
        if seq < 1 || seq <= previous_seq {
            return Err(invalid(format!(
                "{context}.seq must be >= 1 and strictly increasing (previous {previous_seq}, got {seq})"
            )));
        }
        previous_seq = seq;
        if first_event_seq.is_none() {
            first_event_seq = Some(seq);
        }

        required_safe_timestamp(event, "hw_ts_us", &context)?;

        match event.get("node_id") {
            Some(Value::Null) => {}
            Some(Value::String(_)) => {}
            _ => {
                return Err(invalid(format!(
                    "{context}.node_id must be a string or null"
                )))
            }
        }

        let kind = required_str(event, "kind", &context)?;
        if !EVENT_KINDS.contains(&kind) {
            return Err(invalid(format!(
                "{context}.kind has unknown value {kind:?}"
            )));
        }

        let payload = event
            .get("payload")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid(format!("{context}.payload must be a JSON object")))?;
        let clock_source = required_str(payload, "clock_source", &format!("{context}.payload"))?;
        if !CLOCK_SOURCES.contains(&clock_source) {
            return Err(invalid(format!(
                "{context}.payload.clock_source has unknown value {clock_source:?}"
            )));
        }
    }

    let dropped = batch
        .get("dropped")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("batch.dropped must be an array"))?;
    for (index, range) in dropped.iter().enumerate() {
        let context = format!("batch.dropped[{index}]");
        let range = event_object(range, &context)?;
        let from_seq = required_int(range, "from_seq", &context)?;
        let to_seq = required_int(range, "to_seq", &context)?;
        let count = required_int(range, "count", &context)?;
        if from_seq < 1 || to_seq < from_seq {
            return Err(invalid(format!(
                "{context} has an invalid from_seq/to_seq range"
            )));
        }
        let expected_count = to_seq
            .checked_sub(from_seq)
            .and_then(|span| span.checked_add(1))
            .ok_or_else(|| invalid(format!("{context} range overflows")))?;
        if count != expected_count {
            return Err(invalid(format!(
                "{context}.count {count} does not match the inclusive range {from_seq}..={to_seq}"
            )));
        }
    }

    Ok(ParsedPulseBatch {
        session_id: session_id.to_string(),
        batch_seq,
        first_event_seq,
    })
}

/// Validate a `NewBurst` against its DiffSnapshot JSON, inject the store-assigned `burst_id`, and
/// return the canonical JSON text to persist.
///
/// The redundant columns (`post_id`, `node_id`, `tx_first`, `tx_last`, `t_start_hw_us`,
/// `t_end_hw_us`, `close_reason`, `high_friction`) must agree in field and value with the JSON.
/// The behavioral metric fields are owned by `stet-vault::burst` and are not interpreted here.
pub(crate) fn validate_burst_snapshot(
    burst: &NewBurst,
    burst_id: i64,
) -> Result<String, StoreError> {
    let mut value: Value = serde_json::from_str(&burst.snapshot_json).map_err(|err| {
        StoreError::InvalidInput(format!("burst snapshot_json is not valid JSON: {err}"))
    })?;
    let object = value.as_object_mut().ok_or_else(|| {
        StoreError::InvalidInput("burst snapshot_json must be a JSON object".into())
    })?;

    match object.get("schema").and_then(Value::as_str) {
        Some(schema) if schema == BURST_SNAPSHOT_SCHEMA => {}
        Some(schema) => {
            return Err(StoreError::InvalidInput(format!(
                "burst snapshot schema must be {BURST_SNAPSHOT_SCHEMA:?}, got {schema:?}"
            )))
        }
        None => {
            return Err(StoreError::InvalidInput(
                "burst snapshot_json is missing schema".into(),
            ))
        }
    }

    fn expect_str(
        object: &Map<String, Value>,
        key: &str,
        expected: &str,
    ) -> Result<(), StoreError> {
        if object.get(key).and_then(Value::as_str) == Some(expected) {
            Ok(())
        } else {
            Err(StoreError::BurstSnapshotMismatch {
                column: key.to_string(),
            })
        }
    }
    fn expect_int(object: &Map<String, Value>, key: &str, expected: i64) -> Result<(), StoreError> {
        if object.get(key).and_then(Value::as_i64) == Some(expected) {
            Ok(())
        } else {
            Err(StoreError::BurstSnapshotMismatch {
                column: key.to_string(),
            })
        }
    }

    expect_str(object, "post_id", &burst.post_id)?;
    expect_str(object, "node_id", &burst.node_id)?;
    expect_int(object, "tx_first", burst.tx_first)?;
    expect_int(object, "tx_last", burst.tx_last)?;
    expect_int(object, "t_start_hw_us", burst.t_start_hw_us)?;
    expect_int(object, "t_end_hw_us", burst.t_end_hw_us)?;
    expect_str(object, "close_reason", burst.close_reason.as_str())?;
    match object.get("high_friction").and_then(Value::as_bool) {
        Some(flag) if flag == burst.high_friction => {}
        _ => {
            return Err(StoreError::BurstSnapshotMismatch {
                column: "high_friction".into(),
            })
        }
    }

    // The pure analyzer returns every DiffSnapshot field except burst_id; the store injects it.
    object.insert("burst_id".into(), Value::from(burst_id));
    serde_json::to_string(&value)
        .map_err(|err| StoreError::Internal(format!("serializing burst snapshot failed: {err}")))
}
