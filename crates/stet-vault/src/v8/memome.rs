//! Epigenetic memome binding flags (`v8_memome_flags`) and in-graph unread salience inbox
//! (`v8_inbox_markers`) for Stet's subconscious Markov crawlers.
//!
//! Incorporates mechanistic chromatin & gene-regulation transfers:
//! - **Five orthogonal functional marks (`FlagMarkKind`):**
//!   - `accessibility`: euchromatin (`promote`) vs. heterochromatin (`inhibit`); dark-matter
//!     0-degree nodes default to low baseline (`0.05`) for non-pioneer species until `pioneer`
//!     opens them.
//!   - `affinity`: species-specific recruitment/repulsion with strict **Human Epistasis** (if a
//!     human inhibits a target, automated `promote` flags can never raise affinity above the human
//!     ceiling; if a human promotes a target, automated soft `inhibit` cannot push below `1.0`).
//!   - `insulator`: CTCF-style TAD boundary wall attenuating *cross-boundary patch extrusion*
//!     through noisy super-hubs or filename `#meme`s without blinding crawlers to the node itself.
//!   - `poised`: bivalent unresolved tension mark (`H3K4me3+H3K27me3`) keeping `logician` /
//!     `chiasma` attentive and shielding real tensions from inbox habituation fade-out.
//!   - `refractory`: post-visit exponential self-avoidance cooldown (`2^(-dt / half_life_ms)`).
//! - **Exosome silencing & epoch-aware dedup on `v8_inbox_markers`:**
//!   - Dismissing a crawler finding deletes its mutable anchor arrows cleanly, prunes the
//!     immutable `TraceGloss` from search (`local_meta_json.ui_state = 'pruned'` + purge from
//!     `nodes_vec` / `nodes_semantic_vec`), and plants an inhibitory binding cooldown.
//!   - Findings deduplicate against active markers unconditionally, and against dismissed findings
//!     only while the neighborhood `evidence_hash` is unchanged or an inhibitory cooldown holds.
//!   - Habituation-weighted surfacing prevents one high-salience unread item from starving newer
//!     findings.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Transaction};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

use crate::store::StoreError;

use super::model::{
    ArrowRole, ArrowStatus, ArrowType, AttestationStanding, AuthorRole, NewArrow, NewNode,
    NodeKind, Visibility,
};
use super::protocol::{insert_root_attestation_in_tx, upsert_witness_if_source_node_in_tx};
use super::retrieval::{ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS, READABLE_PREDICATE};
use super::{
    arrow_endpoint_exists_in_tx, arrow_in_tx, delete_arrow_in_tx, endpoint_is_non_vault_only_in,
    ensure_derived_actor_in_tx, insert_arrow_returning_id_in_tx, insert_node_with_local_meta_in_tx,
    now_ms, root_seed, schema, DeleteArrowRequest, Vault,
};

/// Human `inhibit` flags at or above this strength hard-silence crawler binding (`affinity = 0.0`).
pub const HARD_INHIBIT_STRENGTH: f64 = 5.0;
/// Maximum combined epigenetic promotion multiplier applied to a single target.
pub const MAX_BINDING_MULTIPLIER: f64 = 16.0;
/// Minimum non-zero damped binding multiplier for soft inhibitory flags.
pub const MIN_SOFT_BINDING_MULTIPLIER: f64 = 0.02;
/// Default accessibility baseline for 0-degree dark-matter nodes for non-`pioneer` species.
pub const DARK_MATTER_ACCESSIBILITY_BASELINE: f64 = 0.05;
/// Default inhibitory cooldown placed when the human dismisses a crawler finding (30 days).
pub const DISMISS_INHIBIT_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
/// Default brief promoter scent placed on neighbors when the human promotes a finding (7 days).
pub const PROMOTE_SCENT_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1_000;
/// Unread burst cap per anchor to prevent immutable `TraceGloss` bloat.
pub const MAX_UNREAD_PER_ANCHOR: usize = 3;
/// Unread burst cap per crawler species.
pub const MAX_UNREAD_PER_SPECIES: usize = 25;
/// Habituation age half-life for surfaced inbox items (14 days).
const INBOX_AGE_HALF_LIFE_MS: f64 = 14.0 * 24.0 * 60.0 * 60.0 * 1_000.0;

/// Namespaced associative predicates used by crawlers to anchor findings into the memome.
pub const PRED_FLAGS_LOGIC: &str = "stet:flags_logic";
pub const PRED_UNEXPLORED_BRIDGE: &str = "stet:unexplored_bridge";
pub const PRED_GRAPH_ANOMALY: &str = "stet:graph_anomaly";
pub const PRED_FORGOTTEN_THREAD: &str = "stet:forgotten_thread";
pub const PRED_CHINESE_GLOSS: &str = "stet:chinese_gloss";
pub const PRED_CUSTOM_FINDING_PREFIX: &str = "stet:finding_";

/// True when an arrow type is one of the crawler in-graph inbox anchor predicates.
pub fn is_crawler_anchor_type(arrow_type: &ArrowType) -> bool {
    matches!(
        arrow_type,
        ArrowType::Namespaced(name)
            if matches!(
                name.as_str(),
                PRED_FLAGS_LOGIC
                    | PRED_UNEXPLORED_BRIDGE
                    | PRED_GRAPH_ANOMALY
                    | PRED_FORGOTTEN_THREAD
                    | PRED_CHINESE_GLOSS
            ) || name.starts_with(PRED_CUSTOM_FINDING_PREFIX)
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagMarkKind {
    /// Global chromatin openness (`promote` opens dark-matter heterochromatin; `inhibit` silences).
    Accessibility,
    /// Species-specific transcription-factor recruitment or repulsion.
    #[default]
    Affinity,
    /// CTCF TAD boundary: damps cross-boundary patch extrusion through this target without
    /// blinding crawlers to the target itself.
    Insulator,
    /// Bivalent unresolved tension mark (`H3K4me3+H3K27me3`): keeps `logician`/`chiasma` attentive.
    Poised,
    /// Post-visit self-avoidance refractory cooldown (`2^(-dt / half_life_ms)`).
    Refractory,
}

impl FlagMarkKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accessibility => "accessibility",
            Self::Affinity => "affinity",
            Self::Insulator => "insulator",
            Self::Poised => "poised",
            Self::Refractory => "refractory",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "accessibility" | "open" | "chromatin" => Some(Self::Accessibility),
            "affinity" | "" => Some(Self::Affinity),
            "insulator" | "ctcf" | "wall" | "boundary" => Some(Self::Insulator),
            "poised" | "bivalent" | "tension" => Some(Self::Poised),
            "refractory" | "cooldown" => Some(Self::Refractory),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagPolarity {
    Promote,
    Inhibit,
}

impl FlagPolarity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::Inhibit => "inhibit",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "promote" | "+" | "open" | "hot" => Some(Self::Promote),
            "inhibit" | "-" | "silence" | "cool" | "mute" => Some(Self::Inhibit),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagSource {
    Human,
    Crawler,
    System,
}

impl FlagSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Crawler => "crawler",
            Self::System => "system",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "human" => Some(Self::Human),
            "crawler" => Some(Self::Crawler),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FindingKind {
    LogicIssue,
    UnexploredRelation,
    GraphAnomaly,
    ForgottenThread,
    ChineseGloss,
    Custom(String),
}

impl FindingKind {
    pub fn as_str(&self) -> &str {
        match self {
            Self::LogicIssue => "logic_issue",
            Self::UnexploredRelation => "unexplored_relation",
            Self::GraphAnomaly => "graph_anomaly",
            Self::ForgottenThread => "forgotten_thread",
            Self::ChineseGloss => "chinese_gloss",
            Self::Custom(slug) => slug.as_str(),
        }
    }

    pub fn anchor_predicate(&self) -> Cow<'static, str> {
        match self {
            Self::LogicIssue => Cow::Borrowed(PRED_FLAGS_LOGIC),
            Self::UnexploredRelation => Cow::Borrowed(PRED_UNEXPLORED_BRIDGE),
            Self::GraphAnomaly => Cow::Borrowed(PRED_GRAPH_ANOMALY),
            Self::ForgottenThread => Cow::Borrowed(PRED_FORGOTTEN_THREAD),
            Self::ChineseGloss => Cow::Borrowed(PRED_CHINESE_GLOSS),
            Self::Custom(slug) => Cow::Owned(format!("{PRED_CUSTOM_FINDING_PREFIX}{slug}")),
        }
    }

    pub fn is_valid_slug(raw: &str) -> bool {
        let bytes = raw.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 64
            && bytes[0].is_ascii_lowercase()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase();
        match norm.as_str() {
            "logic_issue" | "logic" => Some(Self::LogicIssue),
            "unexplored_relation" | "bridge" | "chiasma" | "unexplored" => {
                Some(Self::UnexploredRelation)
            }
            "graph_anomaly" | "anomaly" | "hygiene" => Some(Self::GraphAnomaly),
            "forgotten_thread" | "forgotten" | "sediment" | "aji" => Some(Self::ForgottenThread),
            "chinese_gloss" | "wen" | "gloss" => Some(Self::ChineseGloss),
            other if Self::is_valid_slug(other) => Some(Self::Custom(other.to_owned())),
            _ => None,
        }
    }
}

impl Serialize for FindingKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for FindingKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).ok_or_else(|| {
            de::Error::custom(format!(
                "invalid finding_kind `{raw}` (expected built-in kind or slug `[a-z][a-z0-9_-]{{0,63}}`)"
            ))
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxState {
    Unread,
    Surfaced,
    Acknowledged,
    Promoted,
    Dismissed,
}

impl InboxState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unread => "unread",
            Self::Surfaced => "surfaced",
            Self::Acknowledged => "acknowledged",
            Self::Promoted => "promoted",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "unread" => Some(Self::Unread),
            "surfaced" => Some(Self::Surfaced),
            "acknowledged" | "ack" | "read" => Some(Self::Acknowledged),
            "promoted" => Some(Self::Promoted),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxAction {
    Acknowledge,
    Promote,
    Dismiss,
}

impl InboxAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Acknowledge => "acknowledge",
            Self::Promote => "promote",
            Self::Dismiss => "dismiss",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "acknowledge" | "ack" | "read" => Some(Self::Acknowledge),
            "promote" | "accept" => Some(Self::Promote),
            "dismiss" | "reject" | "mute" => Some(Self::Dismiss),
            _ => None,
        }
    }
}

