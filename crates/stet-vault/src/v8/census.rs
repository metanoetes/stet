//! Unified 30-Prompt *Genesis Census v1* (`stet-core/v1`), Living Credo renderer, and cross-mind
//! `.stet.jsonl` Census diffing.
//!
//! Shares the exact 30 Tier 1–3 prompts (`T1.01`..`T3.10`), Option A / Option B texts, RFC 8785 JCS
//! content-addressed prompt/option IDs, and `meta` schema (`census_id = "genesis-census-v1"`,
//! `census_code`, `census_role`, `census_option_key`, `census_prompt_jcs_id`) with
//! `packages/dsh-plugin-stet/src/v8-census.js` so CLI (`stet census`), MCP (`stet-mcp`), and DSH
//! (`@stet/dsh-plugin-stet`) operate seamlessly on one graph.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

use super::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, NewArrow, NewNode, Node, NodeKind, Visibility,
};
use super::protocol::{
    export_jsonl_in_conn, upsert_witness_if_source_node_in_tx, verify_wire_record,
};
use super::trace::{extract_trace_commitment, TraceCommitment};
use super::{
    arrow_in_tx, insert_arrow_returning_id_in_tx, insert_node_with_local_meta_in_tx, node_in_tx,
    now_ms, root_seed, row_to_arrow, row_to_node, signing, Vault, ARROW_COLUMNS, NODE_COLUMNS,
};
use crate::store::StoreError;

/// Frozen Census identifier shared with `v8-census.js`.
pub const GENESIS_CENSUS_ID: &str = "genesis-census-v1";
/// Canonical synthetic zero pubkey used only to compute deterministic catalog JCS IDs.
pub const GENESIS_CENSUS_AUTHOR_PUBKEY: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
/// Fixed catalog epoch (Unix ms) matching `GENESIS_CENSUS_EPOCH_MS` in `v8-census.js`.
pub const GENESIS_CENSUS_EPOCH_MS: i64 = 1_766_361_600_000;
/// Human-facing title of *Genesis Census v1*.
pub const GENESIS_CENSUS_TITLE: &str = "Genesis Census v1";

