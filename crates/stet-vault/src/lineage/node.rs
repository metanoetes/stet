//! Semantic lineage records and the model-response contract for high-friction bursts.
//!
//! L2 computes deterministic friction. The lineage worker may ask a fast/local model to classify a
//! burst as one of the five lineage kinds below. The model never writes prose: it only produces one
//! validated classification record tied to an existing post/node/burst/tx. The runner that decides
//! whether to call a model and whether a card may be shown is a separate WP4 module.

use serde::{Deserialize, Serialize};

/// The five semantic lineage classifications from `docs/ACTIVE_MODE.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageKind {
    /// The voice moved noticeably away from the current profile.
    ToneShift,
    /// A branch was abandoned but its after-state can still be recovered.
    AbandonedBranch,
    /// The author rejected an AI proposal.
    AiRejection,
    /// A deliberate structural cut.
    StructuralCut,
    /// A refinement of the same text.
    Refinement,
}

impl LineageKind {
    /// The locked database value.
    pub const fn as_str(self) -> &'static str {
        match self {
            LineageKind::ToneShift => "tone_shift",
            LineageKind::AbandonedBranch => "abandoned_branch",
            LineageKind::AiRejection => "ai_rejection",
            LineageKind::StructuralCut => "structural_cut",
            LineageKind::Refinement => "refinement",
        }
    }

    /// Parse a model or database value; unknown kinds fail closed.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tone_shift" => Some(LineageKind::ToneShift),
            "abandoned_branch" => Some(LineageKind::AbandonedBranch),
            "ai_rejection" => Some(LineageKind::AiRejection),
            "structural_cut" => Some(LineageKind::StructuralCut),
            "refinement" => Some(LineageKind::Refinement),
            _ => None,
        }
    }
}

/// A stored immutable semantic lineage node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageNode {
    /// Stable lineage id (evidence id references use this).
    pub lineage_id: String,
    /// Post the burst belonged to.
    pub post_id: String,
    /// The persistent node anchor the burst addressed.
    pub node_id: String,
    /// The L2 burst that triggered this classification.
    pub burst_id: i64,
    /// Post change transaction that was current when the classification was recorded.
    pub tx_id: i64,
    /// One of the five semantic kinds.
    pub kind: LineageKind,
    /// Text of the node before the classified burst, where known.
    pub before_text: String,
    /// Text of the node after the classified burst.
    pub after_text: String,
    /// One-line classification note shown in evidence citations.
    pub summary: String,
    /// Arbitrary valid JSON detail for the evidence slice.
    pub detail_json: String,
    /// Host record time in Unix milliseconds.
    pub created_at: i64,
}

/// Input to store one semantic lineage node. The store supplies validation and never calls a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewLineageNode {
    /// Stable lineage id.
    pub lineage_id: String,
    /// Post the burst belonged to.
    pub post_id: String,
    /// Persistent node anchor.
    pub node_id: String,
    /// Existing L2 burst id.
    pub burst_id: i64,
    /// Existing post change transaction.
    pub tx_id: i64,
    /// Model classification, already parsed into the closed enum.
    pub kind: LineageKind,
    /// Previous node text.
    pub before_text: String,
    /// Resulting node text.
    pub after_text: String,
    /// One-line classification note.
    pub summary: String,
    /// Valid JSON detail.
    pub detail_json: String,
    /// Record time.
    pub created_at: i64,
}

/// A scripted-model classification result. `None` means the worker declined (no lineage row).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageJudgement {
    /// Classification kind.
    pub kind: LineageKind,
    /// One-line reason for the classification.
    pub summary: String,
    /// Arbitrary valid JSON evidence about the burst.
    #[serde(default = "empty_object")]
    pub detail_json: String,
}

fn empty_object() -> String {
    "{}".to_string()
}

