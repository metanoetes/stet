//! Plain data types crossing the store boundary.
//!
//! Public keys are fixed-width `[u8; 32]` values here and are stored as 32-byte BLOBs. Text JSON
//! surfaces (heads, attribution, pulse payloads, DiffSnapshot) stay as strings so byte-for-byte
//! round-trips are visible to tests and hosts.

use super::error::StoreError;

/// Whether an actor is a human or a bot. The store always reads this from the `actors` row; it
/// never accepts a caller-supplied kind for an authorization decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActorKind {
    /// The author.
    Human,
    /// An agent child; may create posts, margin cards (later WPs), and proposed edges only.
    Bot,
}

impl ActorKind {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            ActorKind::Human => "human",
            ActorKind::Bot => "bot",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "human" => Ok(ActorKind::Human),
            "bot" => Ok(ActorKind::Bot),
            other => Err(StoreError::InvalidStoredValue(format!(
                "actor kind {other:?}"
            ))),
        }
    }
}

/// Post visibility from the locked `posts.visibility` CHECK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    /// Canonical, visible conversation text.
    Canon,
    /// Open for discussion.
    Open,
    /// Presentation collapsed.
    Collapsed,
    /// Body hidden; row retained so children do not orphan.
    Pruned,
}

impl Visibility {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Visibility::Canon => "canon",
            Visibility::Open => "open",
            Visibility::Collapsed => "collapsed",
            Visibility::Pruned => "pruned",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "canon" => Ok(Visibility::Canon),
            "open" => Ok(Visibility::Open),
            "collapsed" => Ok(Visibility::Collapsed),
            "pruned" => Ok(Visibility::Pruned),
            other => Err(StoreError::InvalidStoredValue(format!(
                "visibility {other:?}"
            ))),
        }
    }
}

/// Status of an associative `post_edges` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeStatus {
    /// Awaiting a human decision; never model context.
    Proposed,
    /// Canonized by a human.
    Canon,
    /// Pruned; never model context.
    Pruned,
}

impl EdgeStatus {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            EdgeStatus::Proposed => "proposed",
            EdgeStatus::Canon => "canon",
            EdgeStatus::Pruned => "pruned",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "proposed" => Ok(EdgeStatus::Proposed),
            "canon" => Ok(EdgeStatus::Canon),
            "pruned" => Ok(EdgeStatus::Pruned),
            other => Err(StoreError::InvalidStoredValue(format!(
                "edge status {other:?}"
            ))),
        }
    }
}

/// Post role from the v6 `posts.role` CHECK.
///
/// Every post is a node in the `subtag_of` filing DAG; the role is the facet that keeps concept,
/// DSH message, and skill posts apart from ordinary claims. The store only reads it back this
/// slice; `create_post` writes the `Post` default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostRole {
    /// An ordinary claim or document post.
    Post,
    /// A short concept post that other posts are filed under.
    Concept,
    /// The user's turn, imported from DSH.
    DshPrompt,
    /// The model's turn, imported from DSH.
    DshResponse,
    /// A skill card pointing at a real `SKILL.md`.
    Skill,
}

impl PostRole {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            PostRole::Post => "post",
            PostRole::Concept => "concept",
            PostRole::DshPrompt => "dsh_prompt",
            PostRole::DshResponse => "dsh_response",
            PostRole::Skill => "skill",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "post" => Ok(PostRole::Post),
            "concept" => Ok(PostRole::Concept),
            "dsh_prompt" => Ok(PostRole::DshPrompt),
            "dsh_response" => Ok(PostRole::DshResponse),
            "skill" => Ok(PostRole::Skill),
            other => Err(StoreError::InvalidStoredValue(format!(
                "post role {other:?}"
            ))),
        }
    }
}

/// Projected node kind from the locked `post_nodes.kind` CHECK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// A blank-line-delimited paragraph.
    Paragraph,
    /// An ATX heading.
    Heading,
}

impl NodeKind {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            NodeKind::Paragraph => "paragraph",
            NodeKind::Heading => "heading",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "paragraph" => Ok(NodeKind::Paragraph),
            "heading" => Ok(NodeKind::Heading),
            other => Err(StoreError::InvalidStoredValue(format!(
                "node kind {other:?}"
            ))),
        }
    }
}

