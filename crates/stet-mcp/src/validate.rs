//! Fail-closed argument validation for all Stet MCP tools.

use serde_json::Value;

use crate::schema::{
    ARROW_ROLES, CODE_REF_KINDS, CODE_SYMBOL_VIEWS, NODE_KINDS, PROJECT_NOTE_KINDS,
    PROPOSE_ARROW_ROLES, PROPOSE_NODE_ARROW_ROLES, PROVENANCE_ROLES, SEARCH_SORTS, TOPOLOGY_LENSES,
};

fn is_string_list(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn validate_string(value: &Value, name: &str, max_len: usize) -> Result<(), String> {
    match value.as_str() {
        Some(text) if !text.trim().is_empty() && text.chars().count() <= max_len => Ok(()),
        Some(_) => Err(format!(
            "{name} must be a non-empty string of at most {max_len} characters"
        )),
        None => Err(format!("{name} must be a string")),
    }
}

fn parse_non_neg_i64(value: &Value, name: &str) -> Result<i64, String> {
    match value.as_i64() {
        Some(v) if v >= 0 => Ok(v),
        _ => Err(format!("{name} must be a non-negative integer")),
    }
}

fn validate_slice_id_arg(value: &Value) -> Validation {
    let s = value
        .as_str()
        .ok_or_else(|| invalid("slice_id must be a string"))?;
    let trimmed = s.trim();
    if trimmed == "solo" || trimmed == "all" {
        return Ok(());
    }
    if let Some(slug) = trimmed.strip_prefix("project:") {
        let bytes = slug.as_bytes();
        if !bytes.is_empty()
            && bytes.len() <= 128
            && bytes[0].is_ascii_alphanumeric()
            && !slug.contains("..")
            && bytes.iter().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
        {
            return Ok(());
        }
        return Err(invalid(
            "project slice slug must be 1..=128 lowercase ASCII chars [a-z0-9._-]",
        ));
    }
    Err((
        "slice_unavailable",
        "slice_id must be \"solo\", \"all\", or \"project:<slug>\"".into(),
    ))
}

pub(crate) fn validate_search(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "include_assistant_context",
            "kinds",
            "since",
            "as_of",
            "session_id",
            "exclude_session_id",
            "provenance_role",
            "sort",
            "dedup",
            "compact",
            "min_score",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(flag) = object.get("include_assistant_context") {
        if !flag.is_boolean() {
            return Err(invalid("include_assistant_context must be a boolean"));
        }
    }
    if let Some(kinds) = object.get("kinds") {
        let items = kinds
            .as_array()
            .ok_or_else(|| invalid("kinds must be an array"))?;
        if items.is_empty()
            || items.len() > 9
            || items
                .iter()
                .any(|v| v.as_str().is_none_or(|s| !NODE_KINDS.contains(&s)))
        {
            return Err(invalid("kinds contains an unknown node kind"));
        }
    }
    let since_val = match object.get("since") {
        Some(v) => Some(parse_non_neg_i64(v, "since").map_err(invalid)?),
        None => None,
    };
    let as_of_val = match object.get("as_of") {
        Some(v) => Some(parse_non_neg_i64(v, "as_of").map_err(invalid)?),
        None => None,
    };
    if let (Some(since), Some(as_of)) = (since_val, as_of_val) {
        if since > as_of {
            return Err(invalid("since must be <= as_of"));
        }
    }
    if let Some(sid) = object.get("session_id") {
        validate_string(sid, "session_id", 256).map_err(invalid)?;
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    if let Some(prov) = object.get("provenance_role") {
        let s = prov
            .as_str()
            .ok_or_else(|| invalid("provenance_role must be a string"))?;
        if !PROVENANCE_ROLES.contains(&s) {
            return Err(invalid(format!("unknown provenance_role `{s}`")));
        }
    }
    if let Some(sort) = object.get("sort") {
        let s = sort
            .as_str()
            .ok_or_else(|| invalid("sort must be a string"))?;
        if !SEARCH_SORTS.contains(&s) {
            return Err(invalid(
                "sort must be one of relevance, chronological, newest",
            ));
        }
    }
    if let Some(dedup) = object.get("dedup") {
        if !dedup.is_boolean() {
            return Err(invalid("dedup must be a boolean"));
        }
    }
    if let Some(compact) = object.get("compact") {
        if !compact.is_boolean() {
            return Err(invalid("compact must be a boolean"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        let Some(value) = min_score.as_f64() else {
            return Err(invalid("min_score must be a number"));
        };
        if !(value.is_finite() && (0.0..=1.0).contains(&value)) {
            return Err(invalid("min_score must be in [0, 1]"));
        }
    }
    if let Some(limit) = object.get("limit") {
        let Some(value) = limit.as_u64() else {
            return Err(invalid("limit must be an integer"));
        };
        if !(1..=100).contains(&value) {
            return Err(invalid("limit must be in 1..=100"));
        }
    }
    Ok(())
}

pub(crate) fn validate_query_timeline(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "since",
            "until",
            "kinds",
            "provenance_role",
            "exclude_session_id",
            "expand_session_neighbors",
            "dedup",
            "min_score",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    let since_val = match object.get("since") {
        Some(v) => Some(parse_non_neg_i64(v, "since").map_err(invalid)?),
        None => None,
    };
    let until_val = match object.get("until") {
        Some(v) => Some(parse_non_neg_i64(v, "until").map_err(invalid)?),
        None => None,
    };
    if let (Some(since), Some(until)) = (since_val, until_val) {
        if since > until {
            return Err(invalid("since must be <= until"));
        }
    }
    if let Some(kinds) = object.get("kinds") {
        let items = kinds
            .as_array()
            .ok_or_else(|| invalid("kinds must be an array"))?;
        if items.is_empty()
            || items.len() > 9
            || items
                .iter()
                .any(|v| v.as_str().is_none_or(|s| !NODE_KINDS.contains(&s)))
        {
            return Err(invalid("kinds contains an unknown node kind"));
        }
    }
    if let Some(prov) = object.get("provenance_role") {
        let s = prov
            .as_str()
            .ok_or_else(|| invalid("provenance_role must be a string"))?;
        if !PROVENANCE_ROLES.contains(&s) {
            return Err(invalid(format!("unknown provenance_role `{s}`")));
        }
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    if let Some(expand) = object.get("expand_session_neighbors") {
        match expand.as_u64() {
            Some(v) if v <= 3 => {}
            _ => {
                return Err(invalid(
                    "expand_session_neighbors must be an integer in 0..=3",
                ));
            }
        }
    }
    if let Some(dedup) = object.get("dedup") {
        if !dedup.is_boolean() {
            return Err(invalid("dedup must be a boolean"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        match min_score.as_f64() {
            Some(v) if v.is_finite() && (0.0..=1.0).contains(&v) => {}
            _ => return Err(invalid("min_score must be in [0, 1]")),
        }
    }
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(v) if (1..=50).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer in 1..=50")),
        }
    }
    Ok(())
}

pub(crate) fn validate_session_turns(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "session_id",
            "around_node_id",
            "window",
            "dedup",
            "compact",
            "include_assistant",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("session_id")
            .ok_or_else(|| invalid("session_id is required"))?,
        "session_id",
        256,
    )
    .map_err(invalid)?;
    if let Some(around) = object.get("around_node_id") {
        validate_string(around, "around_node_id", 4096).map_err(invalid)?;
    }
    if let Some(window) = object.get("window") {
        match window.as_u64() {
            Some(v) if (1..=50).contains(&v) => {}
            _ => return Err(invalid("window must be an integer in 1..=50")),
        }
    }
    for flag in ["dedup", "compact", "include_assistant"] {
        if let Some(val) = object.get(flag) {
            if !val.is_boolean() {
                return Err(invalid(format!("{flag} must be a boolean")));
            }
        }
    }
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer in 1..=500")),
        }
    }
    Ok(())
}

pub(crate) fn validate_get_nodes(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["ids", "include_arrows"])?;
    let ids = object
        .get("ids")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("ids is required and must be an array of strings"))?;
    if ids.is_empty() || ids.len() > 50 {
        return Err(invalid("ids must contain between 1 and 50 entries"));
    }
    for item in ids {
        validate_string(item, "ids[]", 4096).map_err(invalid)?;
    }
    if let Some(flag) = object.get("include_arrows") {
        if !flag.is_boolean() {
            return Err(invalid("include_arrows must be a boolean"));
        }
    }
    Ok(())
}

pub(crate) fn validate_walk(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "seed_ids",
            "roles",
            "types",
            "lens",
            "slice_id",
            "include_human_prompts",
            "as_of",
            "min_score",
            "limit",
        ],
    )?;
    let seeds = object
        .get("seed_ids")
        .ok_or_else(|| invalid("seed_ids is required"))?;
    if !is_string_list(seeds) {
        return Err(invalid("seed_ids must be an array of strings"));
    }
    let items = seeds.as_array().unwrap();
    if items.is_empty() || items.len() > 16 {
        return Err(invalid("seed_ids must contain between 1 and 16 ids"));
    }
    if items
        .iter()
        .any(|v| v.as_str().map(str::trim).unwrap_or("").is_empty())
    {
        return Err(invalid("seed_ids entries must be non-empty"));
    }
    if let Some(roles) = object.get("roles") {
        let items = roles
            .as_array()
            .ok_or_else(|| invalid("roles must be an array"))?;
        if items.iter().any(|v| {
            v.as_str()
                .map(|s| !ARROW_ROLES.contains(&s))
                .unwrap_or(true)
        }) {
            return Err(invalid("roles contains an unknown role"));
        }
    }
    if let Some(types) = object.get("types") {
        if !is_string_list(types) {
            return Err(invalid("types must be an array of strings"));
        }
        if types.as_array().unwrap().len() > 64 {
            return Err(invalid("types may contain at most 64 entries"));
        }
    }
    if let Some(lens) = object.get("lens") {
        let s = lens
            .as_str()
            .ok_or_else(|| invalid("lens must be a string"))?;
        if !TOPOLOGY_LENSES.contains(&s) {
            return Err(invalid(
                "lens must be one of default, spar, crossover, lineage",
            ));
        }
    }
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(as_of) = object.get("as_of") {
        if as_of.as_u64().is_none() {
            return Err(invalid("as_of must be a non-negative integer"));
        }
    }
    if let Some(min_score) = object.get("min_score") {
        let Some(value) = min_score.as_f64() else {
            return Err(invalid("min_score must be a number"));
        };
        if !(0.0..=1.0).contains(&value) {
            return Err(invalid("min_score must be in [0, 1]"));
        }
    }
    if let Some(limit) = object.get("limit") {
        let Some(value) = limit.as_u64() else {
            return Err(invalid("limit must be an integer"));
        };
        if !(1..=100).contains(&value) {
            return Err(invalid("limit must be in 1..=100"));
        }
    }
    Ok(())
}

