//! Context-assembly helpers.
//!
//! The stable causal prefix is assembled by the store/field caller in root-to-tail order. This
//! module only owns escaping and the two fenced tail envelopes from SPEC §5.2. Every text/attr
//! value is escaped before being placed inside the wrapper; `slice_context` is always labelled as
//! untrusted peer content. Nothing here injects a prompt or calls a model.

/// Escape text for use inside an XML-like element.
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escape an XML-like attribute value (quotes included).
pub fn escape_attribute(value: &str) -> String {
    escape_text(value)
}

fn valid_visibility(visibility: &str) -> bool {
    matches!(
        visibility,
        "public" | "staged" | "obfuscated" | "vault_only"
    )
}

/// Render the user's local vault context tail.
pub fn self_context(visibility: &str, content: &str) -> Result<String, ContextError> {
    if !valid_visibility(visibility) {
        return Err(ContextError::Visibility);
    }
    Ok(format!(
        "<self_context visibility=\"{}\">{}</self_context>",
        escape_attribute(visibility),
        escape_text(content)
    ))
}

/// Render a stance-partitioned `<self_context>` separating active commitments from contested
/// counterarguments (`contradicts` / `rejects`) and superseded drafts (`supersedes`).
pub fn self_context_partitioned(
    visibility: &str,
    endorsed: &[&str],
    contested: &[&str],
    superseded: &[&str],
) -> Result<String, ContextError> {
    if !valid_visibility(visibility) {
        return Err(ContextError::Visibility);
    }
    let mut inner = String::new();
    if !endorsed.is_empty() {
        inner.push_str("<active_commitments>");
        for (i, item) in endorsed.iter().enumerate() {
            if i > 0 {
                inner.push('\n');
            }
            inner.push_str(&escape_text(item));
        }
        inner.push_str("</active_commitments>");
    }
    if !contested.is_empty() {
        if !inner.is_empty() {
            inner.push('\n');
        }
        inner.push_str("<contested_counterarguments>");
        for (i, item) in contested.iter().enumerate() {
            if i > 0 {
                inner.push('\n');
            }
            inner.push_str(&escape_text(item));
        }
        inner.push_str("</contested_counterarguments>");
    }
    if !superseded.is_empty() {
        if !inner.is_empty() {
            inner.push('\n');
        }
        inner.push_str("<superseded_drafts>");
        for (i, item) in superseded.iter().enumerate() {
            if i > 0 {
                inner.push('\n');
            }
            inner.push_str(&escape_text(item));
        }
        inner.push_str("</superseded_drafts>");
    }
    Ok(format!(
        "<self_context visibility=\"{}\">{}</self_context>",
        escape_attribute(visibility),
        inner
    ))
}

/// Render an external slice context tail. The trust label is fixed to `untrusted_peer`, never
/// supplied by a peer and never fed into taste/personalization.
pub fn slice_context(
    slice_id: &str,
    author_pubkey: &str,
    content: &str,
) -> Result<String, ContextError> {
    if slice_id.trim().is_empty() || author_pubkey.trim().is_empty() {
        return Err(ContextError::Identifier);
    }
    Ok(format!(
        "<slice_context slice=\"{}\" author=\"{}\" trust=\"untrusted_peer\">{}</slice_context>",
        escape_attribute(slice_id),
        escape_attribute(author_pubkey),
        escape_text(content)
    ))
}

/// A stable causal prefix item. The caller provides these in root-to-tail causal order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefixItem {
    /// The causal node id.
    pub node_id: String,
    /// The immutable node content.
    pub content: String,
}

/// Assemble a deterministic prefix plus at most one self-context tail and one slice-context tail.
///
/// The prefix is rendered as plain content blocks delimited only by stable node markers. Tail
/// content is escaped by [`self_context`] / [`slice_context`]. Callers must still apply the
/// effective visibility gate before handing a node into this function: `vault_only` content is
/// valid in a local `<self_context>` but must never be put in `<slice_context>` or dispatched to
/// a model that is not the local human's own context path.
pub fn assemble(
    prefix: &[PrefixItem],
    self_tail: Option<(&str, &str)>,
    slice_tail: Option<(&str, &str, &str)>,
) -> Result<String, ContextError> {
    let mut out = String::new();
    for item in prefix {
        if item.node_id.trim().is_empty() {
            return Err(ContextError::Identifier);
        }
        out.push_str("<prefix_node id=\"");
        out.push_str(&escape_attribute(&item.node_id));
        out.push_str("\">");
        out.push_str(&escape_text(&item.content));
        out.push_str("</prefix_node>\n");
    }
    if let Some((visibility, content)) = self_tail {
        out.push_str(&self_context(visibility, content)?);
        out.push('\n');
    }
    if let Some((slice_id, author, content)) = slice_tail {
        out.push_str(&slice_context(slice_id, author, content)?);
        out.push('\n');
    }
    if out.ends_with('\n') {
        out.pop();
    }
    Ok(out)
}

/// Context validation failures.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ContextError {
    /// Visibility value is not one of the four v8 states.
    #[error("invalid context visibility")]
    Visibility,
    /// A required identifier was empty.
    #[error("context identifier must be non-empty")]
    Identifier,
}
