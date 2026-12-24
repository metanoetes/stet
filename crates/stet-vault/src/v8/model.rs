//! Typed v8 model: the fixed vocabulary of `docs/STAGE1_PROPOSAL.md` §1 and the row shapes of
//! its §2.1 DDL.
//!
//! Every vocabulary enum round-trips as its exact SQLite `TEXT` value (`as_str` / `parse` /
//! `Display` / `FromStr`) and serializes in JSON as that same string, so a row read from the
//! vault and a DTO sent over IPC carry one spelling. Parsing an unknown stored value is
//! [`StoreError::InvalidStoredValue`], never a silent fallback.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::store::StoreError;

/// Declares a closed string vocabulary with its SQLite/JSON spelling.
macro_rules! string_enum {
    ($(#[$m:meta])* $name:ident { $( $(#[$v:meta])* $variant:ident => $s:literal ),* $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name { $( $(#[$v])* $variant, )* }

        impl $name {
            /// Every member, in declaration (DDL) order.
            pub const ALL: &'static [$name] = &[ $( $name::$variant, )* ];

            /// The exact SQLite `TEXT` / JSON spelling.
            pub const fn as_str(self) -> &'static str {
                match self { $( $name::$variant => $s, )* }
            }

            /// Parse the exact SQLite/JSON spelling; `None` for anything else.
            pub fn parse(text: &str) -> Option<Self> {
                match text { $( $s => Some($name::$variant), )* _ => None }
            }

            /// Parse a value read back from SQLite, failing closed on an unknown spelling.
            pub fn from_stored(text: &str) -> Result<Self, StoreError> {
                Self::parse(text).ok_or_else(|| {
                    StoreError::InvalidStoredValue(format!(
                        concat!("unknown ", stringify!($name), " `{}`"), text))
                })
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl std::str::FromStr for $name {
            type Err = StoreError;
            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Self::parse(text).ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        concat!("unknown ", stringify!($name), " `{}`"), text))
                })
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                $name::parse(&text).ok_or_else(|| {
                    serde::de::Error::custom(format!(
                        concat!("unknown ", stringify!($name), " `{}`"), text))
                })
            }
        }
    };
}

// Who (or what) authored a node or arrow. Decides the status a write may carry.
string_enum!(
    #[doc = "The author role recorded on every actor, node and arrow (`actors.author_role`)."]
    AuthorRole {
        /// The human author. Only a human action produces `canon`.
        Human => "human",
        /// AI output a human accepted.
        HumanAcceptedAi => "human_accepted_ai",
        /// An automated agent; proposes only.
        Bot => "bot",
        /// A simulated peer; proposes only.
        ProxySim => "proxy_sim",
    }
);

// How an actor's key came to exist (`actors.key_origin`).
string_enum!(
    #[doc = "Key provenance. Root, derived and legacy keys stay distinguishable on every row."]
    KeyOrigin {
        /// The one secp256k1 root behind the BIP-39 recovery phrase.
        RootSecp256k1 => "root_secp256k1",
        /// Deterministic HMAC child of the root seed, linked through `operator_key`.
        DerivedChild => "derived_child",
        /// A v7 actor whose 32-byte key hash was kept verbatim (lowercase hex).
        LegacyHash => "legacy_hash",
        /// A throwaway key for a peer that is simulated or no longer resolvable; carries no
        /// operator link and is never a signing identity.
        EphemeralGhost => "ephemeral_ghost",
    }
);

// The four node visibility states. Effective visibility also inherits from ancestors; see
// [`crate::v8::schema`] for the gate base.
string_enum!(
    #[doc = "`nodes.visibility`."]
    Visibility {
        /// Publishable.
        Public => "public",
        /// Visible in the vault, not yet publishable (the migration's landing state).
        Staged => "staged",
        /// Exportable only in derived/obfuscated form.
        Obfuscated => "obfuscated",
        /// Never exported; never in an agent-facing DTO.
        VaultOnly => "vault_only",
    }
);