pub(crate) fn validate_subgraph(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["content_node_id"])?;
    require_id(object, "content_node_id")
}

fn validate_model_arg(value: &Value) -> Result<(), String> {
    validate_string(value, "model", 128)?;
    if let Some(s) = value.as_str() {
        if s.trim()
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("model must not contain whitespace or control characters".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_propose_arrow(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "source_id",
            "target_id",
            "role",
            "type",
            "rationale",
            "model",
        ],
    )?;
    for (key, max) in [
        ("source_id", 4096),
        ("target_id", 4096),
        ("rationale", 2048),
    ] {
        validate_string(
            object
                .get(key)
                .ok_or_else(|| invalid(format!("{key} is required")))?,
            key,
            max,
        )
        .map_err(invalid)?;
    }
    let role = object
        .get("role")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("role is required"))?;
    if role == "structural" {
        return Err(invalid(
            "propose_arrow forbids role `structural`; structural containment belongs to human canon writes",
        ));
    }
    if !PROPOSE_ARROW_ROLES.contains(&role) {
        return Err(invalid("role contains an unknown role"));
    }
    validate_string(
        object
            .get("type")
            .ok_or_else(|| invalid("type is required"))?,
        "type",
        128,
    )
    .map_err(invalid)?;
    if object.get("type").and_then(Value::as_str).map(str::trim) == Some("replies_to") {
        return Err(invalid(
            "propose_arrow forbids arrow type `replies_to`; bot replies belong in `propose_node`",
        ));
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    Ok(())
}

// ---- §10.2 tools: validators return `(code, message)` so a slice refusal keeps its own code ----

pub(crate) type Validation = Result<(), (&'static str, String)>;

fn invalid(message: impl Into<String>) -> (&'static str, String) {
    ("invalid_params", message.into())
}

fn only_keys(
    object: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> Result<(), (&'static str, String)> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    Ok(())
}

fn require_id(
    object: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(), (&'static str, String)> {
    validate_string(
        object
            .get(key)
            .ok_or(invalid(format!("{key} is required")))?,
        key,
        4096,
    )
    .map_err(invalid)
}

pub(crate) fn validate_lineage(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["doc_id", "block_id"])?;
    require_id(object, "doc_id")?;
    require_id(object, "block_id")?;
    Ok(())
}

pub(crate) fn validate_friction(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["doc_id", "limit"])?;
    require_id(object, "doc_id")?;
    if let Some(limit) = object.get("limit") {
        match limit.as_u64() {
            Some(value) if (1..=100).contains(&value) => {}
            Some(_) => return Err(invalid("limit must be in 1..=100")),
            None => return Err(invalid("limit must be an integer in 1..=100")),
        }
    }
    Ok(())
}

pub(crate) fn validate_taste(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &[])?;
    Ok(())
}

pub(crate) fn validate_cognitive(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["scope", "pubkey", "model"])?;
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    let scope = object
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("scope is required and must be \"self\" or \"peer\""))?;
    if scope != "self" && scope != "peer" {
        return Err(invalid("scope must be \"self\" or \"peer\""));
    }
    match (scope, object.get("pubkey")) {
        ("peer", None) => return Err(invalid("scope \"peer\" requires pubkey")),
        ("peer", Some(pubkey)) => {
            let pubkey = pubkey
                .as_str()
                .ok_or_else(|| invalid("pubkey must be a string of 64 lowercase hex characters"))?;
            if pubkey.len() != 64
                || !pubkey
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(invalid("pubkey must be 64 lowercase hex characters"));
            }
        }
        ("self", Some(_)) => return Err(invalid("scope \"self\" must omit pubkey")),
        ("self", None) => {}
        _ => {}
    }
    Ok(())
}