/// One stored epigenetic binding flag on a memome node, `#meme`, `motif`, or `arrow`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemomeFlag {
    pub id: String,
    pub target_id: String,
    pub species: String,
    pub mark_kind: FlagMarkKind,
    pub polarity: FlagPolarity,
    pub strength: f64,
    pub source: FlagSource,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_life_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Resolved per-target epigenetic regulatory profile for one crawler species at a timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedBindingProfile {
    /// Seed & landing multiplier in `[0.0, 16.0]` (`0.0` = hard human silence).
    pub binding_mult: f64,
    /// Cross-boundary patch-extrusion pass-through in `[0.0, 1.0]` (`0.0` = hard CTCF wall).
    pub insulator_pass: f64,
    /// Active bivalent unresolved tension mark (`H3K4me3+H3K27me3`).
    pub is_poised: bool,
    /// Current refractory attenuation in `(0.0, 1.0]`.
    pub refractory: f64,
    /// True if an active `Human` `Promote` flag sits on this target.
    pub human_promoted: bool,
    /// True if an active `Human` `Inhibit` flag sits on this target.
    pub human_inhibited: bool,
}

impl Default for ResolvedBindingProfile {
    fn default() -> Self {
        Self {
            binding_mult: 1.0,
            insulator_pass: 1.0,
            is_poised: false,
            refractory: 1.0,
            human_promoted: false,
            human_inhibited: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetMemomeFlagRequest {
    pub target_id: String,
    /// Crawler species selector (`"*"` for all species, or e.g. `"pioneer"`, `"logician"`, `"chiasma"`).
    #[serde(default)]
    pub species: Option<String>,
    /// Functional chromatin mark kind (default `affinity`).
    #[serde(default)]
    pub mark_kind: Option<FlagMarkKind>,
    pub polarity: FlagPolarity,
    /// Magnitude in `(0.0, 10.0]` (default `1.0`; human `inhibit` >= `5.0` hard-silences).
    #[serde(default)]
    pub strength: Option<f64>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Optional first-order exponential decay half-life in milliseconds.
    #[serde(default)]
    pub half_life_ms: Option<i64>,
    /// Optional hard expiry time-to-live in milliseconds from now (`None` = persistent).
    #[serde(default)]
    pub ttl_ms: Option<i64>,
    #[serde(default)]
    pub source: Option<FlagSource>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearMemomeFlagRequest {
    pub target_id: String,
    #[serde(default)]
    pub species: Option<String>,
    #[serde(default)]
    pub mark_kind: Option<FlagMarkKind>,
    #[serde(default)]
    pub source: Option<FlagSource>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListMemomeFlagsRequest {
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub species: Option<String>,
    #[serde(default)]
    pub mark_kind: Option<FlagMarkKind>,
    #[serde(default)]
    pub include_expired: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Candidate canon edge proposed by a crawler finding (promotable in one human action).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedEdge {
    pub source_id: String,
    pub target_id: String,
    pub role: ArrowRole,
    pub arrow_type: ArrowType,
    pub rationale: String,
}

/// One unread/salient crawler finding anchored into a region of the memome.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionInboxItem {
    pub arrow_id: String,
    pub finding_node_id: String,
    pub anchor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_excerpt: Option<String>,
    pub species: String,
    pub finding_kind: FindingKind,
    pub inbox_state: InboxState,
    pub salience: f64,
    pub effective_salience: f64,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub walk_path: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_edge: Option<SuggestedEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_proposal: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_slice_id: Option<String>,
    pub surface_count: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListSubconsciousInboxRequest {
    #[serde(default)]
    pub species: Option<String>,
    #[serde(default)]
    pub finding_kind: Option<FindingKind>,
    #[serde(default)]
    pub anchor_id: Option<String>,
    #[serde(default)]
    pub include_resolved: bool,
    #[serde(default)]
    pub min_salience: Option<f64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubconsciousInboxResponse {
    pub unread_count: usize,
    pub surfaced_count: usize,
    pub total_returned: usize,
    pub items: Vec<RegionInboxItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveInboxItemRequest {
    #[serde(default)]
    pub arrow_id: Option<String>,
    #[serde(default)]
    pub finding_node_id: Option<String>,
    pub action: InboxAction,
    #[serde(default)]
    pub promote_edge: Option<SuggestedEdge>,
    /// Optional human rename override when promoting a `theme_proposal` finding.
    #[serde(default)]
    pub theme_label: Option<String>,
    /// Override cooldown TTL (ms) for inhibitory binding flag planted on `dismiss`.
    #[serde(default)]
    pub inhibit_ttl_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolveInboxItemOutcome {
    pub finding_node_id: String,
    pub action: InboxAction,
    pub affected_arrows: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_arrow_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_meme_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagged_member_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planted_flags: Vec<MemomeFlag>,
}

/// Request to emit an immutable finding node + mutable anchor edges + inbox markers atomically
/// inside the memome (used by built-in Rust crawlers and external crawlers such as `wen.py`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmitCrawlerFindingRequest {
    pub species: String,
    pub finding_kind: FindingKind,
    pub salience: f64,
    pub summary: String,
    pub anchor_ids: Vec<String>,
    #[serde(default)]
    pub walk_path: Vec<String>,
    #[serde(default)]
    pub suggested_edge: Option<SuggestedEdge>,
    #[serde(default)]
    pub evidence_hash: String,
    #[serde(default)]
    pub peer_slice_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub extra_meta: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmitCrawlerFindingOutcome {
    pub emitted: bool,
    pub deduplicated: bool,
    pub capped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding_node_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrow_ids: Vec<String>,
}

pub(crate) fn normalize_species(raw: Option<&str>) -> Result<String, StoreError> {
    let s = raw.unwrap_or("*").trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok("*".to_owned());
    }
    if s == "*" {
        return Ok(s);
    }
    // Canonical species aliases shared with `CrawlerSpecies::parse`.
    match s.as_str() {
        "archaeologist" => return Ok("pioneer".to_owned()),
        "inquisitor" => return Ok("logician".to_owned()),
        "dreamer" | "crossover" => return Ok("chiasma".to_owned()),
        "janitor" => return Ok("repair".to_owned()),
        "homeostasis" => return Ok("eraser".to_owned()),
        _ => {}
    }
    if s.len() > 64
        || !s
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(StoreError::InvalidInput(format!(
            "invalid crawler species `{s}` (expected `*` or `[a-z0-9_-]{{1,64}}`)"
        )));
    }
    Ok(s)
}

fn flag_row_id(
    target_id: &str,
    species: &str,
    source: FlagSource,
    mark_kind: FlagMarkKind,
) -> String {
    let digest = schema::sha256_hex(
        format!(
            "stet.memome_flag.v2\0{target_id}\0{species}\0{}\0{}",
            source.as_str(),
            mark_kind.as_str()
        )
        .as_bytes(),
    );
    format!("mflag_{}", &digest[..24])
}

fn row_to_memome_flag(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemomeFlag> {
    let mk_raw: String = row.get(3)?;
    let pol_raw: String = row.get(4)?;
    let src_raw: String = row.get(6)?;
    let mark_kind = FlagMarkKind::parse(&mk_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Text,
            format!("invalid flag mark_kind `{mk_raw}`").into(),
        )
    })?;
    let polarity = FlagPolarity::parse(&pol_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            4,
            rusqlite::types::Type::Text,
            format!("invalid flag polarity `{pol_raw}`").into(),
        )
    })?;
    let source = FlagSource::parse(&src_raw).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            format!("invalid flag source `{src_raw}`").into(),
        )
    })?;
    Ok(MemomeFlag {
        id: row.get(0)?,
        target_id: row.get(1)?,
        species: row.get(2)?,
        mark_kind,
        polarity,
        strength: row.get(5)?,
        source,
        reason: row.get(7)?,
        half_life_ms: row.get(8)?,
        expires_at: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

pub(crate) fn excerpt_clean(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let head: String = collapsed.chars().take(max_chars).collect();
    format!("{head}…")
}

#[inline]
fn hill(x: f64, k: f64, n: f64) -> f64 {
    if !(x.is_finite() && x > 0.0) {
        return 0.0;
    }
    let xn = x.powf(n);
    xn / (k.powf(n) + xn)
}

/// First-order exponential clearance (`HDAC`/`KDM` kinetics): `2^(-dt / half_life_ms)`.
pub(crate) fn flag_decay_factor(flag: &MemomeFlag, now: i64) -> f64 {
    if flag.expires_at.is_some_and(|e| e <= now) {
        return 0.0;
    }
    let eff_hl = flag.half_life_ms.or_else(|| {
        flag.expires_at
            .map(|e| ((e - flag.updated_at).max(3) / 3).max(1))
    });
    match eff_hl {
        Some(hl) if hl > 0 => {
            let dt = (now - flag.updated_at).max(0) as f64;
            2.0_f64.powf(-dt / (hl as f64))
        }
        _ => 1.0,
    }
}

/// Upsert one epigenetic chromatin flag inside an open write transaction.
pub(crate) fn set_memome_flag_in_tx(
    tx: &Transaction<'_>,
    req: &SetMemomeFlagRequest,
    require_readable: bool,
) -> Result<MemomeFlag, StoreError> {
    let target_id = req.target_id.trim();
    if target_id.is_empty() {
        return Err(StoreError::InvalidInput(
            "target_id must not be empty".into(),
        ));
    }
    let species = normalize_species(req.species.as_deref())?;
    let mark_kind = req.mark_kind.unwrap_or(FlagMarkKind::Affinity);
    let strength = req.strength.unwrap_or(1.0);
    if !(strength.is_finite() && strength > 0.0 && strength <= 10.0) {
        return Err(StoreError::InvalidInput(
            "flag strength must be in (0.0, 10.0]".into(),
        ));
    }
    let source = req.source.unwrap_or(FlagSource::Human);
    if require_readable {
        if !endpoint_is_non_vault_only_in(tx, target_id, true)? {
            return Err(StoreError::PostNotFound(target_id.to_owned()));
        }
    } else if !arrow_endpoint_exists_in_tx(tx, target_id)? {
        return Err(StoreError::PostNotFound(target_id.to_owned()));
    }
    let reason = req.reason.as_deref().unwrap_or("").trim();
    if reason.chars().count() > 512 {
        return Err(StoreError::InvalidInput(
            "flag reason must be at most 512 characters".into(),
        ));
    }
    if let Some(hl) = req.half_life_ms {
        if hl <= 0 {
            return Err(StoreError::InvalidInput("half_life_ms must be > 0".into()));
        }
    }
    if let Some(ttl) = req.ttl_ms {
        if ttl <= 0 {
            return Err(StoreError::InvalidInput("ttl_ms must be > 0".into()));
        }
    }

    let now = now_ms();
    let expires_at = req.ttl_ms.map(|ttl| now.saturating_add(ttl));
    let id = flag_row_id(target_id, &species, source, mark_kind);

    tx.execute(
        "INSERT INTO v8_memome_flags \
           (id, target_id, species, mark_kind, polarity, strength, source, reason, \
            half_life_ms, expires_at, created_at, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11) \
         ON CONFLICT(target_id, species, source, mark_kind) DO UPDATE SET \
           polarity = excluded.polarity, \
           strength = excluded.strength, \
           reason = excluded.reason, \
           half_life_ms = excluded.half_life_ms, \
           expires_at = excluded.expires_at, \
           updated_at = MAX(v8_memome_flags.created_at, excluded.updated_at)",
        params![
            id,
            target_id,
            species,
            mark_kind.as_str(),
            req.polarity.as_str(),
            strength,
            source.as_str(),
            reason,
            req.half_life_ms,
            expires_at,
            now
        ],
    )?;

    tx.query_row(
        "SELECT id, target_id, species, mark_kind, polarity, strength, source, reason, \
                half_life_ms, expires_at, created_at, updated_at \
         FROM v8_memome_flags \
         WHERE target_id = ?1 AND species = ?2 AND source = ?3 AND mark_kind = ?4",
        params![target_id, species, source.as_str(), mark_kind.as_str()],
        row_to_memome_flag,
    )
    .map_err(Into::into)
}

/// Resolve per-target epigenetic binding profiles for `species` at `now`, strictly enforcing
/// **Human Epistasis** (no automated `promote` can override human `inhibit`, and no automated
/// soft `inhibit` can pull a human-promoted target below `1.0`), smooth exponential clearance,
/// chromatin accessibility baseline for dark-matter nodes, CTCF `insulator` pass-through,
/// `poised` tension boosts, and `refractory` self-avoidance.
pub(crate) fn resolve_binding_profiles_in_conn(
    conn: &Connection,
    species: &str,
    dark_matter_ids: &BTreeSet<String>,
    parent_map: &BTreeMap<String, Vec<String>>,
    now: i64,
) -> Result<BTreeMap<String, ResolvedBindingProfile>, StoreError> {
    let mut stmt = conn.prepare(
        "SELECT id, target_id, species, mark_kind, polarity, strength, source, reason, \
                half_life_ms, expires_at, created_at, updated_at \
         FROM v8_memome_flags \
         WHERE (species = '*' OR species = ?1) \
           AND (expires_at IS NULL OR expires_at > ?2)",
    )?;
    let rows = stmt
        .query_map(params![species, now], row_to_memome_flag)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut grouped: BTreeMap<String, Vec<MemomeFlag>> = BTreeMap::new();
    for flag in rows {
        grouped
            .entry(flag.target_id.clone())
            .or_default()
            .push(flag);
    }

    let mut profiles: BTreeMap<String, ResolvedBindingProfile> = BTreeMap::new();
    let is_pioneer = species == "pioneer";

    for (target_id, flags) in &grouped {
        let is_dark = dark_matter_ids.contains(target_id);
        let prof = resolve_single_target_profile(flags, species, is_dark, is_pioneer, now);
        profiles.insert(target_id.clone(), prof);
    }

    // Distance-decaying chromatin spreading (depth <= 3) along structural container edges
    // (`parent_id` / `contains` / `span_of` / `member_of`), halted at explicit `insulator` walls
    // or explicit child `human_promoted` overrides.
    let mut hard_silence_seeds: Vec<(String, u8)> = profiles
        .iter()
        .filter(|(_, p)| p.binding_mult == 0.0)
        .map(|(id, _)| (id.clone(), 0u8))
        .collect();
    let mut visited_hard: BTreeSet<String> = hard_silence_seeds
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    let mut queue: VecDeque<(String, u8)> = hard_silence_seeds.drain(..).collect();
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= 3 {
            continue;
        }
        let cur_insul = profiles.get(&cur).map(|p| p.insulator_pass).unwrap_or(1.0);
        if cur_insul <= 0.05 {
            continue;
        }
        if let Some(children) = parent_map.get(&cur) {
            for child in children {
                let child_prof = profiles.entry(child.clone()).or_default();
                if child_prof.human_promoted || child_prof.insulator_pass <= 0.05 {
                    continue;
                }
                child_prof.binding_mult = 0.0;
                child_prof.human_inhibited = true;
                if visited_hard.insert(child.clone()) {
                    queue.push_back((child.clone(), depth + 1));
                }
            }
        }
    }

    Ok(profiles)
}

fn resolve_single_target_profile(
    flags: &[MemomeFlag],
    species: &str,
    is_dark_matter: bool,
    is_pioneer: bool,
    now: i64,
) -> ResolvedBindingProfile {
    let mut hard_human_silence = false;
    let mut hard_human_insulator = false;

    let mut acc_open = 0.0_f64;
    let mut acc_inh_human = 0.0_f64;
    let mut acc_inh_auto = 0.0_f64;

    let mut h_pos = 0.0_f64;
    let mut h_neg = 0.0_f64;
    let mut c_pos = 0.0_f64;
    let mut c_neg = 0.0_f64;

    let mut insul_sum = 0.0_f64;
    let mut refrac_sum = 0.0_f64;
    let mut is_poised = false;

    for f in flags {
        let d = flag_decay_factor(f, now);
        if d <= 1e-4 {
            continue;
        }
        let eff = f.strength * d;
        let auth = match f.source {
            FlagSource::Human => 1.5,
            FlagSource::System => 1.15,
            FlagSource::Crawler => 1.0,
        };
        match f.mark_kind {
            FlagMarkKind::Accessibility => match f.polarity {
                FlagPolarity::Promote => {
                    if f.source == FlagSource::Human {
                        h_pos += eff;
                    }
                    acc_open += auth * eff;
                }
                FlagPolarity::Inhibit => {
                    if f.source == FlagSource::Human {
                        if f.strength >= HARD_INHIBIT_STRENGTH {
                            hard_human_silence = true;
                        }
                        acc_inh_human += auth * eff;
                        h_neg += eff;
                    } else {
                        acc_inh_auto += auth * eff;
                    }
                }
            },
            FlagMarkKind::Affinity => match (f.source, f.polarity) {
                (FlagSource::Human, FlagPolarity::Promote) => h_pos += eff,
                (FlagSource::Human, FlagPolarity::Inhibit) => {
                    if f.strength >= HARD_INHIBIT_STRENGTH {
                        hard_human_silence = true;
                    }
                    h_neg += eff;
                }
                (_, FlagPolarity::Promote) => c_pos += auth * eff,
                (_, FlagPolarity::Inhibit) => c_neg += auth * eff,
            },
            FlagMarkKind::Insulator => {
                if f.polarity == FlagPolarity::Inhibit || f.polarity == FlagPolarity::Promote {
                    if f.source == FlagSource::Human && f.strength >= HARD_INHIBIT_STRENGTH {
                        hard_human_insulator = true;
                    }
                    insul_sum += auth * eff;
                }
            }
            FlagMarkKind::Poised => {
                if f.polarity == FlagPolarity::Promote {
                    is_poised = true;
                }
            }
            FlagMarkKind::Refractory => {
                if f.polarity == FlagPolarity::Inhibit {
                    refrac_sum += eff;
                }
            }
        }
    }

    let insulator_pass = if hard_human_insulator {
        0.0
    } else {
        (1.0 / (1.0 + insul_sum)).clamp(0.0, 1.0)
    };

    if hard_human_silence {
        return ResolvedBindingProfile {
            binding_mult: 0.0,
            insulator_pass,
            is_poised,
            refractory: (-refrac_sum).exp().clamp(0.01, 1.0),
            human_promoted: h_pos > 0.0,
            human_inhibited: true,
        };
    }

    // 1. Chromatin accessibility baseline.
    let base_chr = if is_dark_matter && !is_pioneer {
        DARK_MATTER_ACCESSIBILITY_BASELINE
    } else {
        1.0
    };
    let mut beta_chr = if acc_open > 0.0 && acc_inh_human == 0.0 {
        (base_chr
            + (1.0 - base_chr) * (acc_open / (1.0 + acc_open))
            + 0.35 * hill(acc_open, 2.0, 1.2))
        .min(2.0)
    } else {
        base_chr
    };
    if acc_inh_human > 0.0 {
        beta_chr /= 1.0 + acc_inh_human;
    } else if acc_inh_auto > 0.0 && h_pos == 0.0 {
        beta_chr /= 1.0 + acc_inh_auto;
    }

    // 2. Human-epistatic affinity.
    let m_human = (1.0 + 1.5 * h_pos) / (1.0 + 1.5 * h_neg);
    let c_pos_eff = if h_neg > 0.0 { 0.0 } else { c_pos };
    let c_neg_eff = if h_pos > 0.0 { 0.0 } else { c_neg };
    let m_auto = (1.0 + 3.0 * hill(c_pos_eff, 2.0, 1.5)) / (1.0 + 3.0 * hill(c_neg_eff, 2.0, 1.5));

    // 3. Refractory cooldown (floored at 0.25 if human actively promoted this target).
    let raw_refrac = (-refrac_sum).exp().clamp(0.02, 1.0);
    let refractory = if h_pos > 0.0 {
        raw_refrac.max(0.25)
    } else {
        raw_refrac
    };

    // 4. Poised bivalent tension boost (never overrides human inhibition).
    let poised_mult = if is_poised && h_neg == 0.0 {
        match species {
            "logician" => 1.75,
            "chiasma" => 1.25,
            _ => 1.0,
        }
    } else {
        1.0
    };

    let mut binding_mult = beta_chr * m_human * m_auto * refractory * poised_mult;
    // Strict Human Epistasis bounds:
    if h_neg > 0.0 {
        binding_mult = binding_mult.min(m_human * base_chr);
    } else if h_pos > 0.0 {
        binding_mult = binding_mult.max(refractory);
    }
    binding_mult = binding_mult.clamp(MIN_SOFT_BINDING_MULTIPLIER, MAX_BINDING_MULTIPLIER);

    ResolvedBindingProfile {
        binding_mult,
        insulator_pass,
        is_poised,
        refractory,
        human_promoted: h_pos > 0.0,
        human_inhibited: h_neg > 0.0,
    }
}

/// Count distinct active (`unread` + `surfaced`) findings currently waiting in a species'
/// subconscious inbox. Used both as the burst-cap check inside [`emit_crawler_finding_in_tx`]
/// and as the pre-walk pause gate in [`Vault::run_crawler`].
pub(crate) fn species_unread_inbox_count_in_conn(
    conn: &Connection,
    species: &str,
) -> Result<usize, StoreError> {
    let species_unread: i64 = conn.query_row(
        "SELECT count(DISTINCT finding_node_id) FROM v8_inbox_markers \
         WHERE species = ?1 AND inbox_state IN ('unread','surfaced')",
        params![species],
        |r| r.get(0),
    )?;
    Ok(species_unread.max(0) as usize)
}

/// Emit one immutable `trace_gloss` crawler finding + mutable anchor arrows + `v8_inbox_markers`
/// inside an open transaction. Enforces unread burst caps and neighborhood-epoch `evidence_hash`
/// deduplication.
pub(crate) fn emit_crawler_finding_in_tx(
    tx: &Transaction<'_>,
    req: &EmitCrawlerFindingRequest,
) -> Result<EmitCrawlerFindingOutcome, StoreError> {
    let species = normalize_species(Some(&req.species))?;
    if species == "*" {
        return Err(StoreError::InvalidInput(
            "crawler finding requires a concrete species name, not `*`".into(),
        ));
    }
    let summary = req.summary.trim();
    if summary.is_empty() {
        return Err(StoreError::InvalidInput(
            "crawler finding summary must not be empty".into(),
        ));
    }
    let salience = req.salience.clamp(0.0, 1.0);
    if !salience.is_finite() {
        return Err(StoreError::InvalidInput(
            "crawler finding salience must be finite".into(),
        ));
    }

    // Deduplicate & verify every anchor is readable and non-`vault_only` (fail-closed!).
    let mut anchors: Vec<String> = Vec::new();
    let mut seen_anchors = BTreeSet::new();
    for raw in &req.anchor_ids {
        let a = raw.trim();
        if a.is_empty() || !seen_anchors.insert(a.to_owned()) {
            continue;
        }
        if !endpoint_is_non_vault_only_in(tx, a, true)? {
            return Ok(EmitCrawlerFindingOutcome {
                emitted: false,
                deduplicated: false,
                capped: false,
                finding_node_id: None,
                arrow_ids: Vec::new(),
            });
        }
        anchors.push(a.to_owned());
    }
    if anchors.is_empty() {
        return Ok(EmitCrawlerFindingOutcome {
            emitted: false,
            deduplicated: false,
            capped: false,
            finding_node_id: None,
            arrow_ids: Vec::new(),
        });
    }

    // Burst cap per species & per anchor to prevent immutable `nodes` bloat.
    let species_unread = species_unread_inbox_count_in_conn(tx, &species)?;
    if species_unread >= MAX_UNREAD_PER_SPECIES {
        return Ok(EmitCrawlerFindingOutcome {
            emitted: false,
            deduplicated: false,
            capped: true,
            finding_node_id: None,
            arrow_ids: Vec::new(),
        });
    }
    let is_theme_promoter = species == super::themes::THEME_PROMOTER_SPECIES;
    let per_anchor_cap = if is_theme_promoter {
        MAX_UNREAD_PER_SPECIES
    } else {
        MAX_UNREAD_PER_ANCHOR
    };
    for anc in &anchors {
        let anc_unread: i64 = if is_theme_promoter {
            tx.query_row(
                "SELECT count(DISTINCT finding_node_id) FROM v8_inbox_markers \
                 WHERE anchor_id = ?1 AND species = ?2 AND inbox_state IN ('unread','surfaced')",
                params![anc, species],
                |r| r.get(0),
            )?
        } else {
            tx.query_row(
                "SELECT count(DISTINCT finding_node_id) FROM v8_inbox_markers \
                 WHERE anchor_id = ?1 AND inbox_state IN ('unread','surfaced')",
                params![anc],
                |r| r.get(0),
            )?
        };
        if anc_unread as usize >= per_anchor_cap {
            return Ok(EmitCrawlerFindingOutcome {
                emitted: false,
                deduplicated: false,
                capped: true,
                finding_node_id: None,
                arrow_ids: Vec::new(),
            });
        }
    }

    let mut sorted_anchors = anchors.clone();
    sorted_anchors.sort();
    let theme_fp = req
        .extra_meta
        .as_ref()
        .and_then(|v| v.get("theme_proposal"))
        .and_then(|tp| tp.get("component_fingerprint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let dedup_key = match theme_fp {
        Some(fp) => schema::sha256_hex(
            format!(
                "stet.crawler.dedup.v2\0{species}\0{}\0{}\0{fp}",
                req.finding_kind.as_str(),
                sorted_anchors.join("|")
            )
            .as_bytes(),
        ),
        None => schema::sha256_hex(
            format!(
                "stet.crawler.dedup.v2\0{species}\0{}\0{}",
                req.finding_kind.as_str(),
                sorted_anchors.join("|")
            )
            .as_bytes(),
        ),
    };
    let ev_hash = {
        let direct = req.evidence_hash.trim();
        if !direct.is_empty() {
            direct
        } else {
            req.extra_meta
                .as_ref()
                .and_then(|v| v.get("evidence_hash"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
        }
    };

    // 1. Always deduplicate if an active/acknowledged/promoted marker already exists for this dedup_key.
    let active_dup: bool = tx
        .query_row(
            "SELECT 1 FROM v8_inbox_markers m \
             JOIN nodes n ON n.id = m.finding_node_id \
             WHERE json_extract(n.meta_json, '$.crawler_dedup_key') = ?1 \
               AND m.inbox_state IN ('unread','surfaced','acknowledged','promoted') \
             LIMIT 1",
            params![dedup_key],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if active_dup {
        return Ok(EmitCrawlerFindingOutcome {
            emitted: false,
            deduplicated: true,
            capped: false,
            finding_node_id: None,
            arrow_ids: Vec::new(),
        });
    }

    // 2. For previously dismissed findings: skip while `evidence_hash` is unchanged OR an active
    //    `inhibit` cooldown still holds on any anchor for this species.
    let prior_same_epoch: bool = if ev_hash.is_empty() {
        false
    } else {
        tx.query_row(
            "SELECT 1 FROM nodes \
             WHERE kind = 'trace_gloss' \
               AND json_extract(meta_json, '$.crawler_dedup_key') = ?1 \
               AND json_extract(meta_json, '$.evidence_hash') = ?2 \
             LIMIT 1",
            params![dedup_key, ev_hash],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false)
    };
    if prior_same_epoch {
        return Ok(EmitCrawlerFindingOutcome {
            emitted: false,
            deduplicated: true,
            capped: false,
            finding_node_id: None,
            arrow_ids: Vec::new(),
        });
    }

    let now = now_ms();
    let bot_label = format!("stet:crawler:{species}");
    let bot_actor = ensure_derived_actor_in_tx(tx, AuthorRole::Bot, &bot_label)?;

    let mut meta = serde_json::Map::new();
    meta.insert("crawler_finding".into(), Value::Bool(true));
    meta.insert("crawler_species".into(), Value::String(species.clone()));
    meta.insert(
        "finding_kind".into(),
        Value::String(req.finding_kind.as_str().to_owned()),
    );
    meta.insert("crawler_dedup_key".into(), Value::String(dedup_key));
    meta.insert("evidence_hash".into(), Value::String(ev_hash.to_owned()));
    meta.insert(
        "salience".into(),
        json!((salience * 10_000.0).round() / 10_000.0),
    );
    meta.insert("anchor_ids".into(), json!(anchors));
    meta.insert("walk_path".into(), json!(req.walk_path));
    if let Some(ps) = &req.peer_slice_id {
        meta.insert("peer_slice_id".into(), Value::String(ps.clone()));
    }
    if let Some(m) = &req.model {
        meta.insert("model".into(), Value::String(m.clone()));
    }
    if let Some(se) = &req.suggested_edge {
        if let Ok(v) = serde_json::to_value(se) {
            meta.insert("suggested_edge".into(), v);
        }
    }
    if let Some(Value::Object(extra)) = &req.extra_meta {
        for (k, v) in extra {
            meta.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }

    let finding_node_id = insert_node_with_local_meta_in_tx(
        tx,
        &NewNode {
            id: String::new(),
            kind: NodeKind::TraceGloss,
            author_pubkey: bot_actor.pubkey.clone(),
            parent_id: None,
            span: None,
            content: summary.to_owned(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(Value::Object(meta).to_string()),
            created_at: now,
        },
        &json!({ "crawler_finding": true, "species": species }).to_string(),
    )?;

    let pred = ArrowType::Namespaced(req.finding_kind.anchor_predicate().into_owned());
    let mut arrow_ids = Vec::with_capacity(anchors.len());
    for anchor_id in &anchors {
        let aid = insert_arrow_returning_id_in_tx(
            tx,
            &NewArrow {
                id: String::new(),
                source_id: finding_node_id.clone(),
                target_id: anchor_id.clone(),
                role: ArrowRole::Associative,
                arrow_type: pred.clone(),
                author_pubkey: bot_actor.pubkey.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some(excerpt_clean(summary, 240)),
                meta_json: Some(
                    json!({
                        "origin": format!("crawler:{species}"),
                        "finding_kind": req.finding_kind.as_str(),
                        "salience": (salience * 10_000.0).round() / 10_000.0,
                    })
                    .to_string(),
                ),
                valid_from: now,
                valid_until: None,
                created_at: now,
            },
        )?;
        tx.execute(
            "INSERT INTO v8_inbox_markers \
               (arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state, \
                salience, evidence_hash, surface_count, last_surfaced_at, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, 'unread', ?6, ?7, 0, NULL, ?8, ?8)",
            params![
                aid,
                finding_node_id,
                anchor_id,
                species,
                req.finding_kind.as_str(),
                salience,
                ev_hash,
                now
            ],
        )?;
        arrow_ids.push(aid);
    }

    Ok(EmitCrawlerFindingOutcome {
        emitted: true,
        deduplicated: false,
        capped: false,
        finding_node_id: Some(finding_node_id),
        arrow_ids,
    })
}

fn effective_inbox_salience(
    raw_salience: f64,
    surface_count: i64,
    created_at: i64,
    is_poised: bool,
    now: i64,
) -> f64 {
    let sc = surface_count.max(0) as f64;
    let age_ms = (now - created_at).max(0) as f64;
    let age_factor = 0.35 + 0.65 * 2.0_f64.powf(-age_ms / INBOX_AGE_HALF_LIFE_MS);
    let hab = 1.0 / (1.0 + 0.35 * sc);
    let mut eff = raw_salience * hab * age_factor;
    if is_poised {
        eff = eff.max(0.65 * raw_salience);
    }
    (eff.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0
}

type RawInboxRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    f64,
    i64,
    i64,
    i64,
);

fn hydrate_inbox_items_from_rows(
    conn: &Connection,
    raw_rows: Vec<RawInboxRow>,
    limit: usize,
) -> Result<Vec<RegionInboxItem>, StoreError> {
    if raw_rows.is_empty() {
        return Ok(Vec::new());
    }
    let now = now_ms();
    let poised_targets: BTreeSet<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT target_id FROM v8_memome_flags \
             WHERE mark_kind = 'poised' AND polarity = 'promote' \
               AND (expires_at IS NULL OR expires_at > ?1)",
        )?;
        let rows = stmt.query_map(params![now], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };

    let mut node_stmt = conn.prepare(&format!(
        "SELECT n.content, n.meta_json \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 AND {READABLE_PREDICATE}"
    ))?;
    let mut anchor_content_stmt = conn.prepare(&format!(
        "SELECT n.content \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 AND {READABLE_PREDICATE}"
    ))?;

    let mut seen_findings: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for (
        arrow_id,
        finding_node_id,
        anchor_id,
        species,
        kind_raw,
        state_raw,
        salience,
        surface_count,
        created_at,
        updated_at,
    ) in raw_rows
    {
        if !seen_findings.insert(finding_node_id.clone()) {
            continue;
        }
        if !endpoint_is_non_vault_only_in(conn, &anchor_id, true)? {
            continue;
        }
        let Some((summary, meta_str)) = node_stmt
            .query_row(params![finding_node_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        let Some(finding_kind) = FindingKind::parse(&kind_raw) else {
            continue;
        };
        let Some(inbox_state) = InboxState::parse(&state_raw) else {
            continue;
        };
        let meta_val: Value = serde_json::from_str(&meta_str).unwrap_or_else(|_| json!({}));
        // Fail closed if ANY quoted/cited anchor in `meta_json.anchor_ids` was later elevated to
        // `vault_only` or `off_the_record` so `summary` never leaks private text.
        let raw_anchor_ids: Vec<&str> = meta_val
            .get("anchor_ids")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut all_anchors_readable = true;
        for aid in &raw_anchor_ids {
            if !endpoint_is_non_vault_only_in(conn, aid, true)? {
                all_anchors_readable = false;
                break;
            }
        }
        if !all_anchors_readable {
            continue;
        }
        let walk_path: Vec<String> = meta_val
            .get("walk_path")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|id| endpoint_is_non_vault_only_in(conn, id, true).unwrap_or(false))
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let related_ids: Vec<String> = raw_anchor_ids.into_iter().map(ToOwned::to_owned).collect();
        let peer_slice_id = meta_val
            .get("peer_slice_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let suggested_edge: Option<SuggestedEdge> = meta_val
            .get("suggested_edge")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .filter(|se: &SuggestedEdge| {
                endpoint_is_non_vault_only_in(conn, &se.source_id, true).unwrap_or(false)
                    && endpoint_is_non_vault_only_in(conn, &se.target_id, true).unwrap_or(false)
            });
        let theme_proposal: Option<Value> =
            meta_val.get("theme_proposal").cloned().map(|mut tp| {
                if let Some(obj) = tp.as_object_mut() {
                    if let Some(arr) = obj.get_mut("member_node_ids").and_then(Value::as_array_mut)
                    {
                        arr.retain(|entry| {
                            entry.as_str().is_some_and(|id| {
                                endpoint_is_non_vault_only_in(conn, id, true).unwrap_or(false)
                                    && is_promotable_theme_member_in_conn(conn, id).unwrap_or(false)
                            })
                        });
                    }
                    if let Some(pid) = obj
                        .get("parent_meme_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                    {
                        if !endpoint_is_non_vault_only_in(conn, &pid, true).unwrap_or(false)
                            || !is_readable_meme_or_motif_in_conn(conn, &pid).unwrap_or(false)
                        {
                            obj.remove("parent_meme_id");
                            obj.remove("parent_meme_label");
                        }
                    }
                    let remove_top_parents = if let Some(arr) = obj
                        .get_mut("top_parent_memes")
                        .and_then(Value::as_array_mut)
                    {
                        arr.retain(|entry| {
                            entry
                                .as_array()
                                .and_then(|tuple| tuple.first())
                                .and_then(Value::as_str)
                                .is_some_and(|id| {
                                    endpoint_is_non_vault_only_in(conn, id, true).unwrap_or(false)
                                        && is_readable_node_in_conn(conn, id).unwrap_or(false)
                                })
                        });
                        arr.is_empty()
                    } else {
                        false
                    };
                    if remove_top_parents {
                        obj.remove("top_parent_memes");
                    }
                }
                tp
            });
        let anchor_excerpt = anchor_content_stmt
            .query_row(params![anchor_id], |r| r.get::<_, String>(0))
            .optional()?
            .map(|c| excerpt_clean(&c, 120));
        let is_poised = poised_targets.contains(&anchor_id);
        let eff_sal = effective_inbox_salience(salience, surface_count, created_at, is_poised, now);

        out.push(RegionInboxItem {
            arrow_id,
            finding_node_id,
            anchor_id,
            anchor_excerpt,
            species,
            finding_kind,
            inbox_state,
            salience,
            effective_salience: eff_sal,
            summary,
            walk_path,
            related_ids,
            suggested_edge,
            theme_proposal,
            peer_slice_id,
            surface_count,
            created_at,
            updated_at,
        });
    }
    out.sort_by(|a, b| {
        b.effective_salience
            .total_cmp(&a.effective_salience)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.arrow_id.cmp(&b.arrow_id))
    });
    out.truncate(limit);
    Ok(out)
}

/// Fast indexed lookup of unread/surfaced salient crawler findings anchored to any node/meme/arrow
/// in `region_ids`, ranked by habituation-adjusted effective salience. Safe on `ReaderPool`!
pub(crate) fn surface_region_inbox_in_conn(
    conn: &Connection,
    region_ids: &BTreeSet<String>,
    limit: usize,
) -> Result<Vec<RegionInboxItem>, StoreError> {
    if region_ids.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let ids: Vec<&String> = region_ids.iter().take(256).collect();
    let placeholders = (1..=ids.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let fetch_cap = (limit.saturating_mul(6)).clamp(24, 256);
    let sql = format!(
        "SELECT arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state, \
                salience, surface_count, created_at, updated_at \
         FROM v8_inbox_markers \
         WHERE anchor_id IN ({placeholders}) \
           AND inbox_state IN ('unread', 'surfaced') \
         ORDER BY salience DESC, updated_at DESC, arrow_id ASC \
         LIMIT {fetch_cap}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let raw_rows = stmt
        .query_map(params_from_iter(ids.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, f64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    hydrate_inbox_items_from_rows(conn, raw_rows, limit)
}

impl Vault {
    /// Emit one crawler finding (immutable `trace_gloss` + mutable anchor arrows + unread
    /// `v8_inbox_markers`) atomically. Enforces fail-closed `vault_only` exclusion, unread burst
    /// caps, and neighborhood-epoch `evidence_hash` deduplication.
    pub fn emit_crawler_finding(
        &self,
        req: EmitCrawlerFindingRequest,
    ) -> Result<EmitCrawlerFindingOutcome, StoreError> {
        self.writer
            .write_value(move |tx| emit_crawler_finding_in_tx(tx, &req))
    }

    /// Set or update an epigenetic binding flag (`accessibility`, `affinity`, `insulator`,
    /// `poised`, or `refractory`) on any memome node or arrow.
    pub fn set_memome_flag(&self, req: SetMemomeFlagRequest) -> Result<MemomeFlag, StoreError> {
        self.writer
            .write_value(move |tx| set_memome_flag_in_tx(tx, &req, false))
    }

    /// MCP-safe binding hint: forces `source = FlagSource::Crawler`, caps strength to `[0.1, 4.0]`,
    /// fails closed on `vault_only` targets, and never overwrites `human` flags.
    pub fn set_memome_flag_mcp(
        &self,
        mut req: SetMemomeFlagRequest,
    ) -> Result<MemomeFlag, StoreError> {
        req.source = Some(FlagSource::Crawler);
        req.strength = Some(req.strength.unwrap_or(1.0).clamp(0.1, 4.0));
        self.writer
            .write_value(move |tx| set_memome_flag_in_tx(tx, &req, true))
    }

    /// Clear matching epigenetic binding flag(s) on `target_id`.
    pub fn clear_memome_flag(&self, req: ClearMemomeFlagRequest) -> Result<usize, StoreError> {
        let target_id = req.target_id.trim().to_owned();
        if target_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "target_id must not be empty".into(),
            ));
        }
        let species = match req.species.as_deref() {
            Some(s) => Some(normalize_species(Some(s))?),
            None => None,
        };
        let mark_kind = req.mark_kind;
        let source = req.source;
        self.writer.write_value(move |tx| {
            let mut clauses = vec!["target_id = ?1".to_owned()];
            let mut vals: Vec<rusqlite::types::Value> = vec![target_id.into()];
            if let Some(sp) = species {
                clauses.push(format!("species = ?{}", vals.len() + 1));
                vals.push(sp.into());
            }
            if let Some(mk) = mark_kind {
                clauses.push(format!("mark_kind = ?{}", vals.len() + 1));
                vals.push(mk.as_str().to_owned().into());
            }
            if let Some(src) = source {
                clauses.push(format!("source = ?{}", vals.len() + 1));
                vals.push(src.as_str().to_owned().into());
            }
            let sql = format!(
                "DELETE FROM v8_memome_flags WHERE {}",
                clauses.join(" AND ")
            );
            let deleted = tx.execute(&sql, params_from_iter(vals))?;
            Ok(deleted)
        })
    }

    /// List epigenetic memome binding flags (strictly excluding `vault_only` targets when
    /// `exclude_vault_only` is `true`, e.g. over MCP).
    pub fn list_memome_flags(
        &self,
        req: ListMemomeFlagsRequest,
        exclude_vault_only: bool,
    ) -> Result<Vec<MemomeFlag>, StoreError> {
        let limit = req.limit.unwrap_or(100).clamp(1, 500);
        let now = now_ms();
        let target_filter = req
            .target_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let species_filter = match req.species.as_deref() {
            Some(s) if !s.trim().is_empty() => Some(normalize_species(Some(s))?),
            _ => None,
        };
        let mark_kind_filter = req.mark_kind;
        let include_expired = req.include_expired;

        self.read_only(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, target_id, species, mark_kind, polarity, strength, source, reason, \
                        half_life_ms, expires_at, created_at, updated_at \
                 FROM v8_memome_flags \
                 ORDER BY updated_at DESC, id ASC",
            )?;
            let rows = stmt
                .query_map([], row_to_memome_flag)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut out = Vec::new();
            for flag in rows {
                if out.len() >= limit {
                    break;
                }
                if let Some(ref tf) = target_filter {
                    if &flag.target_id != tf {
                        continue;
                    }
                }
                if let Some(ref sf) = species_filter {
                    if &flag.species != sf && flag.species != "*" {
                        continue;
                    }
                }
                if let Some(mk) = mark_kind_filter {
                    if flag.mark_kind != mk {
                        continue;
                    }
                }
                if !include_expired && flag.expires_at.is_some_and(|e| e <= now) {
                    continue;
                }
                if exclude_vault_only
                    && !endpoint_is_non_vault_only_in(conn, &flag.target_id, true)?
                {
                    continue;
                }
                out.push(flag);
            }
            Ok(out)
        })
    }

    /// Record that surfaced inbox arrows were shown to the reader (incrementing `surface_count`
    /// and advancing `'unread'` -> `'surfaced'` for habituation scoring).
    pub fn mark_inbox_surfaced(&self, arrow_ids: Vec<String>) -> Result<usize, StoreError> {
        if arrow_ids.is_empty() {
            return Ok(0);
        }
        self.writer.write_value(move |tx| {
            let now = now_ms();
            let mut updated = 0usize;
            for aid in arrow_ids {
                updated += tx.execute(
                    "UPDATE v8_inbox_markers \
                     SET inbox_state = CASE WHEN inbox_state = 'unread' THEN 'surfaced' ELSE inbox_state END, \
                         surface_count = surface_count + 1, \
                         last_surfaced_at = ?1, \
                         updated_at = ?1 \
                     WHERE arrow_id = ?2 AND inbox_state IN ('unread','surfaced')",
                    params![now, aid],
                )?;
            }
            Ok(updated)
        })
    }

    /// Query the in-graph subconscious drone inbox (globally or anchored to one region).
    pub fn list_subconscious_inbox(
        &self,
        req: ListSubconsciousInboxRequest,
    ) -> Result<SubconsciousInboxResponse, StoreError> {
        let limit = req.limit.unwrap_or(30).clamp(1, 200);
        let min_salience = req.min_salience.unwrap_or(0.0).clamp(0.0, 1.0);
        let species = match req.species.as_deref() {
            Some(s) if !s.trim().is_empty() => {
                let norm = normalize_species(Some(s))?;
                if norm == "*" {
                    None
                } else {
                    Some(norm)
                }
            }
            _ => None,
        };
        let finding_kind = req.finding_kind;
        let anchor_id = req
            .anchor_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let include_resolved = req.include_resolved;

        self.read_only(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state, \
                        salience, surface_count, created_at, updated_at \
                 FROM v8_inbox_markers \
                 ORDER BY salience DESC, updated_at DESC, arrow_id ASC",
            )?;
            let all_rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, f64>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                        r.get::<_, i64>(9)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            // Hydrate visibility-gated unread/surfaced counts over readable findings only (zero
            // `vault_only` count oracle).
            let readable_all = hydrate_inbox_items_from_rows(conn, all_rows.clone(), usize::MAX)?;
            let unread_count = readable_all
                .iter()
                .filter(|item| item.inbox_state == InboxState::Unread)
                .count();
            let surfaced_count = readable_all
                .iter()
                .filter(|item| item.inbox_state == InboxState::Surfaced)
                .count();

            let filtered: Vec<_> = all_rows
                .into_iter()
                .filter(|r| {
                    if r.6 < min_salience {
                        return false;
                    }
                    if !include_resolved && !matches!(r.5.as_str(), "unread" | "surfaced") {
                        return false;
                    }
                    if let Some(ref sp) = species {
                        if &r.3 != sp {
                            return false;
                        }
                    }
                    if let Some(ref fk) = finding_kind {
                        if r.4 != fk.as_str() {
                            return false;
                        }
                    }
                    if let Some(ref anc) = anchor_id {
                        if &r.2 != anc {
                            return false;
                        }
                    }
                    true
                })
                .collect();

            let items = hydrate_inbox_items_from_rows(conn, filtered, limit)?;
            Ok(SubconsciousInboxResponse {
                unread_count: unread_count.max(0) as usize,
                surfaced_count: surfaced_count.max(0) as usize,
                total_returned: items.len(),
                items,
            })
        })
    }

    /// Resolve an unread subconscious finding (human action):
    /// - `acknowledge`: marks all inbox arrows for that finding `acknowledged`.
    /// - `promote`: mints a human-signed `canon` arrow from `promote_edge` (or the finding's
    ///   embedded `suggested_edge`), marks the finding `promoted`, and plants a decaying `promote`
    ///   affinity scent on the anchored region.
    /// - `dismiss`: deletes the mutable crawler anchor arrow(s) cleanly, applies **exosome
    ///   silencing** (`local_meta_json.ui_state = 'pruned'` + vector purge on the immutable
    ///   `TraceGloss` node so dismissed noise never leaks into `search_field`), and plants an
    ///   inhibitory binding cooldown for that species on the anchored region.
    pub fn resolve_inbox_item(
        &self,
        req: ResolveInboxItemRequest,
    ) -> Result<ResolveInboxItemOutcome, StoreError> {
        self.writer.write_value(move |tx| {
            let finding_node_id: String = if let Some(fid) = req
                .finding_node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                fid.to_owned()
            } else if let Some(aid) = req
                .arrow_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tx.query_row(
                    "SELECT finding_node_id FROM v8_inbox_markers WHERE arrow_id = ?1",
                    params![aid],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or_else(|| StoreError::EdgeNotFound(aid.to_owned()))?
            } else {
                return Err(StoreError::InvalidInput(
                    "resolve_inbox_item requires `arrow_id` or `finding_node_id`".into(),
                ));
            };

            let markers: Vec<(String, String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT arrow_id, anchor_id, species, inbox_state \
                     FROM v8_inbox_markers WHERE finding_node_id = ?1 ORDER BY arrow_id",
                )?;
                let rows = stmt.query_map(params![finding_node_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            if markers.is_empty() {
                return Err(StoreError::PostNotFound(finding_node_id));
            }

            let now = now_ms();
            let species = markers[0].2.clone();
            let affected_arrows: Vec<String> = markers.iter().map(|m| m.0.clone()).collect();
            let anchor_ids: Vec<String> = markers.iter().map(|m| m.1.clone()).collect();

            // Fail closed on silenced, private/pruned, or already-dismissed findings.
            if !endpoint_is_non_vault_only_in(tx, &finding_node_id, true)?
                || markers.iter().all(|m| m.3 == "dismissed")
            {
                return Err(StoreError::PostNotFound(finding_node_id));
            }
            for anc in &anchor_ids {
                if !endpoint_is_non_vault_only_in(tx, anc, true)? {
                    return Err(StoreError::PostNotFound(finding_node_id));
                }
            }
            if req.action == InboxAction::Promote
                && markers.iter().any(|m| m.3 == "promoted")
            {
                return Err(StoreError::InvalidInput(format!(
                    "finding `{finding_node_id}` is already promoted"
                )));
            }

            let mut promoted_arrow_id = None;
            let mut promoted_meme_id = None;
            let mut tagged_member_count = None;
            let mut planted_flags = Vec::new();

            match req.action {
                InboxAction::Acknowledge => {
                    if req.theme_label.is_some() {
                        return Err(StoreError::InvalidInput(
                            "theme_label is only valid when promoting a theme_proposal finding"
                                .into(),
                        ));
                    }
                    tx.execute(
                        "UPDATE v8_inbox_markers \
                         SET inbox_state = 'acknowledged', updated_at = ?1 \
                         WHERE finding_node_id = ?2",
                        params![now, finding_node_id],
                    )?;
                }
                InboxAction::Promote => {
                    let finding_meta_val: Option<Value> = tx
                        .query_row(
                            "SELECT meta_json FROM nodes WHERE id = ?1",
                            params![finding_node_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok());

                    let theme_proposal = if req.promote_edge.is_none() {
                        finding_meta_val
                            .as_ref()
                            .and_then(|v| v.get("theme_proposal"))
                            .cloned()
                            .and_then(|v| {
                                serde_json::from_value::<super::themes::ThemeProposalPayload>(v)
                                    .ok()
                            })
                    } else {
                        None
                    };

                    if req.theme_label.is_some() && theme_proposal.is_none() {
                        return Err(StoreError::InvalidInput(
                            "theme_label is only valid when promoting a theme_proposal finding without promote_edge"
                                .into(),
                        ));
                    }

                    if let Some(proposal) = theme_proposal {
                        // 1. Determine final label (optional human rename override) and validate
                        //    strictly via `normalize_theme_label` (never silently falling back on
                        //    whitespace/control-only overrides).
                        let clean_label = match req.theme_label.as_deref() {
                            Some(raw) => {
                                super::themes::normalize_theme_label(raw).ok_or_else(|| {
                                    StoreError::InvalidInput(format!(
                                        "invalid or excluded theme label `{raw}`"
                                    ))
                                })?
                            }
                            None => super::themes::normalize_theme_label(&proposal.theme_label)
                                .ok_or_else(|| {
                                    StoreError::InvalidInput(format!(
                                        "invalid or excluded theme label `{}`",
                                        proposal.theme_label
                                    ))
                                })?,
                        };

                        // 2. Mint or reuse human-signed `canon` `#meme`.
                        let meme_out = super::protocol::ensure_meme_with_formula_in_tx(
                            tx,
                            &clean_label,
                            true,
                            None,
                            now,
                        )?;
                        let meme_id = meme_out.node.id.clone();
                        let meme_label = meme_out.node.content.clone();
                        let (root_pubkey, _) = root_seed(tx)?;

                        // 3. Wire Hasse parent edge (`parent_meme_id -> meme_id`) when valid & acyclic.
                        if let Some(parent_meme_id) = proposal
                            .parent_meme_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if parent_meme_id != meme_id
                                && endpoint_is_non_vault_only_in(tx, parent_meme_id, true)?
                                && is_readable_meme_or_motif_in_conn(tx, parent_meme_id)?
                            {
                                let hasse_arrow_type = if proposal
                                    .hasse_relation
                                    .trim()
                                    .eq_ignore_ascii_case("abstracts")
                                {
                                    ArrowType::Abstracts
                                } else {
                                    ArrowType::Namespaced("stet:entails".into())
                                };
                                let no_hasse_cycle = !hasse_partial_order_would_cycle_in_tx(
                                    tx,
                                    parent_meme_id,
                                    &meme_id,
                                )?;
                                let already_exists = has_active_edge_in_tx(
                                    tx,
                                    parent_meme_id,
                                    &meme_id,
                                    ArrowRole::Associative,
                                    hasse_arrow_type.as_str(),
                                )?;
                                if no_hasse_cycle && !already_exists {
                                    let candidate = NewArrow {
                                        id: String::new(),
                                        source_id: parent_meme_id.to_owned(),
                                        target_id: meme_id.clone(),
                                        role: ArrowRole::Associative,
                                        arrow_type: hasse_arrow_type,
                                        author_pubkey: root_pubkey.clone(),
                                        status: ArrowStatus::Canon,
                                        rationale: Some(format!(
                                            "promoted theme #{meme_label} from {species}"
                                        )),
                                        meta_json: Some(
                                            json!({
                                                "origin": format!("promoted_from_crawler:{species}"),
                                                "finding_node_id": finding_node_id,
                                            })
                                            .to_string(),
                                        ),
                                        valid_from: now,
                                        valid_until: None,
                                        created_at: now,
                                    };
                                    let expected_id =
                                        super::densify::compute_expected_arrow_id(&candidate)?;
                                    if arrow_in_tx(tx, &expected_id)?.is_none() {
                                        let minted =
                                            insert_arrow_returning_id_in_tx(tx, &candidate)?;
                                        insert_root_attestation_in_tx(
                                            tx,
                                            &minted,
                                            AttestationStanding::Canon,
                                            None,
                                            now,
                                        )?;
                                        upsert_witness_if_source_node_in_tx(
                                            tx,
                                            parent_meme_id,
                                            &minted,
                                            true,
                                            now,
                                        )?;
                                        promoted_arrow_id = Some(minted);
                                    }
                                }
                            }
                        }

                        // 4. Re-verify EVERY member in-tx (TOCTOU privacy & quarantine guard)
                        //    and wire `tagged_with` -> `meme_id`:
                        //    - Verified leading exemplars (`raw_idx < canon_cap`): human-signed
                        //      `Canon` + attestation + witness; tail members never slide into
                        //      `Canon` slots even if an exemplar later becomes unreadable.
                        //    - Tail members (up to 32 valid total): bot-signed `Proposed` via
                        //      `stet:theme_promoter`.
                        let canon_cap = proposal
                            .canon_exemplar_count
                            .min(super::themes::CANON_EXEMPLAR_TAG_CAP);
                        let mut seen_members: BTreeSet<&str> = BTreeSet::new();
                        let mut bot_pubkey_cache: Option<String> = None;
                        let mut valid_total = 0usize;
                        let mut newly_tagged = 0usize;

                        for (raw_idx, raw_mid) in proposal.member_node_ids.iter().enumerate() {
                            if valid_total >= super::themes::MAX_PROPOSED_MEMBER_IDS {
                                break;
                            }
                            let mid = raw_mid.trim();
                            if mid.is_empty() || mid == meme_id || !seen_members.insert(mid) {
                                continue;
                            }
                            if !endpoint_is_non_vault_only_in(tx, mid, true)?
                                || !is_promotable_theme_member_in_conn(tx, mid)?
                            {
                                continue;
                            }
                            valid_total += 1;

                            if has_active_edge_in_tx(
                                tx,
                                mid,
                                &meme_id,
                                ArrowRole::Associative,
                                ArrowType::TaggedWith.as_str(),
                            )? {
                                continue;
                            }

                            let is_canon_exemplar = raw_idx < canon_cap;
                            let (author_pubkey, status, rationale) = if is_canon_exemplar {
                                (
                                    root_pubkey.clone(),
                                    ArrowStatus::Canon,
                                    format!("promoted theme #{meme_label} exemplar"),
                                )
                            } else {
                                let bot_pk = match &bot_pubkey_cache {
                                    Some(pk) => pk.clone(),
                                    None => {
                                        let actor = ensure_derived_actor_in_tx(
                                            tx,
                                            AuthorRole::Bot,
                                            super::themes::THEME_PROMOTER_BOT_LABEL,
                                        )?;
                                        bot_pubkey_cache = Some(actor.pubkey.clone());
                                        actor.pubkey
                                    }
                                };
                                (
                                    bot_pk,
                                    ArrowStatus::Proposed,
                                    format!("promoted theme #{meme_label} cluster member"),
                                )
                            };

                            let candidate = NewArrow {
                                id: String::new(),
                                source_id: mid.to_owned(),
                                target_id: meme_id.clone(),
                                role: ArrowRole::Associative,
                                arrow_type: ArrowType::TaggedWith,
                                author_pubkey,
                                status,
                                rationale: Some(rationale),
                                meta_json: Some(
                                    json!({
                                        "origin": format!("promoted_from_crawler:{species}"),
                                        "finding_node_id": finding_node_id,
                                    })
                                    .to_string(),
                                ),
                                valid_from: now,
                                valid_until: None,
                                created_at: now,
                            };
                            let expected_id =
                                super::densify::compute_expected_arrow_id(&candidate)?;
                            if arrow_in_tx(tx, &expected_id)?.is_some() {
                                continue;
                            }
                            let aid = insert_arrow_returning_id_in_tx(tx, &candidate)?;
                            if is_canon_exemplar {
                                insert_root_attestation_in_tx(
                                    tx,
                                    &aid,
                                    AttestationStanding::Canon,
                                    None,
                                    now,
                                )?;
                            }
                            upsert_witness_if_source_node_in_tx(tx, mid, &aid, true, now)?;
                            newly_tagged += 1;
                        }

                        promoted_meme_id = Some(meme_id);
                        tagged_member_count = Some(newly_tagged);
                    } else {
                        let edge_spec = match req.promote_edge {
                            Some(se) => Some(se),
                            None => finding_meta_val
                                .as_ref()
                                .and_then(|v| v.get("suggested_edge").cloned())
                                .and_then(|v| serde_json::from_value::<SuggestedEdge>(v).ok()),
                        };
                        if let Some(se) = edge_spec {
                            let (root_pubkey, _) = root_seed(tx)?;
                            let minted = insert_arrow_returning_id_in_tx(
                                tx,
                                &NewArrow {
                                    id: String::new(),
                                    source_id: se.source_id.clone(),
                                    target_id: se.target_id.clone(),
                                    role: se.role,
                                    arrow_type: se.arrow_type,
                                    author_pubkey: root_pubkey,
                                    status: ArrowStatus::Canon,
                                    rationale: Some(se.rationale),
                                    meta_json: Some(
                                        json!({
                                            "origin": format!("promoted_from_crawler:{species}"),
                                            "finding_node_id": finding_node_id,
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
                                &minted,
                                AttestationStanding::Canon,
                                None,
                                now,
                            )?;
                            upsert_witness_if_source_node_in_tx(
                                tx,
                                &se.source_id,
                                &minted,
                                true,
                                now,
                            )?;
                            promoted_arrow_id = Some(minted);
                        }
                    }
                    tx.execute(
                        "UPDATE v8_inbox_markers \
                         SET inbox_state = 'promoted', updated_at = ?1 \
                         WHERE finding_node_id = ?2",
                        params![now, finding_node_id],
                    )?;
                    for anc in &anchor_ids {
                        if let Ok(flag) = set_memome_flag_in_tx(
                            tx,
                            &SetMemomeFlagRequest {
                                target_id: anc.clone(),
                                species: Some(species.clone()),
                                mark_kind: Some(FlagMarkKind::Affinity),
                                polarity: FlagPolarity::Promote,
                                strength: Some(1.5),
                                reason: Some(format!(
                                    "human promoted crawler finding {finding_node_id}"
                                )),
                                half_life_ms: Some(PROMOTE_SCENT_TTL_MS / 2),
                                ttl_ms: Some(PROMOTE_SCENT_TTL_MS),
                                source: Some(FlagSource::System),
                            },
                            false,
                        ) {
                            planted_flags.push(flag);
                        }
                    }
                }
                InboxAction::Dismiss => {
                    if req.theme_label.is_some() {
                        return Err(StoreError::InvalidInput(
                            "theme_label is only valid when promoting a theme_proposal finding"
                                .into(),
                        ));
                    }
                    // 1. Delete mutable crawler anchor arrows cleanly (cascades inbox markers).
                    for aid in &affected_arrows {
                        let _ = delete_arrow_in_tx(
                            tx,
                            &DeleteArrowRequest {
                                arrow_id: aid.clone(),
                                actor_pubkey: None,
                                cascade_meta_arrows: Some(true),
                            },
                        )?;
                    }
                    // 2. Exosome silencing: mark the immutable crawler `trace_gloss` pruned in
                    //    mutable `local_meta_json` and purge it from vector indexes so dismissed
                    //    crawler noise never pollutes `search_field`.
                    tx.execute(
                        "UPDATE nodes \
                         SET local_meta_json = json_set(local_meta_json, '$.ui_state', 'pruned') \
                         WHERE id = ?1 AND kind = 'trace_gloss'",
                        params![finding_node_id],
                    )?;
                    let _ = tx.execute(
                        "DELETE FROM nodes_vec WHERE node_id = ?1",
                        params![finding_node_id],
                    );
                    let _ = tx.execute(
                        "DELETE FROM nodes_semantic_vec WHERE node_id = ?1",
                        params![finding_node_id],
                    );
                    let _ = tx.execute(
                        "DELETE FROM v8_embedding_meta WHERE node_id = ?1",
                        params![finding_node_id],
                    );

                    // 3. Plant inhibitory binding cooldown for this species on anchored targets.
                    let ttl_ms = req.inhibit_ttl_ms.or(Some(DISMISS_INHIBIT_TTL_MS));
                    let hl_ms = ttl_ms.map(|t| (t / 3).max(1));
                    for anc in &anchor_ids {
                        if let Ok(flag) = set_memome_flag_in_tx(
                            tx,
                            &SetMemomeFlagRequest {
                                target_id: anc.clone(),
                                species: Some(species.clone()),
                                mark_kind: Some(FlagMarkKind::Affinity),
                                polarity: FlagPolarity::Inhibit,
                                strength: Some(3.0),
                                reason: Some(format!(
                                    "human dismissed crawler finding {finding_node_id}"
                                )),
                                half_life_ms: hl_ms,
                                ttl_ms,
                                source: Some(FlagSource::System),
                            },
                            false,
                        ) {
                            planted_flags.push(flag);
                        }
                    }
                }
            }

            Ok(ResolveInboxItemOutcome {
                finding_node_id,
                action: req.action,
                affected_arrows,
                promoted_arrow_id,
                promoted_meme_id,
                tagged_member_count,
                planted_flags,
            })
        })
    }
}

fn is_readable_node_in_conn(conn: &Connection, node_id: &str) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT 1 \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 \
           AND {READABLE_PREDICATE} \
         LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![node_id], |_| Ok(true))
        .optional()?
        .unwrap_or(false))
}

fn is_readable_meme_or_motif_in_conn(conn: &Connection, node_id: &str) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT 1 \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 \
           AND n.kind IN ('meme', 'motif') \
           AND {READABLE_PREDICATE} \
         LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![node_id], |_| Ok(true))
        .optional()?
        .unwrap_or(false))
}

pub(crate) fn is_promotable_theme_member_in_conn(
    conn: &Connection,
    node_id: &str,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT 1 \
         FROM nodes n \
         JOIN node_effective_visibility ev ON ev.node_id = n.id \
         WHERE n.id = ?1 \
           AND n.kind IN ('block', 'turn_user', 'turn_assistant') \
           AND {READABLE_PREDICATE} \
           AND (n.kind <> 'turn_assistant' OR {ACTIVE_HUMAN_PREFERENCE_TARGET_EXISTS}) \
         LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![node_id], |_| Ok(true))
        .optional()?
        .unwrap_or(false))
}

fn has_active_edge_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    role: ArrowRole,
    arrow_type: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM arrows \
             WHERE source_id = ?1 \
               AND target_id = ?2 \
               AND role = ?3 \
               AND type = ?4 \
               AND status <> 'pruned' \
               AND valid_until IS NULL \
             LIMIT 1",
            params![source_id, target_id, role.as_str(), arrow_type],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false))
}