/// Why the deterministic burst analyzer closed a burst.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Strict pause boundary.
    Pause,
    /// Event moved to another node.
    NodeJump,
    /// Paragraph split / ATX heading change.
    Enter,
    /// Block paste.
    Paste,
    /// Layer-1 delete over the threshold.
    BigDelete,
    /// Explicit undo.
    Undo,
    /// Accepted or dismissed AI card.
    AiResolution,
}

impl CloseReason {
    /// The locked TEXT value.
    pub const fn as_str(self) -> &'static str {
        match self {
            CloseReason::Pause => "pause",
            CloseReason::NodeJump => "node_jump",
            CloseReason::Enter => "enter",
            CloseReason::Paste => "paste",
            CloseReason::BigDelete => "big_delete",
            CloseReason::Undo => "undo",
            CloseReason::AiResolution => "ai_resolution",
        }
    }

    /// Parse a locked TEXT value.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "pause" => Ok(CloseReason::Pause),
            "node_jump" => Ok(CloseReason::NodeJump),
            "enter" => Ok(CloseReason::Enter),
            "paste" => Ok(CloseReason::Paste),
            "big_delete" => Ok(CloseReason::BigDelete),
            "undo" => Ok(CloseReason::Undo),
            "ai_resolution" => Ok(CloseReason::AiResolution),
            other => Err(StoreError::InvalidStoredValue(format!(
                "close reason {other:?}"
            ))),
        }
    }
}

/// Input for `create_actor`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewActor {
    /// 32-byte x-only secp256k1 public key.
    pub pubkey: [u8; 32],
    /// Human or bot.
    pub kind: ActorKind,
    /// Non-empty display label.
    pub label: String,
    /// Required for a bot; optional for a human. Must reference an existing actor.
    pub parent_pubkey: Option<[u8; 32]>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// A stored actor row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    /// 32-byte public key.
    pub pubkey: [u8; 32],
    /// Human or bot.
    pub kind: ActorKind,
    /// Display label.
    pub label: String,
    /// Parent actor, if any.
    pub parent_pubkey: Option<[u8; 32]>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for `create_post`.
///
/// The v6 facet columns (`role`, `canonical_key`, `data_json`, `source_ref`, `source_meta_json`)
/// take their schema defaults here (`post`, NULL, `{}`, NULL, `{}`); they are read back on [`Post`].
/// A dedicated metadata setter arrives with the DSH turn-import slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPost {
    /// Opaque non-empty post id.
    pub post_id: String,
    /// Causal parent (`None` for a root).
    pub parent_post_id: Option<String>,
    /// Author actor; must already exist.
    pub author_pubkey: [u8; 32],
    /// Non-empty board label.
    pub board: String,
    /// Locked visibility enum.
    pub visibility: Visibility,
    /// Recursive privacy guardrail (blocks export for this post and every descendant).
    pub vault_only: bool,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// A stored post row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Post {
    /// Opaque post id.
    pub post_id: String,
    /// Causal parent, if any.
    pub parent_post_id: Option<String>,
    /// Author public key.
    pub author_pubkey: [u8; 32],
    /// Board label.
    pub board: String,
    /// Visibility.
    pub visibility: Visibility,
    /// Recursive privacy guardrail.
    pub vault_only: bool,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// The v6 role facet (`post` for everything created through `create_post`).
    pub role: PostRole,
    /// Normalised concept label; unique among non-pruned `concept` posts when set.
    pub canonical_key: Option<String>,
    /// JSON object with post-local metadata (skill path/hash, import details, ...).
    pub data_json: String,
    /// Stable external origin (`dsh:v1:<session>:t<turn>:prompt|response`, ...); unique when set.
    pub source_ref: Option<String>,
    /// JSON object describing the origin (session id, fork parent, ...).
    pub source_meta_json: String,
}