// The nine node kinds (`nodes.kind`).
string_enum!(
    #[doc = "`nodes.kind`."]
    NodeKind {
        /// A user turn.
        TurnUser => "turn_user",
        /// An assistant turn.
        TurnAssistant => "turn_assistant",
        /// An ordinary content block (the migration's landing kind).
        Block => "block",
        /// A span inside a block.
        Span => "span",
        /// One tool invocation record.
        ToolRun => "tool_run",
        /// A snapshot.
        Snapshot => "snapshot",
        /// A gloss over a trace.
        TraceGloss => "trace_gloss",
        /// A concept/meme node (v7 `concept` posts land here).
        Meme => "meme",
        /// A motif.
        Motif => "motif",
    }
);

// The five Arrow roles (`arrows.role`).
string_enum!(
    #[doc = "`arrows.role`."]
    ArrowRole {
        /// `replies_to`, `forks_from`, `merges`.
        Causal => "causal",
        /// `contains`, `span_of`, `member_of`.
        Structural => "structural",
        /// `compiles_from`, `interprets`, `distills`.
        Compilation => "compilation",
        /// The open predicates plus the seven closed associative types.
        Associative => "associative",
        /// `prefers`, `rejects`.
        Preference => "preference",
    }
);

// The standing of an arrow (`arrows.status`). Pruning is a tombstone, never a delete.
string_enum!(
    #[doc = "`arrows.status`."]
    ArrowStatus {
        /// Awaiting a human decision; never model context.
        Proposed => "proposed",
        /// Accepted by a human action.
        Canon => "canon",
        /// Retained tombstone.
        Pruned => "pruned",
    }
);

impl ArrowRole {
    /// The role a type string is valid under, mirroring the `arrows` CHECK; `None` when the
    /// string is neither a core type nor a well-formed `prefix:name` predicate.
    pub fn of(type_str: &str) -> Option<ArrowRole> {
        ArrowType::parse(type_str).and_then(|t| t.role())
    }
}

// The `live_projections.kind` scratchpad block kinds.
string_enum!(
    #[doc = "`live_projections.kind`."]
    ProjectionKind {
        /// A paragraph block.
        Paragraph => "paragraph",
        /// A heading block.
        Heading => "heading",
        /// A code block.
        Code => "code",
    }
);

// Portable human standing assertions (`attestations.standing`).
string_enum!(
    #[doc = "`attestations.standing` (`stet.attestation.v1`)."]
    AttestationStanding {
        /// Human canonization.
        Canon => "canon",
        /// Human pruning tombstone.
        Pruned => "pruned",
        /// Human revocation.
        Revoked => "revoked",
    }
);

/// An Arrow type: one of the 18 core types, or an open `prefix:name` predicate (associative only).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ArrowType {
    /// Causal: this node replies to another.
    RepliesTo,
    /// Causal: forked from.
    ForksFrom,
    /// Causal: merges.
    Merges,
    /// Structural: contains.
    Contains,
    /// Structural: is a span of.
    SpanOf,
    /// Structural: is a member of.
    MemberOf,
    /// Compilation: compiled from.
    CompilesFrom,
    /// Compilation: interprets.
    Interprets,
    /// Compilation: distills.
    Distills,
    /// Associative: tagged with a meme.
    TaggedWith,
    /// Associative: aliases.
    Aliases,
    /// Associative: supports.
    Supports,
    /// Associative: contradicts.
    Contradicts,
    /// Associative: synthesizes.
    Synthesizes,
    /// Associative: abstracts.
    Abstracts,
    /// Associative: supersedes.
    Supersedes,
    /// Preference: prefers.
    Prefers,
    /// Preference: rejects.
    Rejects,
    /// An open `prefix:name` predicate. Valid only under [`ArrowRole::Associative`].
    Namespaced(String),
}