pub(crate) fn validate_propose_node(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &["kind", "content", "parent_id", "model", "proposed_arrows"],
    )?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("kind is required and must be \"turn_assistant\" or \"block\""))?;
    if kind != "turn_assistant" && kind != "block" {
        return Err(invalid("kind must be \"turn_assistant\" or \"block\""));
    }
    validate_string(
        object
            .get("content")
            .ok_or_else(|| invalid("content is required"))?,
        "content",
        16384,
    )
    .map_err(invalid)?;
    if let Some(pid) = object.get("parent_id") {
        validate_string(pid, "parent_id", 4096).map_err(invalid)?;
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    let arrows = object
        .get("proposed_arrows")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("proposed_arrows must be an array"))?;
    if arrows.is_empty() || arrows.len() > 8 {
        return Err(invalid("proposed_arrows must contain 1..=8 entries"));
    }
    for item in arrows {
        let map = item
            .as_object()
            .ok_or_else(|| invalid("each proposed_arrows item must be an object"))?;
        only_keys(map, &["target_id", "role", "type", "rationale"])?;
        require_id(map, "target_id")?;
        let role = map
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("proposed_arrows.role is required"))?;
        if !PROPOSE_NODE_ARROW_ROLES.contains(&role) {
            return Err(invalid(
                "proposed_arrows.role must be causal, compilation, or associative",
            ));
        }
        validate_string(
            map.get("type")
                .ok_or_else(|| invalid("proposed_arrows.type is required"))?,
            "type",
            128,
        )
        .map_err(invalid)?;
        validate_string(
            map.get("rationale")
                .ok_or_else(|| invalid("proposed_arrows.rationale is required"))?,
            "rationale",
            1024,
        )
        .map_err(invalid)?;
    }
    Ok(())
}