/// Error from parsing/validating a model reply.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LineageReplyError {
    /// The reply was not a single JSON object.
    #[error("lineage reply must be a JSON object: {0}")]
    InvalidJson(String),
    /// The action field was missing or not one of the allowed values.
    #[error("lineage reply action must be 'lineage' or 'NO_OP'")]
    InvalidAction,
    /// A lineage reply omitted or wrote an unknown kind.
    #[error("lineage kind is missing or unknown")]
    InvalidKind,
    /// A lineage reply omitted its summary.
    #[error("lineage summary must be non-empty")]
    EmptySummary,
    /// A lineage reply had non-string or invalid JSON detail.
    #[error("lineage detail must be a JSON string or object: {0}")]
    InvalidDetail(String),
    /// A NO_OP reply had no reason.
    #[error("NO_OP lineage reply must include a non-empty reason")]
    EmptyReason,
    /// A lineage reply carried extra unknown fields.
    #[error("lineage reply has unknown fields: {0}")]
    UnknownField(String),
}

/// Parse one scripted/model lineage reply.
///
/// The accepted wire shapes are deliberately narrow:
///
/// ```json
/// {"action":"lineage","kind":"refinement","summary":"Tightened the same thought.",
///  "detail":"{\"before_words\":4}"}
/// ```
/// and
/// ```json
/// {"action":"NO_OP","reason":"The burst has too little context."}
/// ```
/// A `NO_OP` returns `Ok(None)` and must never create a lineage row.
pub fn parse_lineage_reply(raw: &str) -> Result<Option<LineageJudgement>, LineageReplyError> {
    let value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|error| LineageReplyError::InvalidJson(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| LineageReplyError::InvalidJson("reply was not an object".into()))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "action" | "kind" | "summary" | "detail" | "reason"
        ) {
            return Err(LineageReplyError::UnknownField(key.clone()));
        }
    }
    match object.get("action").and_then(serde_json::Value::as_str) {
        Some("NO_OP") => {
            let reason = object
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if reason.is_empty() {
                return Err(LineageReplyError::EmptyReason);
            }
            if object.contains_key("kind")
                || object.contains_key("summary")
                || object.contains_key("detail")
            {
                return Err(LineageReplyError::InvalidAction);
            }
            Ok(None)
        }
        Some("lineage") => {
            let kind = object
                .get("kind")
                .and_then(serde_json::Value::as_str)
                .and_then(LineageKind::parse)
                .ok_or(LineageReplyError::InvalidKind)?;
            let summary = object
                .get("summary")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if summary.is_empty() {
                return Err(LineageReplyError::EmptySummary);
            }
            if object.contains_key("reason") {
                return Err(LineageReplyError::InvalidAction);
            }
            let detail_json = match object.get("detail") {
                None => "{}".to_string(),
                Some(serde_json::Value::String(text)) => {
                    let parsed: serde_json::Value = serde_json::from_str(text)
                        .map_err(|error| LineageReplyError::InvalidDetail(error.to_string()))?;
                    if !parsed.is_object() {
                        return Err(LineageReplyError::InvalidDetail(
                            "detail JSON string must contain an object".into(),
                        ));
                    }
                    text.clone()
                }
                Some(value) if value.is_object() => value.to_string(),
                Some(_) => {
                    return Err(LineageReplyError::InvalidDetail(
                        "detail must be a JSON string or object".into(),
                    ))
                }
            };
            Ok(Some(LineageJudgement {
                kind,
                summary: summary.to_string(),
                detail_json,
            }))
        }
        _ => Err(LineageReplyError::InvalidAction),
    }
}

/// A classifier boundary: callers supply a local/fast transport, tests supply a scripted one.
/// Implementations receive only the bounded evidence request; they cannot write a post body.
pub trait LineageModel {
    /// Return a validated classification or a transport error.
    fn classify(&mut self, request: &LineageRequest) -> Result<Option<LineageJudgement>, String>;
}