impl ArrowType {
    /// The 18 core types in proposal order.
    pub const CORE: &'static [ArrowType] = &[
        ArrowType::RepliesTo,
        ArrowType::ForksFrom,
        ArrowType::Merges,
        ArrowType::Contains,
        ArrowType::SpanOf,
        ArrowType::MemberOf,
        ArrowType::CompilesFrom,
        ArrowType::Interprets,
        ArrowType::Distills,
        ArrowType::TaggedWith,
        ArrowType::Aliases,
        ArrowType::Supports,
        ArrowType::Contradicts,
        ArrowType::Synthesizes,
        ArrowType::Abstracts,
        ArrowType::Supersedes,
        ArrowType::Prefers,
        ArrowType::Rejects,
    ];

    /// The exact SQLite `TEXT` / JSON spelling.
    pub fn as_str(&self) -> &str {
        match self {
            ArrowType::RepliesTo => "replies_to",
            ArrowType::ForksFrom => "forks_from",
            ArrowType::Merges => "merges",
            ArrowType::Contains => "contains",
            ArrowType::SpanOf => "span_of",
            ArrowType::MemberOf => "member_of",
            ArrowType::CompilesFrom => "compiles_from",
            ArrowType::Interprets => "interprets",
            ArrowType::Distills => "distills",
            ArrowType::TaggedWith => "tagged_with",
            ArrowType::Aliases => "aliases",
            ArrowType::Supports => "supports",
            ArrowType::Contradicts => "contradicts",
            ArrowType::Synthesizes => "synthesizes",
            ArrowType::Abstracts => "abstracts",
            ArrowType::Supersedes => "supersedes",
            ArrowType::Prefers => "prefers",
            ArrowType::Rejects => "rejects",
            ArrowType::Namespaced(name) => name,
        }
    }

    /// The role this type is valid under, mirroring the `arrows` CHECK. A `prefix:name` string
    /// is accepted only if it is a well-formed open predicate.
    pub fn role(&self) -> Option<ArrowRole> {
        let role = match self {
            ArrowType::RepliesTo | ArrowType::ForksFrom | ArrowType::Merges => ArrowRole::Causal,
            ArrowType::Contains | ArrowType::SpanOf | ArrowType::MemberOf => ArrowRole::Structural,
            ArrowType::CompilesFrom | ArrowType::Interprets | ArrowType::Distills => {
                ArrowRole::Compilation
            }
            ArrowType::Prefers | ArrowType::Rejects => ArrowRole::Preference,
            ArrowType::TaggedWith
            | ArrowType::Aliases
            | ArrowType::Supports
            | ArrowType::Contradicts
            | ArrowType::Synthesizes
            | ArrowType::Abstracts
            | ArrowType::Supersedes => ArrowRole::Associative,
            ArrowType::Namespaced(_) => {
                return if is_open_predicate(self.as_str()) {
                    Some(ArrowRole::Associative)
                } else {
                    None
                }
            }
        };
        Some(role)
    }

    /// Parse a stored/caller type string. A core spelling wins over an open predicate.
    pub fn parse(text: &str) -> Option<Self> {
        for core in Self::CORE {
            if core.as_str() == text {
                return Some(core.clone());
            }
        }
        if is_open_predicate(text) {
            return Some(ArrowType::Namespaced(text.to_owned()));
        }
        None
    }

    /// Parse a value read back from SQLite, failing closed.
    pub fn from_stored(text: &str) -> Result<Self, StoreError> {
        Self::parse(text)
            .ok_or_else(|| StoreError::InvalidStoredValue(format!("unknown arrow type `{text}`")))
    }
}

/// The DDL's open-predicate rule: contains `:`, no whitespace, and neither end is a colon.
fn is_open_predicate(text: &str) -> bool {
    text.contains(':')
        && !text.contains(' ')
        && !text.starts_with(':')
        && !text.ends_with(':')
        && !text.trim().is_empty()
}