pub(crate) fn validate_topic_brief(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "query",
            "slice_id",
            "include_human_prompts",
            "peer_slice_id",
            "lens",
            "as_of",
            "max_canon",
            "model",
            "exclude_session_id",
        ],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        4096,
    )
    .map_err(invalid)?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(flag) = object.get("include_human_prompts") {
        if !flag.is_boolean() {
            return Err(invalid("include_human_prompts must be a boolean"));
        }
    }
    if let Some(peer) = object.get("peer_slice_id") {
        validate_string(peer, "peer_slice_id", 256).map_err(invalid)?;
    }
    if let Some(lens) = object.get("lens") {
        let s = lens
            .as_str()
            .ok_or_else(|| invalid("lens must be a string"))?;
        if !TOPOLOGY_LENSES.contains(&s) {
            return Err(invalid(
                "lens must be one of default, spar, crossover, lineage",
            ));
        }
    }
    if let Some(as_of) = object.get("as_of") {
        parse_non_neg_i64(as_of, "as_of").map_err(invalid)?;
    }
    if let Some(max_canon) = object.get("max_canon") {
        match max_canon.as_u64() {
            Some(n) if (1..=20).contains(&n) => {}
            _ => return Err(invalid("max_canon must be an integer in 1..=20")),
        }
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    if let Some(ex) = object.get("exclude_session_id") {
        validate_string(ex, "exclude_session_id", 256).map_err(invalid)?;
    }
    Ok(())
}