/// Input for `create_edge`.
///
/// `status` is a request, not an authorization: the store looks up the author's `actors.kind`.
/// `None` becomes `canon` for a human and `proposed` for a bot. A bot requesting any other status
/// is rejected.
///
/// `anchor_node_id` must be `None` or a non-empty node id; `data_json` must serialise as a JSON
/// object (`"{}"` when there is no evidence). Both are enforced by the `post_edges` CHECKs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEdge {
    /// Opaque non-empty edge id.
    pub edge_id: String,
    /// Source post.
    pub source_post_id: String,
    /// Target post (may equal a post already reachable in the associative graph; cycles allowed).
    pub target_post_id: String,
    /// Free-form edge type (1..=64 trimmed characters).
    pub edge_type: String,
    /// Authenticated edge author; its stored `kind` decides the allowed statuses.
    pub author_pubkey: [u8; 32],
    /// Why the link exists; may be empty.
    pub rationale: String,
    /// Requested status, or `None` for the role default described above.
    pub status: Option<EdgeStatus>,
    /// Source-side node the Arrow is anchored to, if any. No foreign key: node rows are rewritten.
    pub anchor_node_id: Option<String>,
    /// JSON object with the Arrow's evidence (quote, hash, confidence, recipe, ...).
    pub data_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// A stored associative edge row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostEdge {
    /// Opaque edge id.
    pub edge_id: String,
    /// Source post.
    pub source_post_id: String,
    /// Target post.
    pub target_post_id: String,
    /// Edge type.
    pub edge_type: String,
    /// Author public key.
    pub author_pubkey: [u8; 32],
    /// Rationale; may be empty.
    pub rationale: String,
    /// Current status.
    pub status: EdgeStatus,
    /// Source-side node anchor, if any.
    pub anchor_node_id: Option<String>,
    /// JSON object with the Arrow's evidence.
    pub data_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Aggregate votes on one Arrow, from one viewer's perspective.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EdgeVoteTally {
    /// Number of +1 votes.
    pub up: i64,
    /// Number of -1 votes.
    pub down: i64,
    /// `up - down`.
    pub score: i64,
    /// The viewer's own vote (`-1`, `0`, or `1`).
    pub mine: i64,
}

/// Aggregate clickthroughs on one Arrow.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EdgeWalkTally {
    /// Walks following the edge from source to target.
    pub outbound: i64,
    /// Walks following the edge from target to source.
    pub inbound: i64,
    /// All walks on this edge.
    pub total: i64,
}

/// One projected node in an append-change input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeInput {
    /// Persistent Automerge node anchor (non-empty).
    pub node_id: String,
    /// Zero-based ordinal among the post's nodes.
    pub ordinal: i64,
    /// Paragraph or heading.
    pub kind: NodeKind,
    /// Current projected text.
    pub text: String,
    /// Provenance spans JSON; must be valid JSON and round-trips as text.
    pub attribution_json: String,
}

/// A stored `post_nodes` projection row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostNode {
    /// The post this projection belongs to.
    pub post_id: String,
    /// Persistent Automerge node anchor.
    pub node_id: String,
    /// Zero-based ordinal.
    pub ordinal: i64,
    /// Paragraph or heading.
    pub kind: NodeKind,
    /// Current projected text.
    pub text: String,
    /// Provenance spans JSON.
    pub attribution_json: String,
    /// The change that wrote this projection.
    pub tx_id: i64,
}

/// Input for `append_change`.
///
/// `base_tx_id` is the staleness anchor: `Some(n)` demands that the post's current `MAX(tx_id)` is
/// exactly `n`; `None` demands that the post has no changes yet. The check runs inside the write
/// transaction. Any mismatch is [`StoreError::StaleBase`]; no stale flag is stored.
///
/// `nodes: None` leaves `post_nodes` untouched. `nodes: Some(list)` replaces the post's complete
/// node projection with `list` in the same transaction (so deleted nodes disappear).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewChange {
    /// Post receiving the change.
    pub post_id: String,
    /// Author; must be a stored human actor.
    pub author_pubkey: [u8; 32],
    /// 32-byte Automerge change hash supplied by the caller.
    pub change_hash: [u8; 32],
    /// Canonical heads frontier after this change; serialized to a JSON array.
    pub heads: Vec<String>,
    /// Opaque Automerge change bytes (non-empty).
    pub change_bytes: Vec<u8>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
    /// Expected `MAX(tx_id)` before this change; `None` means no existing changes for the post.
    pub base_tx_id: Option<i64>,
    /// Optional complete replacement of the post's node projection.
    pub nodes: Option<Vec<NodeInput>>,
}