impl std::fmt::Display for ArrowType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for ArrowType {
    type Err = StoreError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
            .ok_or_else(|| StoreError::InvalidInput(format!("unknown arrow type `{text}`")))
    }
}

impl Serialize for ArrowType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ArrowType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        ArrowType::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown arrow type `{text}`")))
    }
}

/// One row of `actors`. `pubkey` is 64 lowercase hex (x-only secp256k1 for root/derived keys,
/// the kept v7 hash for `legacy_hash`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    /// 64 lowercase hex characters.
    pub pubkey: String,
    /// What this actor may do.
    pub author_role: AuthorRole,
    /// Where its key came from.
    pub key_origin: KeyOrigin,
    /// The operator (root) key a derived or legacy child is linked to.
    pub operator_key: Option<String>,
    /// Display label; `None` only where nothing was ever named.
    pub display_name: Option<String>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// One row of `nodes`. Content and provenance are immutable in the schema.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// Opaque non-empty node id.
    pub id: String,
    /// The node kind.
    pub kind: NodeKind,
    /// Author actor pubkey.
    pub author_pubkey: String,
    /// Author role frozen at creation.
    pub author_role: AuthorRole,
    /// Parent node, if any.
    pub parent_id: Option<String>,
    /// Inclusive start of a span, paired with `span_end`.
    pub span_start: Option<i64>,
    /// Exclusive end of a span.
    pub span_end: Option<i64>,
    /// The immutable text.
    pub content: String,
    /// Own visibility (effective visibility may be stricter through inheritance).
    pub visibility: Visibility,
    /// Earliest publish time, if scheduled.
    pub publish_after: Option<i64>,
    /// JSON object; carries `head_hash`, `heads`, `ui_state` and `legacy` for migrated nodes.
    pub meta_json: String,
    /// Unsigned mutable local UI metadata (`essay`, `title`, `pinned`, `ui_state`, `board`, ...).
    #[serde(default = "default_empty_json_object")]
    pub local_meta_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// BIP-340 signature by the author over the immutable node fields (hex; `None` for v7 rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_sig: Option<String>,
}

fn default_empty_json_object() -> String {
    "{}".to_owned()
}

/// One row of `arrows`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Arrow {
    /// Opaque non-empty arrow id.
    pub id: String,
    /// Source endpoint: a node id or an arrow id.
    pub source_id: String,
    /// Target endpoint: a node id or an arrow id.
    pub target_id: String,
    /// The role.
    pub role: ArrowRole,
    /// The type.
    #[serde(rename = "type")]
    pub arrow_type: ArrowType,
    /// Net votes.
    pub votes: i64,
    /// Field weight; pruned arrows carry exactly `-1.0`.
    pub weight: f64,
    /// Recurrence counter.
    pub canon_hits: i64,
    /// Recurrence counter.
    pub ghost_hits: i64,
    /// Author actor pubkey.
    pub author_pubkey: String,
    /// Standing.
    pub status: ArrowStatus,
    /// Bi-temporal start (Unix ms).
    pub valid_from: i64,
    /// Bi-temporal end, if ended.
    pub valid_until: Option<i64>,
    /// JSON object; carries `rationale` and `legacy` for migrated arrows.
    pub meta_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// BIP-340 signature by the author over the immutable arrow fields (hex; `None` for v7 rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_sig: Option<String>,
}

/// One row of `arrow_witnesses`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrowWitness {
    /// The content node that witnessed the relation.
    pub content_node_id: String,
    /// The witnessed arrow.
    pub arrow_id: String,
    /// Whether the relation survived in that node.
    pub survived: bool,
    /// UTC `YYYY-MM-DD` bucket.
    pub session_day: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// One row of `live_projections`: the only mutable text scratchpad.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveProjection {
    /// Document (node) id.
    pub doc_id: String,
    /// Block id within the document.
    pub block_id: String,
    /// Display/document ordering index within `doc_id`.
    #[serde(default)]
    pub ordinal: i64,
    /// Block kind.
    pub kind: ProjectionKind,
    /// Current text.
    pub content: String,
    /// Canonical head digest of the document this projection reflects.
    pub head_hash: String,
    /// Unix epoch milliseconds.
    pub updated_at: i64,
}