struct RawPrompt {
    tier: u8,
    code: &'static str,
    topic: &'static str,
    prompt: &'static str,
    options: [&'static str; 2],
}

const RAW_PROMPTS: [RawPrompt; 30] = [
    // Tier 1: Calibration & Taste (10 prompts, default 'staged')
    RawPrompt {
        tier: 1,
        code: "T1.01",
        topic: "Epistemic Trust",
        prompt: "What earns your intellectual trust fastest in an unfamiliar writer or thinker?",
        options: [
            "Concrete skin-in-the-game & falsifiable claims",
            "Careful steelmanning of rival positions",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.02",
        topic: "Feedback Posture",
        prompt: "When an editor or AI critiques your draft, what pushback sharpens your thinking versus derails it?",
        options: [
            "Point out hidden contradictions & weak premises",
            "Suggest structural cuts without rewriting my voice",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.03",
        topic: "Prose Compression",
        prompt: "Which quality matters more in writing you return to: compression that trusts the reader, or exhaustive clarity?",
        options: [
            "Dense compression that rewards re-reading",
            "Explicit step-by-step clarity with zero ambiguity",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.04",
        topic: "Boredom Signal",
        prompt: "What recurring trope or tone in contemporary writing makes you close the tab immediately?",
        options: [
            "Hedged consensus throat-clearing with no thesis",
            "Performative certainty outrunning the evidence",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.05",
        topic: "Uncertainty Boundary",
        prompt: "How should a writer mark the boundary between hard-won conviction and live speculation?",
        options: [
            "Separate load-bearing axioms from open bets explicitly",
            "Let confidence show through precision of examples",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.06",
        topic: "Revision Instinct",
        prompt: "When a draft feels wrong, what is your most reliable first editorial move?",
        options: [
            "Cut the opening throat-clearing until the real claim appears",
            "Start a clean sibling branch and rewrite from memory",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.07",
        topic: "Productive Disagreement",
        prompt: "What distinguishes a generative contradiction from sterile polemic?",
        options: [
            "Both sides agree on the test that would prove them wrong",
            "Disagreement surfaces a deeper unstated value trade-off",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.08",
        topic: "AI Authorship Line",
        prompt: "Where do you draw the strict boundary between welcome AI scaffolding and authorship you refuse to delegate?",
        options: [
            "AI may interrogate, retrieve, and challenge — never draft my canon sentences",
            "AI may propose local line edits if every acceptance is explicitly curated",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.09",
        topic: "Evidence Floor",
        prompt: "Which form of witness moves your priors most decisively when stakes are real?",
        options: [
            "A working artifact or lived track record under constraint",
            "Mechanistic explanation paired with historical base rates",
        ],
    },
    RawPrompt {
        tier: 1,
        code: "T1.10",
        topic: "Benchmark of Depth",
        prompt: "What quality separates enduring foundational work from clever commentary in your field?",
        options: [
            "New primitives that compress previously disconnected problems",
            "Honest accounting of failure modes others sweep aside",
        ],
    },
    // Tier 2: Foundations & Tensions (10 prompts, default 'staged')
    RawPrompt {
        tier: 2,
        code: "T2.01",
        topic: "Agency vs. Structure",
        prompt: "Where do people around you systematically misjudge structural constraint versus individual agency?",
        options: [
            "Overestimating short-term freedom while underestimating multi-year agency",
            "Blaming incentives for choices that mostly require courage",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.02",
        topic: "Beauty vs. Utility",
        prompt: "When craft elegance and shipping velocity collide, what rule decides which yields?",
        options: [
            "Keep data invariants & boundaries uncompromising; iterate rough surfaces",
            "Ship the smallest end-to-end truth first, then refine ruthlessly",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.03",
        topic: "Institutional Renewal",
        prompt: "How do obsolete institutions actually get replaced when reform stalls?",
        options: [
            "Small verifiable protocols & exit paths that make the old gatekeeper irrelevant",
            "High-trust counter-institutions with strict standards of entry",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.04",
        topic: "Era Blindspot",
        prompt: "Which consensus habit of this decade will look most provincial thirty years from now?",
        options: [
            "Treating algorithmic feeds & engagement metrics as public discourse",
            "Outsourcing personal judgment and voice to frictionless synthesis",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.05",
        topic: "Reversed Conviction",
        prompt: "When you have genuinely reversed a major belief, what actually caused the turn?",
        options: [
            "First-hand collision with a reality my model could not explain away",
            "A single steelmanned counterexample that broke a hidden premise",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.06",
        topic: "Technology & Attention",
        prompt: "What human capacity is most endangered by zero-friction generation, and how should tools defend it?",
        options: [
            "Sustained negative-space wrestling before premature closure",
            "Cryptographic & cultural distinction between lived craft and synthetic flood",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.07",
        topic: "Scale vs. Coherence",
        prompt: "Why do most intellectual and creative communities dilute as they scale?",
        options: [
            "Replacing shared taste & work proofs with status signaling",
            "Optimizing for legibility to newcomers over depth among practitioners",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.08",
        topic: "Truth vs. Legibility",
        prompt: "Where does making an idea legible to metrics destroy the very thing that made it true?",
        options: [
            "Reducing tacit judgment & mentorship to standardized rubrics",
            "Flattening productive minority dissent into averaged consensus",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.09",
        topic: "Live Dialectic",
        prompt: "Which pair of competing goods do you refuse to collapse into a single slogan?",
        options: [
            "Radical local privacy paired with open verifiable public discourse",
            "Deep reverence for tradition paired with unsentimental invention",
        ],
    },
    RawPrompt {
        tier: 2,
        code: "T2.10",
        topic: "Craft Invariant",
        prompt: "What non-obvious invariant in serious work do amateurs routinely treat as optional?",
        options: [
            "Preserving negative space — knowing what you rejected and why",
            "Owning the full feedback loop from first draft to real-world failure",
        ],
    },
    // Tier 3: Inner Chamber (10 prompts, default 'vault_only')
    RawPrompt {
        tier: 3,
        code: "T3.01",
        topic: "Zero-Applause Work",
        prompt: "What would you spend five years writing or building even if it could never carry your name?",
        options: [
            "A quiet tool or body of notes that outlives my own career",
            "Mastering one hard craft strictly for the people closest to me",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.02",
        topic: "Private Vow",
        prompt: "What personal line in the sand governs your choices when status or money pushes the other way?",
        options: [
            "Never publish or sign a claim I would not defend under cross-examination",
            "Never trade sovereign time and inner honesty for institutional applause",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.03",
        topic: "Gradual Drift Fear",
        prompt: "Which part of your voice or character are you most vigilant against losing gradually without noticing?",
        options: [
            "The willingness to look foolish while pursuing an unfashionable question",
            "Unperformed tenderness and presence outside productive output",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.04",
        topic: "Unpaid Intellectual Debt",
        prompt: "What debt to a teacher, writer, or tradition do you feel most obligated to carry forward?",
        options: [
            "Passing on uncompromising standards without bitterness or gatekeeping",
            "Finishing an inquiry my predecessors opened but could not complete",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.05",
        topic: "Formative Friction",
        prompt: "What kind of failure or setback taught you something comfort never could?",
        options: [
            "Building the wrong thing convincingly until reality forced a clean slate",
            "Losing external validation and discovering which convictions remained",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.06",
        topic: "Avoidance Audit",
        prompt: "Why are you holding back on the one essay or commitment you keep postponing?",
        options: [
            "Finishing it would make an irreversible claim I must then live up to",
            "The honest version contradicts the persona people currently reward me for",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.07",
        topic: "Recurring Mental Rut",
        prompt: "What loop in your private drafts do you most want an honest mirror to interrupt?",
        options: [
            "Over-architecting meta-frameworks to delay making a vulnerable first claim",
            "Re-litigating old arguments instead of moving to the next frontier",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.08",
        topic: "Halved Horizon",
        prompt: "If your remaining creative window were halved tomorrow, what obligation would you drop first?",
        options: [
            "Defensive maintenance work done only to keep options open",
            "Arguments with audiences I have no real desire to persuade",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.09",
        topic: "Solitude Truth",
        prompt: "What truth is obvious to you in solitude that you still soften in polite company?",
        options: [
            "Most busywork is consensual distraction from a handful of decisive questions",
            "Depth requires deliberate exclusion of 99% of ambient noise",
        ],
    },
    RawPrompt {
        tier: 3,
        code: "T3.10",
        topic: "Single Surviving Claim",
        prompt: "If your body of work reduced to one verifiable sentence backed by how you lived, what direction should it point?",
        options: [
            "Left clearer primitives and truer witnesses than I inherited",
            "Kept human judgment, honesty, and craft sovereign under pressure",
        ],
    },
];

/// Canonical starter option in *Genesis Census v1*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusOptionSpec {
    pub option_id: String,
    pub key: String,
    pub label: String,
    pub text: String,
    pub unsigned_node: Value,
}

/// Canonical prompt in *Genesis Census v1*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusPromptSpec {
    pub index: usize,
    pub tier: u8,
    pub code: String,
    pub topic: String,
    pub prompt_id: String,
    pub default_visibility: Visibility,
    pub question: String,
    pub unsigned_node: Value,
    pub options: Vec<CensusOptionSpec>,
}

/// Return the 64-hex RFC 8785 JCS manifest ID matching `GENESIS_CENSUS_MANIFEST.id` in `v8-census.js`.
pub fn genesis_census_manifest_id() -> String {
    let prompt_ids: Vec<String> = genesis_census_catalog()
        .iter()
        .map(|p| p.prompt_id.clone())
        .collect();
    let unsigned_manifest = json!({
        "v": 1,
        "record": "node",
        "kind": "motif",
        "author_pubkey": GENESIS_CENSUS_AUTHOR_PUBKEY,
        "author_role": "human",
        "parent_id": Value::Null,
        "span": Value::Null,
        "content": "Genesis Census v1 — 30 content-addressed epistemic, foundational, and inner-chamber prompts.",
        "meta": {
            "stet_profile": "census.v1",
            "census_id": GENESIS_CENSUS_ID,
            "version": 1,
            "prompt_ids": prompt_ids,
        },
        "created_at": GENESIS_CENSUS_EPOCH_MS,
    });
    signing::domain_content_id_hex(signing::DOMAIN_NODE_V1, &unsigned_manifest)
}

/// Return the frozen 30-prompt *Genesis Census v1* catalog (identical JCS IDs to `v8-census.js`).
pub fn genesis_census_catalog() -> &'static [CensusPromptSpec] {
    static CATALOG: OnceLock<Vec<CensusPromptSpec>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        RAW_PROMPTS
            .iter()
            .enumerate()
            .map(|(idx, raw)| {
                let default_visibility = if raw.tier <= 2 {
                    Visibility::Staged
                } else {
                    Visibility::VaultOnly
                };
                let created_at = GENESIS_CENSUS_EPOCH_MS + (idx as i64);
                let unsigned_node = json!({
                    "v": 1,
                    "record": "node",
                    "kind": "block",
                    "author_pubkey": GENESIS_CENSUS_AUTHOR_PUBKEY,
                    "author_role": "human",
                    "parent_id": Value::Null,
                    "span": Value::Null,
                    "content": raw.prompt,
                    "meta": {
                        "census_id": GENESIS_CENSUS_ID,
                        "census_code": raw.code,
                        "census_role": "prompt",
                        "census_tier": raw.tier,
                        "topic": raw.topic,
                    },
                    "created_at": created_at,
                });
                let prompt_id =
                    signing::domain_content_id_hex(signing::DOMAIN_NODE_V1, &unsigned_node);
                let options = [("a", "A", raw.options[0]), ("b", "B", raw.options[1])]
                    .into_iter()
                    .map(|(key, label, text)| {
                        let unsigned_opt = json!({
                            "v": 1,
                            "record": "node",
                            "kind": "block",
                            "author_pubkey": GENESIS_CENSUS_AUTHOR_PUBKEY,
                            "author_role": "human",
                            "parent_id": prompt_id,
                            "span": Value::Null,
                            "content": text,
                            "meta": {
                                "census_id": GENESIS_CENSUS_ID,
                                "census_code": raw.code,
                                "census_role": "option",
                                "census_option_key": key,
                                "census_prompt_jcs_id": prompt_id,
                            },
                            "created_at": created_at,
                        });
                        let option_id =
                            signing::domain_content_id_hex(signing::DOMAIN_NODE_V1, &unsigned_opt);
                        CensusOptionSpec {
                            option_id,
                            key: key.to_owned(),
                            label: label.to_owned(),
                            text: text.to_owned(),
                            unsigned_node: unsigned_opt,
                        }
                    })
                    .collect();

                CensusPromptSpec {
                    index: idx + 1,
                    tier: raw.tier,
                    code: raw.code.to_owned(),
                    topic: raw.topic.to_owned(),
                    prompt_id,
                    default_visibility,
                    question: raw.prompt.to_owned(),
                    unsigned_node,
                    options,
                }
            })
            .collect()
    })
}

/// Find a prompt in *Genesis Census v1* by JCS `prompt_id`, `code` (`T1.01`), 1-based index (`1..=30`),
/// or slug (`p01` / `t1-01`).
pub fn find_census_prompt(selector: &str) -> Option<&'static CensusPromptSpec> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return None;
    }
    let catalog = genesis_census_catalog();
    if let Some(exact) = catalog
        .iter()
        .find(|p| p.prompt_id == trimmed || p.code.eq_ignore_ascii_case(trimmed))
    {
        return Some(exact);
    }
    if let Ok(idx) = trimmed.parse::<usize>() {
        return catalog.iter().find(|p| p.index == idx);
    }
    // Support slugs like `p01_...` or `census_p01_...` (not `T1.01` which already matched above).
    if let Some(rest) = trimmed
        .strip_prefix("census_p")
        .or_else(|| trimmed.strip_prefix('p'))
    {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(idx) = digits.parse::<usize>() {
            return catalog.iter().find(|p| p.index == idx);
        }
    }
    None
}

// ---- Census response enums & DTOs ---------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CensusAnswerMode {
    Vote,
    State,
    Fork,
}

impl CensusAnswerMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            CensusAnswerMode::Vote => "vote",
            CensusAnswerMode::State => "state",
            CensusAnswerMode::Fork => "fork",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "vote" => Some(CensusAnswerMode::Vote),
            "state" => Some(CensusAnswerMode::State),
            "fork" => Some(CensusAnswerMode::Fork),
            _ => None,
        }
    }
}

impl Serialize for CensusAnswerMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CensusAnswerMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CensusAnswerMode `{s}`")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CensusPreference {
    Prefers,
    Rejects,
}

impl CensusPreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            CensusPreference::Prefers => "prefers",
            CensusPreference::Rejects => "rejects",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "prefers" | "prefer" => Some(CensusPreference::Prefers),
            "rejects" | "reject" => Some(CensusPreference::Rejects),
            _ => None,
        }
    }
}

impl Serialize for CensusPreference {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CensusPreference {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CensusPreference `{s}`")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredoFormat {
    Markdown,
    Html,
    Jsonl,
}

impl CredoFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            CredoFormat::Markdown => "markdown",
            CredoFormat::Html => "html",
            CredoFormat::Jsonl => "jsonl",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Some(CredoFormat::Markdown),
            "html" => Some(CredoFormat::Html),
            "jsonl" => Some(CredoFormat::Jsonl),
            _ => None,
        }
    }
}

impl Serialize for CredoFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CredoFormat {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CredoFormat `{s}`")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusVoteView {
    pub option_key: String,
    pub target_node_id: String,
    pub preference: String,
    pub arrow_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusOptionView {
    pub option_id: String,
    pub key: String,
    pub label: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusPromptStatus {
    pub index: usize,
    pub tier: u8,
    pub code: String,
    pub topic: String,
    pub prompt_id: String,
    pub default_visibility: Visibility,
    pub question: String,
    pub options: Vec<CensusOptionView>,
    pub user_votes: Vec<CensusVoteView>,
    pub user_statements: Vec<Node>,
    pub user_forks: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusState {
    pub seeded: bool,
    pub census_id: String,
    pub manifest_id: String,
    pub title: String,
    pub total_prompts: usize,
    pub total_count: usize,
    pub answered_count: usize,
    pub prompts: Vec<CensusPromptStatus>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CensusAnswerRequest {
    pub prompt_id: String,
    pub mode: CensusAnswerMode,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub preference: Option<CensusPreference>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    #[serde(default)]
    pub supersedes_node_id: Option<String>,
    #[serde(default)]
    pub trace: Option<TraceCommitment>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CensusAnswerOutcome {
    pub prompt_id: String,
    pub code: String,
    pub mode: CensusAnswerMode,
    pub node: Node,
    pub arrow: Arrow,
    pub census_state: CensusState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivingCredo {
    pub census_id: String,
    pub author_pubkey: String,
    pub format: CredoFormat,
    pub included_prompts: usize,
    pub traced_count: usize,
    pub signed_count: usize,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusDiffItem {
    pub code: String,
    pub topic: String,
    pub prompt_id: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_value: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusDiffReport {
    pub census_id: String,
    pub trust_boundary: String,
    pub peer_pubkey: Option<String>,
    pub shared_answered_prompts: usize,
    pub agreements: Vec<CensusDiffItem>,
    pub divergences: Vec<CensusDiffItem>,
    pub tensions: Vec<CensusDiffItem>,
    pub forks: Vec<CensusDiffItem>,
    pub synthesis_opportunities: Vec<CensusDiffItem>,
}

// ---- Vault Census Implementation ----------------------------------------------------------

fn extract_meta_map(json_str: &str) -> serde_json::Map<String, Value> {
    match serde_json::from_str::<Value>(json_str) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    }
}

fn node_combined_meta(node: &Node) -> serde_json::Map<String, Value> {
    let mut map = extract_meta_map(&node.meta_json);
    for (k, v) in extract_meta_map(&node.local_meta_json) {
        map.entry(k).or_insert(v);
    }
    map
}

fn resolve_code_from_meta(
    meta: &serde_json::Map<String, Value>,
) -> Option<&'static CensusPromptSpec> {
    if let Some(code) = meta.get("census_code").and_then(Value::as_str) {
        if let Some(spec) = find_census_prompt(code) {
            return Some(spec);
        }
    }
    for key in ["census_prompt_jcs_id", "census_prompt_id", "prompt_id"] {
        if let Some(pid) = meta.get(key).and_then(Value::as_str) {
            if let Some(spec) = find_census_prompt(pid) {
                return Some(spec);
            }
        }
    }
    if let Some(slug) = meta.get("census_slug").and_then(Value::as_str) {
        if let Some(spec) = find_census_prompt(slug) {
            return Some(spec);
        }
    }
    None
}

fn load_all_nodes(conn: &Connection) -> Result<Vec<Node>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {NODE_COLUMNS} FROM nodes ORDER BY created_at, id"
    ))?;
    let rows = stmt.query_map([], row_to_node)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn load_all_arrows(conn: &Connection) -> Result<Vec<Arrow>, StoreError> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
    ))?;
    let rows = stmt.query_map([], row_to_arrow)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn census_state_in_conn(conn: &Connection) -> Result<CensusState, StoreError> {
    let nodes = load_all_nodes(conn)?;
    let arrows = load_all_arrows(conn)?;
    let catalog = genesis_census_catalog();

    let mut prompt_nodes_count = 0usize;
    let mut option_by_node_id: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut statements_by_code: BTreeMap<String, Vec<Node>> = BTreeMap::new();
    let mut forks_by_code: BTreeMap<String, Vec<Node>> = BTreeMap::new();

    for node in &nodes {
        let meta = node_combined_meta(node);
        let Some(spec) = resolve_code_from_meta(&meta) else {
            continue;
        };
        if meta.get("ui_state").and_then(Value::as_str) == Some("pruned") {
            continue;
        }
        let role = meta
            .get("census_role")
            .or_else(|| meta.get("census_mode"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match role {
            "prompt" => {
                prompt_nodes_count += 1;
            }
            "option" => {
                if let Some(opt_key) = meta.get("census_option_key").and_then(Value::as_str) {
                    option_by_node_id.insert(
                        node.id.clone(),
                        (spec.code.clone(), opt_key.to_ascii_lowercase()),
                    );
                }
            }
            "fork" => {
                forks_by_code
                    .entry(spec.code.clone())
                    .or_default()
                    .push(node.clone());
            }
            "answer" | "state" => {
                statements_by_code
                    .entry(spec.code.clone())
                    .or_default()
                    .push(node.clone());
            }
            _ if meta.get("essay").and_then(Value::as_bool) == Some(true) => {
                statements_by_code
                    .entry(spec.code.clone())
                    .or_default()
                    .push(node.clone());
            }
            _ => {}
        }
    }

    let mut votes_by_code: BTreeMap<String, Vec<CensusVoteView>> = BTreeMap::new();
    for arrow in &arrows {
        if arrow.status == ArrowStatus::Pruned || arrow.valid_until.is_some() {
            continue;
        }
        if arrow.role == ArrowRole::Preference
            && matches!(arrow.arrow_type, ArrowType::Prefers | ArrowType::Rejects)
        {
            if let Some((code, opt_key)) = option_by_node_id.get(&arrow.target_id) {
                votes_by_code
                    .entry(code.clone())
                    .or_default()
                    .push(CensusVoteView {
                        option_key: opt_key.clone(),
                        target_node_id: arrow.target_id.clone(),
                        preference: arrow.arrow_type.as_str().to_owned(),
                        arrow_id: arrow.id.clone(),
                    });
            }
        }
    }

    let mut answered_count = 0usize;
    let mut prompts = Vec::with_capacity(catalog.len());
    for spec in catalog {
        let mut stmts = statements_by_code.remove(&spec.code).unwrap_or_default();
        stmts.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let mut forks = forks_by_code.remove(&spec.code).unwrap_or_default();
        forks.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let votes = votes_by_code.remove(&spec.code).unwrap_or_default();
        if !votes.is_empty() || !stmts.is_empty() || !forks.is_empty() {
            answered_count += 1;
        }
        prompts.push(CensusPromptStatus {
            index: spec.index,
            tier: spec.tier,
            code: spec.code.clone(),
            topic: spec.topic.clone(),
            prompt_id: spec.prompt_id.clone(),
            default_visibility: spec.default_visibility,
            question: spec.question.clone(),
            options: spec
                .options
                .iter()
                .map(|o| CensusOptionView {
                    option_id: o.option_id.clone(),
                    key: o.key.clone(),
                    label: o.label.clone(),
                    text: o.text.clone(),
                })
                .collect(),
            user_votes: votes,
            user_statements: stmts,
            user_forks: forks,
        });
    }

    Ok(CensusState {
        seeded: prompt_nodes_count >= catalog.len(),
        census_id: GENESIS_CENSUS_ID.to_owned(),
        manifest_id: genesis_census_manifest_id(),
        title: GENESIS_CENSUS_TITLE.to_owned(),
        total_prompts: catalog.len(),
        total_count: catalog.len(),
        answered_count,
        prompts,
    })
}

fn ensure_prompt_node_in_tx(
    tx: &Transaction<'_>,
    spec: &CensusPromptSpec,
    root_pubkey: &str,
    visibility_override: Option<Visibility>,
) -> Result<Node, StoreError> {
    let nodes = load_all_nodes(tx)?;
    for n in nodes {
        let meta = node_combined_meta(&n);
        if meta.get("census_role").and_then(Value::as_str) == Some("prompt")
            && resolve_code_from_meta(&meta).is_some_and(|s| s.code == spec.code)
        {
            if let Some(vis) = visibility_override {
                if vis == Visibility::Public && n.visibility == Visibility::Staged {
                    tx.execute(
                        "UPDATE nodes SET visibility = 'public' WHERE id = ?1",
                        rusqlite::params![n.id],
                    )?;
                    super::schema::recompute_all_effective_visibility_in_tx(tx)?;
                    return node_in_tx(tx, &n.id)?
                        .ok_or_else(|| StoreError::Internal("prompt node vanished".into()));
                }
            }
            return Ok(n);
        }
    }

    let vis = visibility_override.unwrap_or(spec.default_visibility);
    let meta = json!({
        "census_id": GENESIS_CENSUS_ID,
        "census_code": spec.code,
        "census_role": "prompt",
        "census_tier": spec.tier,
        "topic": spec.topic,
        "census_prompt_jcs_id": spec.prompt_id,
    })
    .to_string();
    let created_at = GENESIS_CENSUS_EPOCH_MS + (spec.index as i64 - 1);
    let id = insert_node_with_local_meta_in_tx(
        tx,
        &NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: root_pubkey.to_owned(),
            parent_id: None,
            span: None,
            content: spec.question.clone(),
            visibility: vis,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(meta.clone()),
            created_at,
        },
        &meta,
    )?;
    node_in_tx(tx, &id)?.ok_or_else(|| StoreError::Internal("inserted prompt node vanished".into()))
}

fn ensure_option_node_in_tx(
    tx: &Transaction<'_>,
    spec: &CensusPromptSpec,
    opt: &CensusOptionSpec,
    prompt_node_id: &str,
    root_pubkey: &str,
    visibility_override: Option<Visibility>,
) -> Result<Node, StoreError> {
    let nodes = load_all_nodes(tx)?;
    for n in nodes {
        let meta = node_combined_meta(&n);
        if meta.get("census_role").and_then(Value::as_str) == Some("option")
            && meta.get("census_option_key").and_then(Value::as_str) == Some(opt.key.as_str())
            && resolve_code_from_meta(&meta).is_some_and(|s| s.code == spec.code)
        {
            if let Some(vis) = visibility_override {
                if vis != n.visibility {
                    tx.execute(
                        "UPDATE nodes SET visibility = ?1 WHERE id = ?2",
                        rusqlite::params![vis.as_str(), n.id],
                    )?;
                    super::schema::recompute_all_effective_visibility_in_tx(tx)?;
                    return node_in_tx(tx, &n.id)?
                        .ok_or_else(|| StoreError::Internal("option node vanished".into()));
                }
            }
            return Ok(n);
        }
    }

    let vis = visibility_override.unwrap_or(spec.default_visibility);
    let meta = json!({
        "census_id": GENESIS_CENSUS_ID,
        "census_code": spec.code,
        "census_role": "option",
        "census_option_key": opt.key,
        "census_prompt_jcs_id": spec.prompt_id,
    })
    .to_string();
    let created_at = GENESIS_CENSUS_EPOCH_MS + (spec.index as i64 - 1);
    let id = insert_node_with_local_meta_in_tx(
        tx,
        &NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: root_pubkey.to_owned(),
            parent_id: Some(prompt_node_id.to_owned()),
            span: None,
            content: opt.text.clone(),
            visibility: vis,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(meta.clone()),
            created_at,
        },
        &meta,
    )?;
    node_in_tx(tx, &id)?.ok_or_else(|| StoreError::Internal("inserted option node vanished".into()))
}

impl Vault {
    /// Seed all 30 *Genesis Census v1* prompts (and their 60 starter option nodes) idempotently.
    pub fn seed_genesis_census(&self) -> Result<CensusState, StoreError> {
        self.writer.write_value(|tx| {
            let (root_pubkey, _) = root_seed(tx)?;
            for spec in genesis_census_catalog() {
                let prompt_node = ensure_prompt_node_in_tx(tx, spec, &root_pubkey, None)?;
                for opt in &spec.options {
                    ensure_option_node_in_tx(tx, spec, opt, &prompt_node.id, &root_pubkey, None)?;
                }
            }
            census_state_in_conn(tx)
        })
    }

    /// Return current *Genesis Census v1* progress and per-prompt responses.
    pub fn census_state(&self) -> Result<CensusState, StoreError> {
        self.writer.read(census_state_in_conn)
    }

    /// Record a **Vote**, **State**, or **Fork** response on a *Genesis Census v1* prompt.
    pub fn answer_census(
        &self,
        request: CensusAnswerRequest,
    ) -> Result<CensusAnswerOutcome, StoreError> {
        self.writer.write_value(move |tx| {
            let spec = find_census_prompt(&request.prompt_id).ok_or_else(|| {
                StoreError::InvalidInput(format!(
                    "unknown Genesis Census prompt `{}`",
                    request.prompt_id
                ))
            })?;
            let (root_pubkey, _) = root_seed(tx)?;
            let vis = request.visibility.unwrap_or(spec.default_visibility);
            let prompt_vis_override = if vis == Visibility::Public {
                Some(Visibility::Public)
            } else {
                None
            };
            let prompt_node =
                ensure_prompt_node_in_tx(tx, spec, &root_pubkey, prompt_vis_override)?;
            let now = now_ms();

            let (result_node, result_arrow) = match request.mode {
                CensusAnswerMode::Vote => {
                    let target_sel = request
                        .target_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StoreError::InvalidInput(
                                "census vote requires target option (`A`, `B`, or option_id)"
                                    .into(),
                            )
                        })?;
                    let opt_spec = spec
                        .options
                        .iter()
                        .find(|o| {
                            o.option_id == target_sel
                                || o.key.eq_ignore_ascii_case(target_sel)
                                || o.label.eq_ignore_ascii_case(target_sel)
                        })
                        .ok_or_else(|| {
                            StoreError::InvalidInput(format!(
                                "unknown option `{target_sel}` for prompt {} (expected A or B)",
                                spec.code
                            ))
                        })?;
                    let opt_node = ensure_option_node_in_tx(
                        tx,
                        spec,
                        opt_spec,
                        &prompt_node.id,
                        &root_pubkey,
                        Some(vis),
                    )?;
                    let pref = request.preference.unwrap_or(CensusPreference::Prefers);
                    let arrow_type = match pref {
                        CensusPreference::Prefers => ArrowType::Prefers,
                        CensusPreference::Rejects => ArrowType::Rejects,
                    };
                    let arrow_meta = json!({
                        "census_id": GENESIS_CENSUS_ID,
                        "census_code": spec.code,
                        "census_option_key": opt_spec.key,
                        "census_prompt_jcs_id": spec.prompt_id,
                    })
                    .to_string();
                    let arrow_id = insert_arrow_returning_id_in_tx(
                        tx,
                        &NewArrow {
                            id: String::new(),
                            source_id: prompt_node.id.clone(),
                            target_id: opt_node.id.clone(),
                            role: ArrowRole::Preference,
                            arrow_type,
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(format!(
                                "Genesis Census {} option {}",
                                spec.code, opt_spec.label
                            )),
                            meta_json: Some(arrow_meta),
                            valid_from: now,
                            valid_until: None,
                            created_at: now,
                        },
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, &prompt_node.id, &arrow_id, true, now)?;
                    let arrow = arrow_in_tx(tx, &arrow_id)?
                        .ok_or_else(|| StoreError::Internal("vote arrow vanished".into()))?;
                    (opt_node, arrow)
                }
                CensusAnswerMode::State | CensusAnswerMode::Fork => {
                    let is_fork = request.mode == CensusAnswerMode::Fork;
                    let text = request
                        .content
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            StoreError::InvalidInput(format!(
                                "census {} requires non-empty content",
                                request.mode.as_str()
                            ))
                        })?;

                    let prior_state = census_state_in_conn(tx)?;
                    let prior_answer_id = request.supersedes_node_id.clone().or_else(|| {
                        if !is_fork {
                            prior_state
                                .prompts
                                .iter()
                                .find(|p| p.code == spec.code)
                                .and_then(|p| p.user_statements.first())
                                .map(|n| n.id.clone())
                        } else {
                            None
                        }
                    });

                    let mut meta_obj = json!({
                        "census_id": GENESIS_CENSUS_ID,
                        "census_code": spec.code,
                        "census_role": if is_fork { "fork" } else { "answer" },
                        "census_prompt_jcs_id": spec.prompt_id,
                    });
                    if let Some(tc) = request.trace {
                        let normalized = tc.normalized()?;
                        meta_obj["trace"] = serde_json::to_value(normalized)
                            .map_err(|e| StoreError::Internal(e.to_string()))?;
                    }
                    let meta_str = meta_obj.to_string();
                    let created_id = insert_node_with_local_meta_in_tx(
                        tx,
                        &NewNode {
                            id: String::new(),
                            kind: NodeKind::Block,
                            author_pubkey: root_pubkey.clone(),
                            parent_id: None,
                            span: None,
                            content: text.to_owned(),
                            visibility: vis,
                            publish_after: None,
                            heads: Vec::new(),
                            meta_json: Some(meta_str.clone()),
                            created_at: now,
                        },
                        &meta_str,
                    )?;

                    let arrow_type = if is_fork {
                        ArrowType::ForksFrom
                    } else {
                        ArrowType::RepliesTo
                    };
                    let rationale = if is_fork {
                        format!("Genesis Census {} prompt fork", spec.code)
                    } else {
                        format!("Genesis Census {} stated position", spec.code)
                    };
                    let arrow_id = insert_arrow_returning_id_in_tx(
                        tx,
                        &NewArrow {
                            id: String::new(),
                            source_id: created_id.clone(),
                            target_id: prompt_node.id.clone(),
                            role: ArrowRole::Causal,
                            arrow_type,
                            author_pubkey: root_pubkey.clone(),
                            status: ArrowStatus::Canon,
                            rationale: Some(rationale),
                            meta_json: Some(
                                json!({
                                    "census_id": GENESIS_CENSUS_ID,
                                    "census_code": spec.code,
                                    "census_prompt_jcs_id": spec.prompt_id,
                                })
                                .to_string(),
                            ),
                            valid_from: now,
                            valid_until: None,
                            created_at: now,
                        },
                    )?;
                    upsert_witness_if_source_node_in_tx(tx, &created_id, &arrow_id, true, now)?;

                    if let Some(prev_id) = prior_answer_id {
                        if prev_id != created_id && node_in_tx(tx, &prev_id)?.is_some() {
                            let _sup_id = insert_arrow_returning_id_in_tx(
                                tx,
                                &NewArrow {
                                    id: String::new(),
                                    source_id: created_id.clone(),
                                    target_id: prev_id,
                                    role: ArrowRole::Associative,
                                    arrow_type: ArrowType::Supersedes,
                                    author_pubkey: root_pubkey,
                                    status: ArrowStatus::Canon,
                                    rationale: Some(format!("Updated position on {}", spec.code)),
                                    meta_json: None,
                                    valid_from: now,
                                    valid_until: None,
                                    created_at: now,
                                },
                            )?;
                        }
                    }

                    let node = node_in_tx(tx, &created_id)?
                        .ok_or_else(|| StoreError::Internal("answer node vanished".into()))?;
                    let arrow = arrow_in_tx(tx, &arrow_id)?
                        .ok_or_else(|| StoreError::Internal("answer arrow vanished".into()))?;
                    (node, arrow)
                }
            };

            let state = census_state_in_conn(tx)?;
            Ok(CensusAnswerOutcome {
                prompt_id: spec.prompt_id.clone(),
                code: spec.code.clone(),
                mode: request.mode,
                node: result_node,
                arrow: result_arrow,
                census_state: state,
            })
        })
    }

    /// Render a portable **Living Credo** (`Markdown`, `Html`, or `Jsonl`).
    /// Strictly withholds `vault_only` (including Tier 3 Inner Chamber answers).
    pub fn render_living_credo(
        &self,
        format: CredoFormat,
        include_staged: bool,
    ) -> Result<LivingCredo, StoreError> {
        self.writer.read(move |conn| {
            let exported = export_jsonl_in_conn(conn, include_staged)?;
            let state = census_state_in_conn(conn)?;
            let allowed_vis = |v: Visibility| {
                v == Visibility::Public || (include_staged && v == Visibility::Staged)
            };

            let mut included_prompts = 0usize;
            let mut traced_count = 0usize;
            let mut signed_count = 0usize;
            let mut md_lines = vec![
                "# Living Credo".to_owned(),
                String::new(),
                format!("- **Author pubkey:** `{}`", exported.author_pubkey),
                format!("- **Census:** `{GENESIS_CENSUS_ID}`"),
                String::new(),
                "> *\"Here are my foundations, votes, and open tensions — fork or contradict any node.\"*".to_owned(),
                String::new(),
            ];
            let mut html_items = Vec::new();

            for p in &state.prompts {
                let stmts: Vec<&Node> = p
                    .user_statements
                    .iter()
                    .filter(|n| allowed_vis(n.visibility))
                    .collect();
                let forks: Vec<&Node> = p
                    .user_forks
                    .iter()
                    .filter(|n| allowed_vis(n.visibility))
                    .collect();
                // Check visible votes (target option node must be visible in exported records)
                let exported_ids: BTreeSet<&str> = exported
                    .records
                    .iter()
                    .filter_map(|r| r.get("id").and_then(Value::as_str))
                    .collect();
                let votes: Vec<&CensusVoteView> = p
                    .user_votes
                    .iter()
                    .filter(|v| exported_ids.contains(v.target_node_id.as_str()))
                    .collect();

                if stmts.is_empty() && forks.is_empty() && votes.is_empty() {
                    continue;
                }
                included_prompts += 1;
                md_lines.push(format!("## {} · {}", p.code, p.topic));
                md_lines.push(format!("_{}_", p.question));
                md_lines.push(String::new());

                for v in &votes {
                    signed_count += 1;
                    let opt_text = p
                        .options
                        .iter()
                        .find(|o| o.key == v.option_key)
                        .map(|o| o.text.as_str())
                        .unwrap_or("");
                    md_lines.push(format!(
                        "- **[signed · {} Option {}]** {}",
                        v.preference,
                        v.option_key.to_ascii_uppercase(),
                        opt_text
                    ));
                    html_items.push(format!(
                        "<li><strong>{} ({})</strong>: {} Option {} — {}</li>",
                        html_escape(&p.code),
                        html_escape(&p.topic),
                        html_escape(&v.preference),
                        html_escape(&v.option_key.to_ascii_uppercase()),
                        html_escape(opt_text)
                    ));
                }
                for n in &stmts {
                    let is_traced = extract_trace_commitment(n).is_some();
                    if is_traced {
                        traced_count += 1;
                    } else {
                        signed_count += 1;
                    }
                    let tier = if is_traced { "traced" } else { "signed" };
                    md_lines.push(format!("- **[{tier}]** {}", n.content));
                    html_items.push(format!(
                        "<li><strong>{} ({}) [{}]</strong>: {}</li>",
                        html_escape(&p.code),
                        html_escape(&p.topic),
                        tier,
                        html_escape(&n.content)
                    ));
                }
                for f in &forks {
                    let is_traced = extract_trace_commitment(f).is_some();
                    if is_traced {
                        traced_count += 1;
                    } else {
                        signed_count += 1;
                    }
                    let tier = if is_traced { "traced" } else { "signed" };
                    md_lines.push(format!("- **[{tier} · fork]** {}", f.content));
                    html_items.push(format!(
                        "<li><strong>{} ({}) [fork · {}]</strong>: {}</li>",
                        html_escape(&p.code),
                        html_escape(&p.topic),
                        tier,
                        html_escape(&f.content)
                    ));
                }
                md_lines.push(String::new());
            }

            let content = match format {
                CredoFormat::Markdown => md_lines.join("\n"),
                CredoFormat::Jsonl => exported.jsonl,
                CredoFormat::Html => format!(
                    "<!doctype html><html><head><meta charset=\"utf-8\"><title>Living Credo</title></head>\
                     <body><h1>Living Credo</h1><p>Author: <code>{}</code></p><ul>{}</ul></body></html>",
                    html_escape(&exported.author_pubkey),
                    html_items.join("")
                ),
            };

            Ok(LivingCredo {
                census_id: GENESIS_CENSUS_ID.to_owned(),
                author_pubkey: exported.author_pubkey,
                format,
                included_prompts,
                traced_count,
                signed_count,
                content,
            })
        })
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// ---- Cross-mind `.stet.jsonl` Census Diff -------------------------------------------------

#[derive(Default)]
struct ParsedSide {
    author_pubkey: Option<String>,
    votes: BTreeMap<String, Vec<(String, String)>>, // code -> Vec<(opt_key, prefers|rejects)>
    statements: BTreeMap<String, Vec<String>>,      // code -> Vec<content>
    forks: BTreeMap<String, Vec<String>>,           // code -> Vec<content>
}

fn parse_census_side(jsonl: &str, verify_sigs: bool) -> Result<ParsedSide, StoreError> {
    let mut side = ParsedSide::default();
    let mut option_nodes: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut raw_arrows: Vec<Value> = Vec::new();

    for (idx, line) in jsonl.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed).map_err(|e| {
            StoreError::InvalidInput(format!("invalid JSONL at line {}: {e}", idx + 1))
        })?;
        if verify_sigs {
            verify_wire_record(&val).map_err(|reason| {
                StoreError::InvalidInput(format!(
                    "unverified peer record at line {}: {reason}",
                    idx + 1
                ))
            })?;
        }
        let Some(obj) = val.as_object() else {
            continue;
        };
        let rec_kind = obj.get("record").and_then(Value::as_str).unwrap_or("");
        match rec_kind {
            "node" => {
                if side.author_pubkey.is_none() {
                    side.author_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
                let content = obj.get("content").and_then(Value::as_str).unwrap_or("");
                let Some(meta) = obj.get("meta").and_then(Value::as_object) else {
                    continue;
                };
                let Some(spec) = resolve_code_from_meta(meta) else {
                    continue;
                };
                let role = meta
                    .get("census_role")
                    .or_else(|| meta.get("census_mode"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match role {
                    "option" => {
                        if let Some(k) = meta.get("census_option_key").and_then(Value::as_str) {
                            option_nodes
                                .insert(id.to_owned(), (spec.code.clone(), k.to_ascii_lowercase()));
                        }
                    }
                    "answer" | "state" => {
                        side.statements
                            .entry(spec.code.clone())
                            .or_default()
                            .push(content.to_owned());
                    }
                    "fork" => {
                        side.forks
                            .entry(spec.code.clone())
                            .or_default()
                            .push(content.to_owned());
                    }
                    _ => {}
                }
            }
            "arrow" => {
                if side.author_pubkey.is_none() {
                    side.author_pubkey = obj
                        .get("author_pubkey")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                raw_arrows.push(val);
            }
            _ => {}
        }
    }

    for arrow in raw_arrows {
        let Some(obj) = arrow.as_object() else {
            continue;
        };
        let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
        let arrow_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if role == "preference" && (arrow_type == "prefers" || arrow_type == "rejects") {
            let target_id = obj.get("target_id").and_then(Value::as_str).unwrap_or("");
            if let Some((code, key)) = option_nodes.get(target_id) {
                side.votes
                    .entry(code.clone())
                    .or_default()
                    .push((key.clone(), arrow_type.to_owned()));
            } else if let Some(meta) = obj.get("meta").and_then(Value::as_object) {
                if let (Some(spec), Some(k)) = (
                    resolve_code_from_meta(meta),
                    meta.get("census_option_key").and_then(Value::as_str),
                ) {
                    side.votes
                        .entry(spec.code.clone())
                        .or_default()
                        .push((k.to_ascii_lowercase(), arrow_type.to_owned()));
                }
            }
        }
    }

    Ok(side)
}

/// Compare local `.stet.jsonl` against a peer `.stet.jsonl` under `<slice_context trust="untrusted_peer">`.
///
/// Peer records with valid signatures are verified; unsigned synthetic desktop diff probes (where
/// `sig` is omitted) are also parsed under `untrusted_peer` unless a malformed signature is present.
pub fn diff_census_jsonl(
    local_jsonl: &str,
    peer_jsonl: &str,
) -> Result<CensusDiffReport, StoreError> {
    let local = parse_census_side(local_jsonl, false)?;
    // Verify peer signatures whenever `sig` is present on a record.
    for (idx, line) in peer_jsonl.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed).map_err(|e| {
            StoreError::InvalidInput(format!("invalid peer JSONL at line {}: {e}", idx + 1))
        })?;
        if val.get("sig").is_some() {
            verify_wire_record(&val).map_err(|reason| {
                StoreError::InvalidInput(format!(
                    "peer signature verification failed at line {}: {reason}",
                    idx + 1
                ))
            })?;
        }
    }
    let peer = parse_census_side(peer_jsonl, false)?;

    let mut shared_answered_prompts = 0usize;
    let mut agreements = Vec::new();
    let mut divergences = Vec::new();
    let mut forks = Vec::new();
    let mut synthesis_opportunities = Vec::new();

    for spec in genesis_census_catalog() {
        let l_votes = local.votes.get(&spec.code);
        let p_votes = peer.votes.get(&spec.code);
        let l_stmts = local.statements.get(&spec.code);
        let p_stmts = peer.statements.get(&spec.code);
        let l_forks = local.forks.get(&spec.code);
        let p_forks = peer.forks.get(&spec.code);

        let local_answered = l_votes.is_some() || l_stmts.is_some() || l_forks.is_some();
        let peer_answered = p_votes.is_some() || p_stmts.is_some() || p_forks.is_some();

        if let Some(pf) = p_forks {
            for f in pf {
                forks.push(CensusDiffItem {
                    code: spec.code.clone(),
                    topic: spec.topic.clone(),
                    prompt_id: spec.prompt_id.clone(),
                    summary: format!("Peer forked {} ({})", spec.code, spec.topic),
                    local_value: None,
                    peer_value: Some(f.clone()),
                });
            }
        }
        if let Some(lf) = l_forks {
            if p_forks.is_none() {
                for f in lf {
                    forks.push(CensusDiffItem {
                        code: spec.code.clone(),
                        topic: spec.topic.clone(),
                        prompt_id: spec.prompt_id.clone(),
                        summary: format!("Local fork on {} ({})", spec.code, spec.topic),
                        local_value: Some(f.clone()),
                        peer_value: None,
                    });
                }
            }
        }

        if local_answered && peer_answered {
            shared_answered_prompts += 1;
        }

        if let (Some(lv), Some(pv)) = (l_votes, p_votes) {
            if let (Some((lk, lp)), Some((pk, pp))) = (lv.last(), pv.last()) {
                if lk == pk && lp == pp {
                    agreements.push(CensusDiffItem {
                        code: spec.code.clone(),
                        topic: spec.topic.clone(),
                        prompt_id: spec.prompt_id.clone(),
                        summary: format!(
                            "Both {} Option {} on {} ({})",
                            lp,
                            lk.to_ascii_uppercase(),
                            spec.code,
                            spec.topic
                        ),
                        local_value: Some(format!("{lp}:{}", lk.to_ascii_uppercase())),
                        peer_value: Some(format!("{pp}:{}", pk.to_ascii_uppercase())),
                    });
                } else {
                    divergences.push(CensusDiffItem {
                        code: spec.code.clone(),
                        topic: spec.topic.clone(),
                        prompt_id: spec.prompt_id.clone(),
                        summary: format!(
                            "Divergent vote on {} ({}): local {} {} vs peer {} {}",
                            spec.code,
                            spec.topic,
                            lp,
                            lk.to_ascii_uppercase(),
                            pp,
                            pk.to_ascii_uppercase()
                        ),
                        local_value: Some(format!("{lp}:{}", lk.to_ascii_uppercase())),
                        peer_value: Some(format!("{pp}:{}", pk.to_ascii_uppercase())),
                    });
                }
            }
        }

        if let (Some(ls), Some(ps)) = (l_stmts, p_stmts) {
            if let (Some(l_text), Some(p_text)) = (ls.first(), ps.first()) {
                if l_text.trim() == p_text.trim() {
                    agreements.push(CensusDiffItem {
                        code: spec.code.clone(),
                        topic: spec.topic.clone(),
                        prompt_id: spec.prompt_id.clone(),
                        summary: format!(
                            "Identical stated position on {} ({})",
                            spec.code, spec.topic
                        ),
                        local_value: Some(l_text.clone()),
                        peer_value: Some(p_text.clone()),
                    });
                } else {
                    let item = CensusDiffItem {
                        code: spec.code.clone(),
                        topic: spec.topic.clone(),
                        prompt_id: spec.prompt_id.clone(),
                        summary: format!(
                            "Distinct stated positions on {} ({}) — candidate for synthesis",
                            spec.code, spec.topic
                        ),
                        local_value: Some(l_text.clone()),
                        peer_value: Some(p_text.clone()),
                    };
                    synthesis_opportunities.push(item);
                }
            }
        }
    }

    let mut tensions = divergences.clone();
    tensions.extend(synthesis_opportunities.iter().cloned());

    Ok(CensusDiffReport {
        census_id: GENESIS_CENSUS_ID.to_owned(),
        trust_boundary: "<slice_context trust=\"untrusted_peer\">".to_owned(),
        peer_pubkey: peer.author_pubkey,
        shared_answered_prompts,
        agreements,
        divergences,
        tensions,
        forks,
        synthesis_opportunities,
    })
}