pub(crate) fn validate_superposition(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["slice_a", "slice_b", "seed_meme", "time_window"])?;
    validate_string(
        object
            .get("slice_a")
            .ok_or_else(|| invalid("slice_a is required"))?,
        "slice_a",
        256,
    )
    .map_err(invalid)?;
    if let Some(slice_b) = object.get("slice_b") {
        validate_string(slice_b, "slice_b", 256).map_err(invalid)?;
    }
    if let Some(seed) = object.get("seed_meme") {
        validate_string(seed, "seed_meme", 4096).map_err(invalid)?;
    }
    if let Some(window) = object.get("time_window") {
        let window = window
            .as_object()
            .ok_or_else(|| invalid("time_window must be an object"))?;
        only_keys(window, &["since", "until"])?;
        for key in ["since", "until"] {
            if let Some(bound) = window.get(key) {
                if bound.as_u64().is_none() {
                    return Err(invalid(format!(
                        "time_window.{key} must be a non-negative integer"
                    )));
                }
            }
        }
        if let (Some(since), Some(until)) = (
            window.get("since").and_then(Value::as_u64),
            window.get("until").and_then(Value::as_u64),
        ) {
            if since > until {
                return Err(invalid("time_window.since must be <= time_window.until"));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_margin_card(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "node_id",
            "target_block_id",
            "anchor_tx_id",
            "action",
            "rationale",
            "body",
            "model",
        ],
    )?;
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    require_id(object, "node_id")?;
    require_id(object, "target_block_id")?;
    match object.get("anchor_tx_id").and_then(Value::as_u64) {
        Some(value) if value >= 1 => {}
        Some(_) => return Err(invalid("anchor_tx_id must be >= 1")),
        None => return Err(invalid("anchor_tx_id must be an integer >= 1")),
    }
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("action must be \"COMMENT\" or \"INLINE_EDIT\""))?;
    if action != "COMMENT" && action != "INLINE_EDIT" {
        return Err(invalid("action must be \"COMMENT\" or \"INLINE_EDIT\""));
    }
    validate_string(
        object
            .get("rationale")
            .ok_or(invalid("rationale is required"))?,
        "rationale",
        2048,
    )
    .map_err(invalid)?;
    validate_string(
        object.get("body").ok_or(invalid("body is required"))?,
        "body",
        16384,
    )
    .map_err(invalid)?;
    Ok(())
}