fn hasse_partial_order_would_cycle_in_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
) -> Result<bool, StoreError> {
    if source_id == target_id {
        return Ok(true);
    }
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT source_id, target_id FROM arrows \
             WHERE status <> 'pruned' \
               AND valid_until IS NULL \
               AND role IN ('associative', 'structural') \
               AND type IN ('stet:entails', 'stet:premise_of', 'abstracts', 'member_of', 'supersedes', 'synthesizes')",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (s, t) = row?;
            adj.entry(s).or_default().push(t);
        }
    }
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    visited.insert(target_id.to_owned());
    queue.push_back(target_id.to_owned());
    while let Some(cur) = queue.pop_front() {
        if cur == source_id {
            return Ok(true);
        }
        if let Some(nexts) = adj.get(&cur) {
            for nxt in nexts {
                if visited.insert(nxt.clone()) {
                    queue.push_back(nxt.clone());
                }
            }
        }
    }
    Ok(false)
}

/// Fail-closed privacy ratchet for crawler findings: whenever any node transitions to
/// `vault_only` or `off_the_record`, elevate every crawler finding referencing that node (via
/// `v8_inbox_markers.anchor_id` or `meta_json.anchor_ids`) to `vault_only`, propagate upward &
/// purge its vectors (`nodes_vec` / `nodes_semantic_vec`), prune its outgoing associative arrows,
/// and mark its unread/surfaced inbox markers `dismissed` so neither `search_field` nor
/// `get_subconscious_inbox` can leak newly private excerpts.
pub(crate) fn silence_crawler_findings_for_private_anchors_in_tx(
    tx: &Transaction<'_>,
) -> Result<usize, StoreError> {
    let now = now_ms();
    let mut candidate_findings: BTreeSet<String> = BTreeSet::new();

    // 1. Check active/non-vault_only marker rows via `endpoint_is_non_vault_only_in` (which
    //    handles BOTH node anchors and higher-order arrow anchors fail-closed without falsely
    //    silencing public arrow-anchored findings).
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT m.finding_node_id, m.anchor_id \
             FROM v8_inbox_markers m \
             LEFT JOIN node_effective_visibility fev ON fev.node_id = m.finding_node_id \
             WHERE COALESCE(fev.effective_visibility, '') <> 'vault_only' \
                OR m.inbox_state IN ('unread', 'surfaced')",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (fid, anchor_id) in rows {
            if candidate_findings.contains(&fid) {
                continue;
            }
            if !super::endpoint_is_non_vault_only_in(tx, &anchor_id, false)? {
                candidate_findings.insert(fid);
            }
        }
    }

    // 2. Also scan non-`vault_only` crawler findings whose `meta_json.anchor_ids` or `walk_path`
    //    mentions a private node (covers any finding whose marker rows were incomplete).
    {
        let mut stmt = tx.prepare(
            "SELECT n.id, n.meta_json \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.kind = 'trace_gloss' \
               AND ev.effective_visibility <> 'vault_only' \
               AND COALESCE(json_extract(n.local_meta_json, '$.crawler_finding'), \
                            json_extract(n.meta_json, '$.crawler_finding'), 0) <> 0",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (fid, meta_raw) in rows {
            if candidate_findings.contains(&fid) {
                continue;
            }
            let meta_val: Value = serde_json::from_str(&meta_raw)
                .unwrap_or_else(|_| Value::Object(Default::default()));
            let mut touches_private = false;
            for key in ["anchor_ids", "walk_path"] {
                if let Some(arr) = meta_val.get(key).and_then(Value::as_array) {
                    for entry in arr.iter().filter_map(Value::as_str) {
                        if !super::endpoint_is_non_vault_only_in(tx, entry, false)? {
                            touches_private = true;
                            break;
                        }
                    }
                }
                if touches_private {
                    break;
                }
            }
            if touches_private {
                candidate_findings.insert(fid);
            }
        }
    }

    let mut silenced = 0usize;
    for fid in &candidate_findings {
        tx.execute(
            "UPDATE nodes SET visibility = 'vault_only', publish_after = NULL WHERE id = ?1",
            params![fid],
        )?;
        super::schema::propagate_effective_visibility_upward_in_tx(tx, fid, 4)?;
        tx.execute(
            "UPDATE arrows SET status = 'pruned' WHERE source_id = ?1 AND status <> 'pruned'",
            params![fid],
        )?;
        tx.execute(
            "UPDATE v8_inbox_markers \
             SET inbox_state = 'dismissed', updated_at = ?1 \
             WHERE finding_node_id = ?2 AND inbox_state IN ('unread', 'surfaced')",
            params![now, fid],
        )?;
        silenced += 1;
    }

    Ok(silenced)
}
