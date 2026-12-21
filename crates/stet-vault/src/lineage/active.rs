//! Active Mode model reply parsing/validation and the deterministic runner guardrails.
//!
//! `docs/ACTIVE_MODE.md` §5 is the binding wire format. A reply is either one `NO_OP` object or one
//! `CARD` object. Only a human Accept/Modify can turn a validated card into prose; this module never
//! writes a post body.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{LineageNode, RecipeContext};

/// Whether a card is a comment (no text to apply) or an inline diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardKind {
    /// A margin comment only.
    Comment,
    /// A proposed inline edit; `diff` is mandatory.
    InlineEdit,
}

impl CardKind {
    /// Wire value.
    pub const fn as_str(self) -> &'static str {
        match self {
            CardKind::Comment => "comment",
            CardKind::InlineEdit => "inline_edit",
        }
    }

    /// Parse the closed kind values.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "comment" => Some(CardKind::Comment),
            "inline_edit" => Some(CardKind::InlineEdit),
            _ => None,
        }
    }
}

/// Exact inline diff proposed by a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardDiff {
    /// Must be byte-for-byte the current target node text at validation time.
    pub from: String,
    /// Proposed node text; unchanged text and blank lines are rejected.
    pub to: String,
}

/// One validated active-mode card shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardDraft {
    /// Comment or inline edit.
    pub kind: CardKind,
    /// The single selected node from arbitration.
    pub target_node_id: String,
    /// Card body (at most two sentences).
    pub body: String,
    /// Present only for inline edits.
    pub diff: Option<CardDiff>,
    /// One-line reason.
    pub rationale: String,
    /// Existing lineage ids on this post.
    pub lineage_ids: Vec<String>,
    /// Existing burst ids on this post.
    pub burst_ids: Vec<i64>,
}

/// Parsed model reply from the §5 output contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveReply {
    /// Cheap/declined outcome; no card may be shown.
    NoOp { reason: String },
    /// A syntactically valid card. Context validation still runs before persistence.
    Card(CardDraft),
}

/// Fail-closed validation error for the Active Mode reply boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ActiveReplyError(pub String);

impl ActiveReplyError {
    fn new(message: impl Into<String>) -> Self {
        ActiveReplyError(message.into())
    }
}

fn string_field<'a>(
    object: &'a serde_json::Map<String, Value>,
    key: &str,
) -> Result<&'a str, ActiveReplyError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ActiveReplyError::new(format!("card.{key} must be a string")))
}

fn object<'a>(
    value: &'a Value,
    context: &str,
) -> Result<&'a serde_json::Map<String, Value>, ActiveReplyError> {
    value
        .as_object()
        .ok_or_else(|| ActiveReplyError::new(format!("{context} must be a JSON object")))
}

fn reject_unknown(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), ActiveReplyError> {
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(ActiveReplyError::new(format!(
            "{context} has unknown field {key}"
        )));
    }
    Ok(())
}

fn non_empty(value: &str, name: &str) -> Result<(), ActiveReplyError> {
    if value.trim().is_empty() {
        Err(ActiveReplyError::new(format!("{name} must be non-empty")))
    } else {
        Ok(())
    }
}

/// Count sentence-like units for the "body at most two sentences" validator.
fn sentence_count(text: &str) -> usize {
    let mut count = 0usize;
    let mut has_content = false;
    let mut previous_was_punctuation = false;
    for character in text.chars() {
        if matches!(character, '.' | '!' | '?') {
            if has_content && !previous_was_punctuation {
                count += 1;
            }
            has_content = false;
            previous_was_punctuation = true;
        } else if !character.is_whitespace() {
            has_content = true;
            previous_was_punctuation = false;
        }
    }
    if has_content {
        count += 1;
    }
    count
}

fn reject_blank_line(text: &str) -> Result<(), ActiveReplyError> {
    let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalised.lines().any(|line| line.trim().is_empty()) {
        Err(ActiveReplyError::new(
            "card.diff.to must not contain a blank line",
        ))
    } else {
        Ok(())
    }
}