/// Bounded evidence passed to a lineage model for one high-friction burst.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageRequest {
    /// Post id.
    pub post_id: String,
    /// Persistent node anchor.
    pub node_id: String,
    /// Burst id.
    pub burst_id: i64,
    /// Current transaction id captured with the burst.
    pub tx_id: i64,
    /// Node text before the burst.
    pub before_text: String,
    /// Node text after the burst.
    pub after_text: String,
    /// Stored `stet.burst.v1` snapshot JSON (already redacted by the caller).
    pub burst_json: String,
}

/// Apply a model reply to a new lineage row for a request. This is the write boundary: the parsed
/// classification must reference the same node/burst/tx and never modifies text.
pub fn lineage_node_from_reply(
    request: &LineageRequest,
    reply: Option<LineageJudgement>,
    lineage_id: impl Into<String>,
    created_at: i64,
) -> Option<NewLineageNode> {
    let judgement = reply?;
    Some(NewLineageNode {
        lineage_id: lineage_id.into(),
        post_id: request.post_id.clone(),
        node_id: request.node_id.clone(),
        burst_id: request.burst_id,
        tx_id: request.tx_id,
        kind: judgement.kind,
        before_text: request.before_text.clone(),
        after_text: request.after_text.clone(),
        summary: judgement.summary,
        detail_json: judgement.detail_json,
        created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_values_round_trip() {
        for kind in [
            LineageKind::ToneShift,
            LineageKind::AbandonedBranch,
            LineageKind::AiRejection,
            LineageKind::StructuralCut,
            LineageKind::Refinement,
        ] {
            assert_eq!(LineageKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(LineageKind::parse("fluff"), None);
    }

    #[test]
    fn parses_valid_lineage_and_no_op_replies() {
        let reply = parse_lineage_reply(
            r#"{"action":"lineage","kind":"refinement","summary":"Tightened the same thought.","detail":"{\"before_words\":4}"}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(reply.kind, LineageKind::Refinement);
        assert_eq!(reply.summary, "Tightened the same thought.");
        assert_eq!(reply.detail_json, "{\"before_words\":4}");

        let no_op =
            parse_lineage_reply(r#"{"action":"NO_OP","reason":"Too little context."}"#).unwrap();
        assert!(no_op.is_none());
    }

    #[test]
    fn invalid_model_replies_fail_closed() {
        for raw in [
            "not json",
            r#"[]"#,
            r#"{"action":"CARD"}"#,
            r#"{"action":"lineage","kind":"fluff","summary":"x"}"#,
            r#"{"action":"lineage","kind":"refinement","summary":" "}"#,
            r#"{"action":"lineage","kind":"refinement","summary":"x","detail":"nope"}"#,
            r#"{"action":"NO_OP"}"#,
            r#"{"action":"NO_OP","reason":"x","kind":"refinement"}"#,
            r#"{"action":"lineage","kind":"refinement","summary":"x","extra":true}"#,
        ] {
            assert!(parse_lineage_reply(raw).is_err(), "should reject {raw}");
        }
    }

    #[test]
    fn reply_conversion_creates_immutable_evidence_not_body_text() {
        let request = LineageRequest {
            post_id: "p_1".into(),
            node_id: "n_1".into(),
            burst_id: 9,
            tx_id: 4,
            before_text: "old".into(),
            after_text: "new".into(),
            burst_json: "{}".into(),
        };
        let reply = Some(LineageJudgement {
            kind: LineageKind::Refinement,
            summary: "Tightened".into(),
            detail_json: "{}".into(),
        });
        let row = lineage_node_from_reply(&request, reply, "l_1", 100).unwrap();
        assert_eq!(row.post_id, "p_1");
        assert_eq!(row.before_text, "old");
        assert_eq!(row.after_text, "new");
        assert_eq!(row.kind, LineageKind::Refinement);
        assert!(lineage_node_from_reply(&request, None, "l_2", 100).is_none());
    }
}