/// One row of `delegations` (`stet.delegation.v1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegation {
    /// Content-addressed 64-hex digest of the unsigned JCS delegation payload.
    pub id: String,
    /// Root human operator 64-hex x-only pubkey.
    pub operator_pubkey: String,
    /// Derived child 64-hex x-only pubkey.
    pub child_pubkey: String,
    /// Authorized proposing role.
    pub author_role: AuthorRole,
    /// Stable derivation label.
    pub label: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// Optional expiry (Unix epoch milliseconds).
    pub expires_at: Option<i64>,
    /// 128-hex BIP-340 signature by `operator_pubkey`.
    pub author_sig: String,
}

/// One row of `attestations` (`stet.attestation.v1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    /// Content-addressed 64-hex digest of the unsigned JCS attestation payload.
    pub id: String,
    /// Target arrow or node id.
    pub target_id: String,
    /// Human root 64-hex x-only pubkey.
    pub author_pubkey: String,
    /// Attested standing (`canon`, `pruned`, `revoked`).
    pub standing: AttestationStanding,
    /// Optional validity end (Unix epoch milliseconds).
    pub valid_until: Option<i64>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// 128-hex BIP-340 signature by `author_pubkey`.
    pub author_sig: String,
}

/// One row of `dpo_pairs`: local preference training pair captured from human resolution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DpoPair {
    pub id: String,
    pub meme_or_node_id: String,
    pub prompt_context: String,
    pub preferred_text: String,
    pub rejected_text: String,
    pub signal_source: String,
    pub weight: f64,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposer_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// Input for a new immutable node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewNode {
    /// Opaque non-empty node id.
    pub id: String,
    /// The node kind.
    pub kind: NodeKind,
    /// Author actor pubkey (64 hex); must exist, and its role is copied onto the node.
    pub author_pubkey: String,
    /// Parent node, if any.
    pub parent_id: Option<String>,
    /// Span bounds; both or neither.
    pub span: Option<(i64, i64)>,
    /// The immutable text.
    pub content: String,
    /// Own visibility.
    pub visibility: Visibility,
    /// Optional publish schedule.
    pub publish_after: Option<i64>,
    /// Automerge heads frontier (canonicalized: sorted, de-duplicated, lowercased).
    pub heads: Vec<String>,
    /// Extra JSON object merged into `meta_json` (must be an object).
    pub meta_json: Option<String>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for a new arrow. The writer validates role/type agreement and both endpoints.