/// A stored append-only `post_changes` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostChange {
    /// Monotonic committed transaction id.
    pub tx_id: i64,
    /// Post receiving the change.
    pub post_id: String,
    /// Human author.
    pub author_pubkey: [u8; 32],
    /// 32-byte change hash.
    pub change_hash: [u8; 32],
    /// Canonical heads frontier as the stored JSON array text.
    pub heads_json: String,
    /// Opaque Automerge change bytes.
    pub change_bytes: Vec<u8>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for `store_snapshot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSnapshot {
    /// Post being compacted.
    pub post_id: String,
    /// The change this snapshot covers; must belong to `post_id`.
    pub tx_id: i64,
    /// Opaque snapshot bytes (non-empty).
    pub bytes: Vec<u8>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// A stored `post_snapshots` row. Change rows remain the lossless authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostSnapshot {
    /// Post being compacted.
    pub post_id: String,
    /// The change this snapshot covers.
    pub tx_id: i64,
    /// Opaque snapshot bytes.
    pub bytes: Vec<u8>,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for `ingest_pulse_batch`.
///
/// The payload is the canonical `stet.pulse.batch.v1` JSON object from `docs/PULSE_SCHEMA.md`.
/// `session_id`, `batch_seq`, and `schema` columns are derived from the validated payload;
/// `doc_id` must equal `post_id`. The payload text is stored byte-for-byte as supplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPulseBatch {
    /// The post (and `doc_id`) this batch belongs to.
    pub post_id: String,
    /// Canonical L0 batch JSON text.
    pub payload: String,
    /// Unix epoch milliseconds when the vault received it.
    pub received_at: i64,
}

/// A stored `pulse_batches` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PulseBatchRow {
    /// Store-assigned batch id.
    pub batch_id: i64,
    /// Post the batch belongs to.
    pub post_id: String,
    /// Session id from the payload.
    pub session_id: String,
    /// Batch sequence from the payload.
    pub batch_seq: i64,
    /// Schema string (always `stet.pulse.batch.v1`).
    pub schema: String,
    /// Exact canonical payload text supplied to the store.
    pub payload: String,
    /// Unix epoch milliseconds.
    pub received_at: i64,
}

/// Input for `insert_burst`.
///
/// The redundant columns are checked against the same fields in `snapshot_json` before insert.
/// `burst_id` is assigned and injected into the stored snapshot object by the store (the pure
/// analyzer does not receive it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewBurst {
    /// Post the burst belongs to.
    pub post_id: String,
    /// Persistent node anchor.
    pub node_id: String,
    /// First change transaction in the burst.
    pub tx_first: i64,
    /// Last change transaction in the burst.
    pub tx_last: i64,
    /// First event timestamp (microseconds, monotonic session clock).
    pub t_start_hw_us: i64,
    /// Last event timestamp (microseconds).
    pub t_end_hw_us: i64,
    /// Deterministic closing reason.
    pub close_reason: CloseReason,
    /// High-friction verdict; must match the snapshot JSON boolean.
    pub high_friction: bool,
    /// Full immutable `stet.burst.v1` DiffSnapshot JSON (without a trusted `burst_id`).
    pub snapshot_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// A stored immutable `bursts` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BurstRow {
    /// Store-assigned burst id, also present in `snapshot_json`.
    pub burst_id: i64,
    /// Post the burst belongs to.
    pub post_id: String,
    /// Persistent node anchor.
    pub node_id: String,
    /// First change transaction in the burst.
    pub tx_first: i64,
    /// Last change transaction in the burst.
    pub tx_last: i64,
    /// First event timestamp (microseconds).
    pub t_start_hw_us: i64,
    /// Last event timestamp (microseconds).
    pub t_end_hw_us: i64,
    /// Deterministic closing reason.
    pub close_reason: CloseReason,
    /// High-friction verdict.
    pub high_friction: bool,
    /// Stored DiffSnapshot JSON, including the store-injected `burst_id`.
    pub snapshot_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Everything needed to rebuild a post: the latest snapshot (if any), changes after it, and the
/// current node projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedPost {
    /// The post row.
    pub post: Post,
    /// The latest stored snapshot, if any.
    pub snapshot: Option<PostSnapshot>,
    /// Changes with `tx_id` strictly greater than the snapshot's `tx_id`, ascending.
    pub changes: Vec<PostChange>,
    /// Current node projection, ascending by ordinal.
    pub nodes: Vec<PostNode>,
}

/// Lifecycle of one Active Mode margin-card row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarginCardStatus {
    /// A bot-authored proposal that has not been answered.
    Proposed,
    /// A human accepted the card and produced the linked post change.
    Accepted,
    /// A human accepted an edited version and produced the linked post change.
    Modified,
    /// A human dismissed the card; no text change was applied.
    Dismissed,
}

impl MarginCardStatus {
    /// The locked database value.
    pub const fn as_str(self) -> &'static str {
        match self {
            MarginCardStatus::Proposed => "proposed",
            MarginCardStatus::Accepted => "accepted",
            MarginCardStatus::Modified => "modified",
            MarginCardStatus::Dismissed => "dismissed",
        }
    }

    /// Parse a valid status for a stored card.
    pub fn parse(value: &str) -> Result<Self, StoreError> {
        match value {
            "proposed" => Ok(MarginCardStatus::Proposed),
            "accepted" => Ok(MarginCardStatus::Accepted),
            "modified" => Ok(MarginCardStatus::Modified),
            "dismissed" => Ok(MarginCardStatus::Dismissed),
            other => Err(StoreError::InvalidStoredValue(format!(
                "margin card status {other:?}"
            ))),
        }
    }
}

/// Input for `add_margin_card`. Cards never carry a body-change write; the store only records a
/// reviewable proposal row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMarginCard {
    /// Stable card id.
    pub card_id: String,
    /// Post this card is about.
    pub post_id: String,
    /// The one node the card targets.
    pub target_node_id: String,
    /// Bot author pubkey; must be a stored bot actor.
    pub author_pubkey: [u8; 32],
    /// Winning recipe name (`undo_fork`, ..., `stall_bridge`).
    pub recipe: String,
    /// `comment` or `inline_edit`.
    pub kind: String,
    /// At most two sentences.
    pub body: String,
    /// Required for inline edits; forbidden for comments.
    pub diff_from: Option<String>,
    /// Required for inline edits; forbidden for comments.
    pub diff_to: Option<String>,
    /// One-line rationale.
    pub rationale: String,
    /// Valid JSON evidence object (lineage ids / burst ids).
    pub evidence_json: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Input for atomically accepting or modifying a proposed inline-edit margin card.
///
/// The store derives the new node projection and both `Accepted` / `Modified` resolution fields in
/// the same transaction as the change insert. `change_hash` / `heads` / `change_bytes` describe the
/// caller's new synthesized change record; `now_ms` becomes both the change `created_at` and the
/// card `resolved_at`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyMarginCard {
    /// Proposed inline-edit card being resolved.
    pub card_id: String,
    /// Human resolver and author of the resulting change.
    pub actor_pubkey: [u8; 32],
    /// Human-chosen replacement text for the target node.
    pub replacement_text: String,
    /// 32-byte change hash for the new post change.
    pub change_hash: [u8; 32],
    /// Canonical heads frontier after this change.
    pub heads: Vec<String>,
    /// Opaque change bytes for the new post change.
    pub change_bytes: Vec<u8>,
    /// Unix epoch milliseconds for the change and card resolution.
    pub now_ms: i64,
}

/// A stored Active Mode margin card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarginCard {
    /// Stable card id.
    pub card_id: String,
    /// Post this card is about.
    pub post_id: String,
    /// Target node id.
    pub target_node_id: String,
    /// Bot author pubkey.
    pub author_pubkey: [u8; 32],
    /// Winning recipe name.
    pub recipe: String,
    /// `comment` or `inline_edit`.
    pub kind: String,
    /// Card body.
    pub body: String,
    /// Proposed diff source for inline edits.
    pub diff_from: Option<String>,
    /// Proposed diff result for inline edits.
    pub diff_to: Option<String>,
    /// One-line rationale.
    pub rationale: String,
    /// Evidence object JSON.
    pub evidence_json: String,
    /// Lifecycle state.
    pub status: MarginCardStatus,
    /// Creation time.
    pub created_at: i64,
    /// Resolution time, if resolved.
    pub resolved_at: Option<i64>,
    /// Human resolver pubkey, if resolved.
    pub resolved_by: Option<[u8; 32]>,
    /// Resulting post change for accepted/modified cards.
    pub resolution_tx_id: Option<i64>,
}