fn parse_string_array(value: Option<&Value>, field: &str) -> Result<Vec<String>, ActiveReplyError> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or_else(|| {
                    ActiveReplyError::new(format!("card.evidence.{field} entries must be strings"))
                })?;
                if text.is_empty() {
                    return Err(ActiveReplyError::new(format!(
                        "card.evidence.{field} must not contain empty ids"
                    )));
                }
                out.push(text.to_string());
            }
            Ok(out)
        }
        Some(_) => Err(ActiveReplyError::new(format!(
            "card.evidence.{field} must be an array"
        ))),
    }
}

fn parse_burst_array(value: Option<&Value>) -> Result<Vec<i64>, ActiveReplyError> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let id = item.as_i64().ok_or_else(|| {
                    ActiveReplyError::new("card.evidence.burst_ids entries must be integers")
                })?;
                out.push(id);
            }
            Ok(out)
        }
        Some(_) => Err(ActiveReplyError::new(
            "card.evidence.burst_ids must be an array",
        )),
    }
}

/// Parse one §5 Active Mode reply without context. This rejects structural/format violations; call
/// [`validate_active_card`] before showing or storing any parsed card.
pub fn parse_active_reply(raw: &str) -> Result<ActiveReply, ActiveReplyError> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|error| ActiveReplyError::new(format!("reply is not JSON: {error}")))?;
    let outer = object(&value, "reply")?;
    match outer.get("action").and_then(Value::as_str) {
        Some("NO_OP") => {
            reject_unknown(outer, &["action", "reason"], "reply")?;
            let reason = outer
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            non_empty(reason, "NO_OP.reason")?;
            Ok(ActiveReply::NoOp {
                reason: reason.to_string(),
            })
        }
        Some("CARD") => {
            reject_unknown(outer, &["action", "card"], "reply")?;
            let card_value = outer
                .get("card")
                .ok_or_else(|| ActiveReplyError::new("CARD reply requires card"))?;
            let card = object(card_value, "card")?;
            reject_unknown(
                card,
                &[
                    "kind",
                    "target_node_id",
                    "body",
                    "diff",
                    "rationale",
                    "evidence",
                ],
                "card",
            )?;
            let kind_text = string_field(card, "kind")?;
            let kind = CardKind::parse(kind_text)
                .ok_or_else(|| ActiveReplyError::new("card.kind must be comment or inline_edit"))?;
            let target_node_id = string_field(card, "target_node_id")?.to_string();
            non_empty(&target_node_id, "card.target_node_id")?;
            let body = string_field(card, "body")?.trim().to_string();
            non_empty(&body, "card.body")?;
            if sentence_count(&body) > 2 {
                return Err(ActiveReplyError::new(
                    "card.body must contain at most two sentences",
                ));
            }
            let rationale = string_field(card, "rationale")?.trim().to_string();
            non_empty(&rationale, "card.rationale")?;

            let diff = match (kind, card.get("diff")) {
                (CardKind::Comment, None) => None,
                (CardKind::Comment, Some(_)) => {
                    return Err(ActiveReplyError::new("comment cards carry no diff"))
                }
                (CardKind::InlineEdit, None) => {
                    return Err(ActiveReplyError::new("inline_edit cards require card.diff"))
                }
                (CardKind::InlineEdit, Some(value)) => {
                    let diff_object = object(value, "card.diff")?;
                    reject_unknown(diff_object, &["from", "to"], "card.diff")?;
                    let from = string_field(diff_object, "from")?.to_string();
                    let to = string_field(diff_object, "to")?.to_string();
                    if from == to {
                        return Err(ActiveReplyError::new(
                            "card.diff.to must differ from card.diff.from",
                        ));
                    }
                    reject_blank_line(&to)?;
                    Some(CardDiff { from, to })
                }
            };

            let evidence_value = card
                .get("evidence")
                .ok_or_else(|| ActiveReplyError::new("card.evidence is required"))?;
            let evidence = object(evidence_value, "card.evidence")?;
            reject_unknown(evidence, &["lineage_ids", "burst_ids"], "card.evidence")?;
            let lineage_ids = parse_string_array(evidence.get("lineage_ids"), "lineage_ids")?;
            let burst_ids = parse_burst_array(evidence.get("burst_ids"))?;

            Ok(ActiveReply::Card(CardDraft {
                kind,
                target_node_id,
                body,
                diff,
                rationale,
                lineage_ids,
                burst_ids,
            }))
        }
        Some(other) => Err(ActiveReplyError::new(format!(
            "unknown Active Mode action {other:?}"
        ))),
        None => Err(ActiveReplyError::new("reply.action must be NO_OP or CARD")),
    }
}