pub(crate) fn validate_meme_web(args: &Value) -> Validation {
    fn invalid(msg: impl Into<String>) -> (&'static str, String) {
        ("invalid_params", msg.into())
    }
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    for key in object.keys() {
        if ![
            "essay_filters",
            "grounding",
            "query",
            "include_prompt_quotes",
            "limit",
        ]
        .contains(&key.as_str())
        {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    if let Some(filters) = object.get("essay_filters") {
        let arr = filters
            .as_array()
            .ok_or_else(|| invalid("essay_filters must be an array of strings"))?;
        if arr.len() > 32 {
            return Err(invalid("essay_filters may contain at most 32 entries"));
        }
        for item in arr {
            validate_string(item, "essay_filters[]", 256).map_err(invalid)?;
        }
    }
    if let Some(g) = object.get("grounding") {
        let s = g
            .as_str()
            .ok_or_else(|| invalid("grounding must be a string"))?;
        if ![
            "human_traced",
            "human_voiced",
            "coauthored",
            "model_only",
            "external_only",
            "unverified",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown grounding `{s}`")));
        }
    }
    if let Some(q) = object.get("query") {
        validate_string(q, "query", 1024).map_err(invalid)?;
    }
    if let Some(flag) = object.get("include_prompt_quotes") {
        if !flag.is_boolean() {
            return Err(invalid("include_prompt_quotes must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

pub(crate) fn validate_chronology_findings(args: &Value) -> Validation {
    fn invalid(msg: impl Into<String>) -> (&'static str, String) {
        ("invalid_params", msg.into())
    }
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    for key in object.keys() {
        if !["essay", "kind", "provenance_pair", "limit"].contains(&key.as_str()) {
            return Err(invalid(format!("unknown argument: {key}")));
        }
    }
    if let Some(e) = object.get("essay") {
        validate_string(e, "essay", 256).map_err(invalid)?;
    }
    if let Some(k) = object.get("kind") {
        let s = k.as_str().ok_or_else(|| invalid("kind must be a string"))?;
        if !["contradiction", "supersession", "refinement"].contains(&s) {
            return Err(invalid(format!(
                "kind must be contradiction, supersession, or refinement (got `{s}`)"
            )));
        }
    }
    if let Some(pp) = object.get("provenance_pair") {
        validate_string(pp, "provenance_pair", 128).map_err(invalid)?;
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

pub(crate) fn validate_subconscious_inbox(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "species",
            "finding_kind",
            "anchor_id",
            "include_resolved",
            "min_salience",
            "limit",
        ],
    )?;
    if let Some(sp) = object.get("species") {
        validate_string(sp, "species", 64).map_err(invalid)?;
    }
    if let Some(fk) = object.get("finding_kind") {
        let s = fk
            .as_str()
            .ok_or_else(|| invalid("finding_kind must be a string"))?;
        let bytes = s.as_bytes();
        let valid_slug = !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
        if !valid_slug {
            return Err(invalid(format!(
                "invalid finding_kind `{s}` (expected `[a-z][a-z0-9_-]{{0,63}}`)"
            )));
        }
    }
    if let Some(anc) = object.get("anchor_id") {
        validate_string(anc, "anchor_id", 4096).map_err(invalid)?;
    }
    if let Some(ir) = object.get("include_resolved") {
        if !ir.is_boolean() {
            return Err(invalid("include_resolved must be a boolean"));
        }
    }
    if let Some(ms) = object.get("min_salience") {
        match ms.as_f64() {
            Some(v) if (0.0..=1.0).contains(&v) => {}
            _ => return Err(invalid("min_salience must be in [0, 1]")),
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer between 1 and 200")),
        }
    }
    Ok(())
}

pub(crate) fn validate_memome_strands(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["slice_id", "include_singletons", "limit_strands"])?;
    if let Some(s) = object.get("slice_id") {
        validate_string(s, "slice_id", 256).map_err(invalid)?;
    }
    if let Some(b) = object.get("include_singletons") {
        if !b.is_boolean() {
            return Err(invalid("include_singletons must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit_strands") {
        match lim.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit_strands must be in 1..=500")),
        }
    }
    Ok(())
}

pub(crate) fn validate_list_memome_flags(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "target_id",
            "species",
            "mark_kind",
            "include_expired",
            "limit",
        ],
    )?;
    if let Some(t) = object.get("target_id") {
        validate_string(t, "target_id", 4096).map_err(invalid)?;
    }
    if let Some(s) = object.get("species") {
        validate_string(s, "species", 64).map_err(invalid)?;
    }
    if let Some(mk) = object.get("mark_kind") {
        let s = mk
            .as_str()
            .ok_or_else(|| invalid("mark_kind must be a string"))?;
        if ![
            "accessibility",
            "affinity",
            "insulator",
            "poised",
            "refractory",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown mark_kind `{s}`")));
        }
    }
    if let Some(b) = object.get("include_expired") {
        if !b.is_boolean() {
            return Err(invalid("include_expired must be a boolean"));
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=500).contains(&v) => {}
            _ => return Err(invalid("limit must be in 1..=500")),
        }
    }
    Ok(())
}

pub(crate) fn validate_record_project_note(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "project",
            "note_kind",
            "title",
            "content",
            "code_refs",
            "supersedes",
            "contradicts",
            "supports",
            "tags",
            "source_ref",
            "model",
        ],
    )?;
    let project = object
        .get("project")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("project is required"))?;
    validate_slice_id_arg(&Value::String(format!(
        "project:{}",
        project.trim().to_ascii_lowercase()
    )))?;
    let note_kind = object
        .get("note_kind")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("note_kind is required"))?;
    if !PROJECT_NOTE_KINDS.contains(&note_kind) {
        return Err(invalid(
            "note_kind must be decision, outcome, retro, invariant, session_summary, or plan",
        ));
    }
    validate_string(
        object
            .get("content")
            .ok_or_else(|| invalid("content is required"))?,
        "content",
        32768,
    )
    .map_err(invalid)?;
    if let Some(title) = object.get("title") {
        validate_string(title, "title", 256).map_err(invalid)?;
    }
    if let Some(sr) = object.get("source_ref") {
        validate_string(sr, "source_ref", 256).map_err(invalid)?;
    }
    if let Some(model) = object.get("model") {
        validate_model_arg(model).map_err(invalid)?;
    }
    if let Some(code_refs) = object.get("code_refs") {
        let items = code_refs
            .as_array()
            .ok_or_else(|| invalid("code_refs must be an array"))?;
        if items.len() > 32 {
            return Err(invalid("code_refs may contain at most 32 entries"));
        }
        for item in items {
            let map = item
                .as_object()
                .ok_or_else(|| invalid("each code_refs item must be an object"))?;
            only_keys(map, &["file_path", "symbol_name", "commit_sha"])?;
            validate_string(
                map.get("file_path")
                    .ok_or_else(|| invalid("code_refs[].file_path is required"))?,
                "file_path",
                512,
            )
            .map_err(invalid)?;
            if let Some(sym) = map.get("symbol_name") {
                validate_string(sym, "symbol_name", 256).map_err(invalid)?;
            }
            if let Some(sha) = map.get("commit_sha") {
                validate_string(sha, "commit_sha", 64).map_err(invalid)?;
            }
        }
    }
    for key in ["supersedes", "contradicts", "supports"] {
        if let Some(list) = object.get(key) {
            let items = list
                .as_array()
                .ok_or_else(|| invalid(format!("{key} must be an array")))?;
            if items.len() > 16 {
                return Err(invalid(format!("{key} may contain at most 16 entries")));
            }
            for item in items {
                validate_string(item, key, 4096).map_err(invalid)?;
            }
        }
    }
    if let Some(tags) = object.get("tags") {
        let items = tags
            .as_array()
            .ok_or_else(|| invalid("tags must be an array"))?;
        if items.len() > 16 {
            return Err(invalid("tags may contain at most 16 entries"));
        }
        for item in items {
            validate_string(item, "tags[]", 64).map_err(invalid)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_set_memome_flag(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "target_id",
            "species",
            "mark_kind",
            "polarity",
            "strength",
            "reason",
            "half_life_ms",
            "ttl_ms",
        ],
    )?;
    require_id(object, "target_id")?;
    let pol = object
        .get("polarity")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("polarity is required and must be \"promote\" or \"inhibit\""))?;
    if pol != "promote" && pol != "inhibit" {
        return Err(invalid("polarity must be \"promote\" or \"inhibit\""));
    }
    if let Some(s) = object.get("species") {
        validate_string(s, "species", 64).map_err(invalid)?;
    }
    if let Some(mk) = object.get("mark_kind") {
        let s = mk
            .as_str()
            .ok_or_else(|| invalid("mark_kind must be a string"))?;
        if ![
            "accessibility",
            "affinity",
            "insulator",
            "poised",
            "refractory",
        ]
        .contains(&s)
        {
            return Err(invalid(format!("unknown mark_kind `{s}`")));
        }
    }
    if let Some(st) = object.get("strength") {
        match st.as_f64() {
            Some(v) if v.is_finite() && v > 0.0 && v <= 4.0 => {}
            _ => return Err(invalid("strength must be in (0, 4]")),
        }
    }
    if let Some(r) = object.get("reason") {
        match r.as_str() {
            Some(text) if text.chars().count() <= 512 => {}
            _ => return Err(invalid("reason must be a string of at most 512 characters")),
        }
    }
    if let Some(hl) = object.get("half_life_ms") {
        if hl.as_u64().is_none_or(|v| v < 1) {
            return Err(invalid("half_life_ms must be a positive integer"));
        }
    }
    if let Some(ttl) = object.get("ttl_ms") {
        if ttl.as_u64().is_none_or(|v| v < 1) {
            return Err(invalid("ttl_ms must be a positive integer"));
        }
    }
    Ok(())
}

pub(crate) fn validate_audit_epistemic_topology(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "slice_id",
            "as_of",
            "include_proposed",
            "include_rebuttals",
            "max_cycle_len",
            "limit",
        ],
    )?;
    if let Some(slice) = object.get("slice_id") {
        validate_slice_id_arg(slice)?;
    }
    if let Some(as_of) = object.get("as_of") {
        parse_non_neg_i64(as_of, "as_of").map_err(invalid)?;
    }
    for flag in ["include_proposed", "include_rebuttals"] {
        if let Some(val) = object.get(flag) {
            if !val.is_boolean() {
                return Err(invalid(format!("{flag} must be a boolean")));
            }
        }
    }
    if let Some(mcl) = object.get("max_cycle_len") {
        match mcl.as_u64() {
            Some(v) if (2..=6).contains(&v) => {}
            _ => return Err(invalid("max_cycle_len must be an integer in 2..=6")),
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(v) if (1..=200).contains(&v) => {}
            _ => return Err(invalid("limit must be an integer in 1..=200")),
        }
    }
    Ok(())
}