#[derive(Clone, Debug, PartialEq)]
pub struct NewArrow {
    /// Opaque non-empty arrow id.
    pub id: String,
    /// Source endpoint (node or arrow id); must exist.
    pub source_id: String,
    /// Target endpoint (node or arrow id); must exist.
    pub target_id: String,
    /// The role.
    pub role: ArrowRole,
    /// The type; must be valid under `role`.
    pub arrow_type: ArrowType,
    /// Author actor pubkey; must exist.
    pub author_pubkey: String,
    /// The status, written explicitly (never the column default).
    pub status: ArrowStatus,
    /// Optional rationale, stored in `meta_json.rationale`.
    pub rationale: Option<String>,
    /// Extra JSON object merged into `meta_json`.
    pub meta_json: Option<String>,
    /// Bi-temporal start (Unix ms).
    pub valid_from: i64,
    /// Bi-temporal end, if ended.
    pub valid_until: Option<i64>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for upserting one live projection block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewLiveProjection {
    /// Document (node) id; must be a node.
    pub doc_id: String,
    /// Block id within the document.
    pub block_id: String,
    /// Block kind.
    pub kind: ProjectionKind,
    /// Current text.
    pub content: String,
    /// Canonical head digest of the document.
    pub head_hash: String,
    /// Unix epoch milliseconds.
    pub updated_at: i64,
}

/// Input for one witness row (upsert on `(content_node_id, arrow_id)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewArrowWitness {
    /// The content node; must be a node.
    pub content_node_id: String,
    /// The witnessed arrow; must be an arrow.
    pub arrow_id: String,
    /// Whether the relation survived.
    pub survived: bool,
    /// UTC `YYYY-MM-DD` bucket.
    pub session_day: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// The canonical head identity of a document (proposal §2.2).
///
/// `heads` is sorted, de-duplicated and lowercased. `head_hash` is
/// `SHA-256(UTF-8(heads.join("\n") + "\n"))` as 64 lowercase hex, or `""` when there are no
/// heads. One function computes it for the migration and for every later write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalHeads {
    /// Sorted, de-duplicated, lowercased head hashes.
    pub heads: Vec<String>,
    /// The stable digest; `""` when `heads` is empty.
    pub head_hash: String,
    /// Heads that were not 64 lowercase hex after lowercasing (kept, but counted).
    pub non_hex_heads: usize,
}

/// Compute the canonical head identity (proposal §2.2).
pub fn canonical_heads(heads: &[String]) -> CanonicalHeads {
    use sha2::{Digest, Sha256};
    let mut sorted: Vec<String> = heads
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    sorted.sort();
    sorted.dedup();
    sorted.retain(|h| !h.is_empty());
    let non_hex_heads = sorted.iter().filter(|h| !is_hex64(h)).count();
    let head_hash = if sorted.is_empty() {
        String::new()
    } else {
        let mut hasher = Sha256::new();
        hasher.update(sorted.join("\n"));
        hasher.update(b"\n");
        hex::encode(hasher.finalize())
    };
    CanonicalHeads {
        heads: sorted,
        head_hash,
        non_hex_heads,
    }
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocabulary_round_trips_through_json_and_text() {
        for role in AuthorRole::ALL {
            let json = serde_json::to_string(&role).unwrap();
            assert_eq!(json, format!("\"{}\"", role.as_str()));
            assert_eq!(serde_json::from_str::<AuthorRole>(&json).unwrap(), *role);
        }
        assert!(AuthorRole::parse("Human").is_none());
        let open = ArrowType::parse("recipe:late").expect("prefix:name is an open predicate");
        assert_eq!(open, ArrowType::Namespaced("recipe:late".into()));
        assert_eq!(open.role(), Some(ArrowRole::Associative));
        assert!(
            ArrowType::parse("replies to").is_none(),
            "core types are not open predicates"
        );
        assert!(ArrowType::parse("a b:c").is_none(), "whitespace refused");
        assert!(ArrowType::parse(":abc").is_none() && ArrowType::parse("abc:").is_none());
    }

    #[test]
    fn core_type_roles_match_the_ddl() {
        for ty in ArrowType::CORE {
            let role = ty.role().expect("core type has a role");
            assert_eq!(ArrowRole::of(ty.as_str()), Some(role), "{}", ty);
        }
    }

    #[test]
    fn head_identity_is_order_and_duplicate_insensitive() {
        let a = canonical_heads(&["B".repeat(32).to_string(), "a".repeat(32)]);
        let b = canonical_heads(&["a".repeat(32), "b".repeat(32), "a".repeat(32)]);
        assert_eq!(a, b);
        assert_eq!(a.heads.len(), 2);
        assert_eq!(a.head_hash.len(), 64);
        assert_eq!(canonical_heads(&[]).head_hash, "");
        assert_eq!(canonical_heads(&["nothex".into()]).non_hex_heads, 1);
    }
}