/// Validate a parsed card against the arbitration target and the post's actual evidence.
///
/// `target_node_id` is the single predicate-selected node; `current_text` is that node's exact
/// current text. Evidence ids must be attached to the post. This does not persist anything.
pub fn validate_active_card(
    card: &CardDraft,
    target_node_id: &str,
    current_text: &str,
    lineage: &[LineageNode],
    burst_ids: &[i64],
) -> Result<(), ActiveReplyError> {
    let lineage_ids: BTreeSet<String> = lineage.iter().map(|row| row.lineage_id.clone()).collect();
    let burst_ids: BTreeSet<i64> = burst_ids.iter().copied().collect();
    validate_active_card_against_ids(card, target_node_id, current_text, &lineage_ids, &burst_ids)
}

/// Validate a parsed card against already-collected evidence id sets from the post.
pub fn validate_active_card_against_ids(
    card: &CardDraft,
    target_node_id: &str,
    current_text: &str,
    attached_lineage: &BTreeSet<String>,
    attached_bursts: &BTreeSet<i64>,
) -> Result<(), ActiveReplyError> {
    if card.target_node_id != target_node_id {
        return Err(ActiveReplyError::new(
            "card.target_node_id does not equal the arbitrated target",
        ));
    }
    if let Some(diff) = &card.diff {
        if diff.from != current_text {
            return Err(ActiveReplyError::new(
                "card.diff.from does not exactly match the current node text",
            ));
        }
        if diff.to == diff.from {
            return Err(ActiveReplyError::new(
                "card.diff.to must differ from card.diff.from",
            ));
        }
        reject_blank_line(&diff.to)?;
    }
    for id in &card.lineage_ids {
        if !attached_lineage.contains(id) {
            return Err(ActiveReplyError::new(format!(
                "card.evidence.lineage_ids contains an id not attached to this node: {id}"
            )));
        }
    }
    for id in &card.burst_ids {
        if !attached_bursts.contains(id) {
            return Err(ActiveReplyError::new(format!(
                "card.evidence.burst_ids contains an id not attached to this post: {id}"
            )));
        }
    }
    Ok(())
}

/// Return the selected recipe for the profile, or `None` if all local predicates decline.
pub use super::recipe::select_recipe as select_candidate_recipe;

/// Convenience: validate an incoming `ActiveReply` that is a card against a RecipeContext's target.
pub fn validate_reply_card_for_context(
    reply: ActiveReply,
    context: &RecipeContext,
) -> Result<CardDraft, ActiveReplyError> {
    let card = match reply {
        ActiveReply::NoOp { .. } => {
            return Err(ActiveReplyError::new("NO_OP has no card to validate"))
        }
        ActiveReply::Card(card) => card,
    };
    let current_text = context
        .current_text
        .as_deref()
        .ok_or_else(|| ActiveReplyError::new("the target node has no current text"))?;
    let bursts: Vec<i64> = context.lineage.iter().map(|row| row.burst_id).collect();
    validate_active_card(
        &card,
        &context.node_id,
        current_text,
        &context.lineage,
        &bursts,
    )?;
    Ok(card)
}