pub(crate) fn validate_code_search(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &["query", "path", "lang", "kind", "path_prefix", "limit"],
    )?;
    validate_string(
        object
            .get("query")
            .ok_or_else(|| invalid("query is required"))?,
        "query",
        1024,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("lang") {
        validate_string(v, "lang", 32).map_err(invalid)?;
    }
    if let Some(v) = object.get("kind") {
        validate_string(v, "kind", 32).map_err(invalid)?;
    }
    if let Some(v) = object.get("path_prefix") {
        validate_string(v, "path_prefix", 512).map_err(invalid)?;
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(n) if (1..=100).contains(&n) => {}
            _ => return Err(invalid("limit must be an integer in 1..=100")),
        }
    }
    Ok(())
}

pub(crate) fn validate_code_symbol(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(
        object,
        &[
            "symbol",
            "view",
            "path",
            "path_hint",
            "ref_kind",
            "depth",
            "limit",
        ],
    )?;
    validate_string(
        object
            .get("symbol")
            .ok_or_else(|| invalid("symbol is required"))?,
        "symbol",
        512,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("view") {
        let s = v.as_str().ok_or_else(|| invalid("view must be a string"))?;
        if !CODE_SYMBOL_VIEWS.contains(&s) {
            return Err(invalid(
                "view must be one of def, refs, callers, callees, blast, summary",
            ));
        }
    }
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("path_hint") {
        validate_string(v, "path_hint", 512).map_err(invalid)?;
    }
    if let Some(v) = object.get("ref_kind") {
        let s = v
            .as_str()
            .ok_or_else(|| invalid("ref_kind must be a string"))?;
        if !CODE_REF_KINDS.contains(&s) {
            return Err(invalid(
                "ref_kind must be one of call, import, type_ref, impl, export",
            ));
        }
    }
    if let Some(d) = object.get("depth") {
        match d.as_u64() {
            Some(n) if (1..=5).contains(&n) => {}
            _ => return Err(invalid("depth must be an integer in 1..=5")),
        }
    }
    if let Some(lim) = object.get("limit") {
        match lim.as_u64() {
            Some(n) if (1..=200).contains(&n) => {}
            _ => return Err(invalid("limit must be an integer in 1..=200")),
        }
    }
    Ok(())
}

pub(crate) fn validate_code_context(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["symbol", "path", "project"])?;
    validate_string(
        object
            .get("symbol")
            .ok_or_else(|| invalid("symbol is required"))?,
        "symbol",
        512,
    )
    .map_err(invalid)?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    if let Some(v) = object.get("project") {
        let p = v
            .as_str()
            .ok_or_else(|| invalid("project must be a string"))?;
        validate_slice_id_arg(&Value::String(format!(
            "project:{}",
            p.trim().to_ascii_lowercase()
        )))?;
    }
    Ok(())
}

pub(crate) fn validate_code_sync(args: &Value) -> Validation {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("arguments must be an object"))?;
    only_keys(object, &["path", "full", "project_slug", "embed"])?;
    if let Some(v) = object.get("path") {
        validate_string(v, "path", 1024).map_err(invalid)?;
    }
    for flag in ["full", "embed"] {
        if let Some(v) = object.get(flag) {
            if !v.is_boolean() {
                return Err(invalid(format!("{flag} must be a boolean")));
            }
        }
    }
    if let Some(v) = object.get("project_slug") {
        let p = v
            .as_str()
            .ok_or_else(|| invalid("project_slug must be a string"))?;
        validate_slice_id_arg(&Value::String(format!(
            "project:{}",
            p.trim().to_ascii_lowercase()
        )))?;
    }
    Ok(())
}