/// The cheap gate's parsed output. `None` in this helper's return means no valid card may wake the
/// draft pass; malformed/transport failures are handled by the runner.
pub fn gate_allows_draft(raw_gate_reply: &str) -> Result<Option<CardDraft>, ActiveReplyError> {
    match parse_active_reply(raw_gate_reply)? {
        ActiveReply::NoOp { .. } => Ok(None),
        ActiveReply::Card(card) => Ok(Some(card)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineage::LineageKind;

    fn lineage(id: &str, node_id: &str) -> LineageNode {
        LineageNode {
            lineage_id: id.into(),
            post_id: "p".into(),
            node_id: node_id.into(),
            burst_id: 7,
            tx_id: 3,
            kind: LineageKind::Refinement,
            before_text: "Before".into(),
            after_text: "After".into(),
            summary: "s".into(),
            detail_json: "{}".into(),
            created_at: 1,
        }
    }

    fn comment_card() -> CardDraft {
        CardDraft {
            kind: CardKind::Comment,
            target_node_id: "n".into(),
            body: "This cut removed a useful contrast.".into(),
            diff: None,
            rationale: "name what was removed".into(),
            lineage_ids: vec!["l".into()],
            burst_ids: vec![7],
        }
    }

    #[test]
    fn parses_only_the_two_contracted_reply_shapes() {
        let no_op = parse_active_reply(r#"{"action":"NO_OP","reason":"too thin"}"#).unwrap();
        assert_eq!(
            no_op,
            ActiveReply::NoOp {
                reason: "too thin".into()
            }
        );
        let raw = r#"{
          "action":"CARD",
          "card":{
            "kind":"inline_edit","target_node_id":"n","body":"Try a shorter clause.",
            "diff":{"from":"Before","to":"After"},"rationale":"tighter thought",
            "evidence":{"lineage_ids":["l"],"burst_ids":[7]}
          }
        }"#;
        let parsed = parse_active_reply(raw).unwrap();
        match parsed {
            ActiveReply::Card(card) => {
                assert_eq!(card.kind, CardKind::InlineEdit);
                assert_eq!(card.body, "Try a shorter clause.");
                assert_eq!(card.diff.as_ref().unwrap().to, "After");
                assert_eq!(card.lineage_ids, vec!["l"]);
            }
            _ => panic!("expected card"),
        }
    }

    #[test]
    fn invalid_active_replies_fail_closed() {
        let invalid = [
            r#"{"action":"NO_OP"}"#,
            r#"{"action":"NO_OP","reason":"x","extra":1}"#,
            r#"{"action":"CARD"}"#,
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n","body":"","rationale":"r","evidence":{}}}"#,
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n","body":"One. Two. Three.","rationale":"r","evidence":{}}}"#,
            r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n","body":"Hi.","rationale":"r","diff":{"from":"a","to":"b"},"evidence":{}}}"#,
            r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n","body":"Hi.","rationale":"r","evidence":{}}}"#,
            r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n","body":"Hi.","rationale":"r","diff":{"from":"a","to":"a"},"evidence":{}}}"#,
            r#"{"action":"CARD","card":{"kind":"inline_edit","target_node_id":"n","body":"Hi.","rationale":"r","diff":{"from":"a","to":"a\n\nb"},"evidence":{}}}"#,
            r#"{"action":"other"}"#,
        ];
        for raw in invalid {
            assert!(parse_active_reply(raw).is_err(), "should reject {raw}");
        }
    }

    #[test]
    fn card_validation_checks_target_exact_text_and_evidence_attachment() {
        let card = comment_card();
        let node = lineage("l", "n");
        validate_active_card(&card, "n", "current", std::slice::from_ref(&node), &[7]).unwrap();

        assert!(
            validate_active_card(&card, "other", "current", std::slice::from_ref(&node), &[7])
                .is_err()
        );
        let mut missing_lineage = card.clone();
        missing_lineage.lineage_ids = vec!["missing".into()];
        assert!(validate_active_card(
            &missing_lineage,
            "n",
            "current",
            std::slice::from_ref(&node),
            &[7]
        )
        .is_err());
        let mut wrong_burst = card.clone();
        wrong_burst.burst_ids = vec![99];
        assert!(validate_active_card(&wrong_burst, "n", "current", &[node], &[7]).is_err());

        let inline = CardDraft {
            kind: CardKind::InlineEdit,
            target_node_id: "n".into(),
            body: "Tighten this.".into(),
            diff: Some(CardDiff {
                from: "wrong".into(),
                to: "After".into(),
            }),
            rationale: "shorter".into(),
            lineage_ids: vec![],
            burst_ids: vec![],
        };
        assert!(validate_active_card(&inline, "n", "Before", &[], &[]).is_err());
    }

    #[test]
    fn gate_allows_draft_only_for_valid_card_reply() {
        let raw = r#"{"action":"CARD","card":{"kind":"comment","target_node_id":"n","body":"A note.","rationale":"r","evidence":{}}}"#;
        assert!(gate_allows_draft(raw).unwrap().is_some());
        assert!(gate_allows_draft(r#"{"action":"NO_OP","reason":"thin"}"#)
            .unwrap()
            .is_none());
        assert!(gate_allows_draft("not json").is_err());
    }
}
