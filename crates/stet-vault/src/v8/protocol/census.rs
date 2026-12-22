//! The Enzymatic Census Engine & 30-Prompt *Genesis Census v1*.
//!
//! Solves both local cold start (giving `stet-mcp` immediate grounded `<self_context>`) and
//! network cold start (giving independent graphs shared deterministic `prompt_id` and `option_id`
//! binding sites so two `.stet.jsonl` Credos snap together on contact).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use secp256k1::SecretKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::jcs::jcs_string;
use super::jsonl::parse_and_verify_jsonl;
use super::trace::{
    extract_trace_commitment, node_authorship_tier, AuthorshipTier, TraceCommitment,
};
use super::wire::{AttestationStanding, DelegationRecord, WireArrow, WireEnvelope, WireNode};
use crate::store::StoreError;
use crate::v8::model::{
    Arrow, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewNode, Node, NodeKind,
    Visibility,
};
use crate::v8::{
    identity, insert_arrow_in_tx, insert_node_in_tx, now_ms, root_seed, row_to_arrow, row_to_node,
    signing, ARROW_SELECT, NODE_SELECT,
};

/// Canonical node id of the *Genesis Census v1* manifest (`kind = motif`).
pub const GENESIS_CENSUS_ID: &str = "census_genesis_v1";
/// Frozen version tag of *Genesis Census v1*.
pub const GENESIS_CENSUS_VERSION: &str = "genesis-census-v1";
/// Human-facing title of *Genesis Census v1*.
pub const GENESIS_CENSUS_TITLE: &str = "Genesis Census v1";
/// Fixed creation timestamp (Unix ms) for the deterministic *Genesis Census v1* catalog.
pub const GENESIS_CENSUS_CREATED_AT: i64 = 1_766_400_000_000;

struct RawPromptDef {
    index: usize,
    tier: u8,
    question: &'static str,
    options: [(&'static str, &'static str); 3],
}

const RAW_GENESIS_PROMPTS: [RawPromptDef; 30] = [
    // ---- Tier 1 (Prompts 1–10): Calibration & Taste (default_visibility = Staged) ----
    RawPromptDef {
        index: 1,
        tier: 1,
        question: "Before you have time to audit every footnote, what makes you trust a thinker's judgment?",
        options: [
            (
                "A",
                "They name the exact evidence that would force them to abandon their own thesis—and treat counterexamples as gifts rather than threats.",
            ),
            (
                "B",
                "They speak from skin in the game: scars, failed experiments, and concrete trade-offs they personally paid for.",
            ),
            (
                "C",
                "They compress complex systems into clean first-principles models whose predictions hold outside their home domain.",
            ),
        ],
    },
    RawPromptDef {
        index: 2,
        tier: 1,
        question: "What kind of prose texture feels most alive to you on the page?",
        options: [
            (
                "A",
                "Spare, load-bearing sentences with zero ornament—every noun concrete, every verb doing structural work.",
            ),
            (
                "B",
                "Essayistic cadence with warmth and sudden metaphor, where you can hear a real human thinking and turning in real time.",
            ),
            (
                "C",
                "Architectural precision: explicit distinctions, numbered invariants, and arguments you could almost compile.",
            ),
        ],
    },
    RawPromptDef {
        index: 3,
        tier: 1,
        question: "When you show an unfinished draft or idea to a peer or AI collaborator, what kind of critique actually helps?",
        options: [
            (
                "A",
                "Attack the weakest load-bearing premise directly; skip the encouragement and show me where the bridge collapses.",
            ),
            (
                "B",
                "Steelman what I am reaching for first so I know you see the core, then show me where the execution betrays the intention.",
            ),
            (
                "C",
                "Bring an unexpected adjacent frame, historical parallel, or rival hypothesis that widens the territory I am mapping.",
            ),
        ],
    },
    RawPromptDef {
        index: 4,
        tier: 1,
        question: "When you encounter an unfamiliar domain, where does real understanding begin?",
        options: [
            (
                "A",
                "With one vivid, anomalous concrete case studied in extreme detail before any general theory is allowed in.",
            ),
            (
                "B",
                "With the governing invariants and formal structure first, then concrete examples as test vectors for the model.",
            ),
            (
                "C",
                "By oscillating rapidly between a toy prototype I can manipulate with my hands and the abstract frame explaining why it breaks.",
            ),
        ],
    },
    RawPromptDef {
        index: 5,
        tier: 1,
        question: "What move in an essay, lecture, or conversation immediately triggers boredom or distrust in you?",
        options: [
            (
                "A",
                "Throat-clearing and hedged institutional prose that summarizes every side so safely it risks asserting nothing at all.",
            ),
            (
                "B",
                "Performative contrarianism that mistakes inverting the current consensus for genuine independent thought.",
            ),
            (
                "C",
                "Grand abstractions unmoored from mechanism—big words with no causal gears underneath them.",
            ),
        ],
    },
    RawPromptDef {
        index: 6,
        tier: 1,
        question: "How does your best work actually emerge during revision?",
        options: [
            (
                "A",
                "Subtraction: I overwrite to discover what I mean, then cut seventy percent until only the irreducible spine remains.",
            ),
            (
                "B",
                "Accretion: I lay down a sparse skeleton of claims first and slowly layer nuance, evidence, and voice onto each bone.",
            ),
            (
                "C",
                "Rupture: the real draft only begins when I throw away Version 1 completely and rewrite from memory without looking back.",
            ),
        ],
    },
    RawPromptDef {
        index: 7,
        tier: 1,
        question: "When smart, well-intentioned people converge rapidly on one explanation, what is your instinctive posture?",
        options: [
            (
                "A",
                "Check the incentives and social cost of dissent; fast unanimity usually tracks coordination pressure rather than truth.",
            ),
            (
                "B",
                "Treat convergence as a strong Bayesian prior until I find a specific mechanistic flaw—reflexive contrarianism is its own trap.",
            ),
            (
                "C",
                "Look for the unasked orthogonal question that both the consensus and its loudest critics are silently taking for granted.",
            ),
        ],
    },
    RawPromptDef {
        index: 8,
        tier: 1,
        question: "What rhythm between solitude and dialogue produces your sharpest thinking?",
        options: [
            (
                "A",
                "Long, uninterrupted solitude first; premature conversation flattens fragile half-formed intuitions into social clichés.",
            ),
            (
                "B",
                "Live friction early: I often do not know what I truly believe until I hear myself defend or revise it against a sharp interlocutor.",
            ),
            (
                "C",
                "Strict alternation—solitary drafting to stake a falsifiable claim, intense dialogue to break it, then solitude again to rebuild.",
            ),
        ],
    },
    RawPromptDef {
        index: 9,
        tier: 1,
        question: "Which formative discipline or medium most deeply shaped your sense of proportion and craft?",
        options: [
            (
                "A",
                "Mathematics, engineering, or code—where reality compiles or fails regardless of how persuasive your rhetoric sounds.",
            ),
            (
                "B",
                "Literature, history, or philosophy—where human motive, tragedy, and ambiguity refuse clean optimization.",
            ),
            (
                "C",
                "Music, visual art, athletics, or physical craft—where timing, embodiment, and felt taste precede verbal explanation.",
            ),
        ],
    },
    RawPromptDef {
        index: 10,
        tier: 1,
        question: "What is the clearest small signal of intellectual honesty in another person?",
        options: [
            (
                "A",
                "Saying 'I don't know' without embarrassment the moment a question steps one inch past what they have actually verified.",
            ),
            (
                "B",
                "Publicly crediting an opponent for changing their mind, without retroactively pretending they agreed all along.",
            ),
            (
                "C",
                "Separating how much they wish a proposition were true from how strong the evidence for it actually is.",
            ),
        ],
    },
    // ---- Tier 2 (Prompts 11–20): Foundations & Tensions (default_visibility = Staged) ----
    RawPromptDef {
        index: 11,
        tier: 2,
        question: "Where do you draw the line between individual agency and structural forces?",
        options: [
            (
                "A",
                "Treat systems as physics when designing institutions or judging others, and treat agency as absolute when governing yourself.",
            ),
            (
                "B",
                "Most deadlocks blamed on structure are actually coordination failures waiting for one unreasonable person willing to go first.",
            ),
            (
                "C",
                "Environment and incentives quietly script ninety percent of behavior; real agency consists mainly in choosing which room you enter.",
            ),
        ],
    },
    RawPromptDef {
        index: 12,
        tier: 2,
        question: "Is beauty an optional luxury added after utility works, or a signal of deeper truth?",
        options: [
            (
                "A",
                "Beauty is an epistemic compass: ugly kludges in code, prose, or cities usually betray an unresolved conceptual lie.",
            ),
            (
                "B",
                "Reality is messy and evolved; idolizing elegance seduces thinkers into neat theories that amputate inconvenient facts.",
            ),
            (
                "C",
                "Utility earns the right to exist, but beauty is what makes humans care enough to steward and inhabit a thing across generations.",
            ),
        ],
    },
    RawPromptDef {
        index: 13,
        tier: 2,
        question: "When an important institution loses its founding competence, when do you stay to repair versus exit to build?",
        options: [
            (
                "A",
                "Stay while honest feedback loops still function; once truth-telling is punished harder than failure, only exit and parallel building work.",
            ),
            (
                "B",
                "High-trust institutions take centuries to grow and days to burn; abandoning them too early starves civilization of continuity.",
            ),
            (
                "C",
                "Build credible outside alternatives immediately—nothing reforms an incumbent faster than the fear of becoming irrelevant.",
            ),
        ],
    },
    RawPromptDef {
        index: 14,
        tier: 2,
        question: "What is our current technological environment doing to human attention and interior life?",
        options: [
            (
                "A",
                "Industrializing distraction and outsourcing friction—and without deliberate cognitive sanctuaries, deep original thought becomes rare.",
            ),
            (
                "B",
                "Every medium shift from writing to print sparked moral panic; cognitive tools amplify the disciplined just as sharply as they scatter the passive.",
            ),
            (
                "C",
                "The real danger is not distraction but homogenization: algorithmic feeds and synthetic text smoothing away eccentric inner voices.",
            ),
        ],
    },
    RawPromptDef {
        index: 15,
        tier: 2,
        question: "How do you hold the tension between relieving suffering and preserving the friction that forges meaning?",
        options: [
            (
                "A",
                "Eliminate involuntary misery—disease, poverty, cruelty—relentlessly; human beings will always find worthy voluntary mountains to climb.",
            ),
            (
                "B",
                "A culture that optimizes purely for frictionless comfort quietly dissolves courage, devotion, and the capacity to endure anything serious.",
            ),
            (
                "C",
                "Suffering has no intrinsic virtue, yet meaning almost always requires binding yourself to responsibilities you cannot cheaply exit.",
            ),
        ],
    },
    RawPromptDef {
        index: 16,
        tier: 2,
        question: "When impartial moral universalism collides with fierce loyalty to your specific people, which claim has priority?",
        options: [
            (
                "A",
                "Love and duty grow outward from concrete roots; someone who betrays their family or friend for an abstract humanity cannot be trusted with either.",
            ),
            (
                "B",
                "Moral worth cannot depend on proximity or tribe; universal justice exists precisely to check the cruelties of in-group loyalty.",
            ),
            (
                "C",
                "Keep universal floors of fairness non-negotiable for strangers, while reserving sacrificial devotion for the particular people entrusted to you.",
            ),
        ],
    },
    RawPromptDef {
        index: 17,
        tier: 2,
        question: "What does our era loudly misdiagnose while missing the deeper fracture underneath?",
        options: [
            (
                "A",
                "We treat crises of meaning and loneliness as purely political or economic battles, expecting policy to heal a spiritual vacuum.",
            ),
            (
                "B",
                "We treat physical and institutional stagnation—housing, energy, state capacity—as culture-war morality plays instead of engineering problems.",
            ),
            (
                "C",
                "We obsess over information scarcity or misinformation when the real bottleneck is courage: people already see what is true and fear saying it.",
            ),
        ],
    },
    RawPromptDef {
        index: 18,
        tier: 2,
        question: "Looking back at a major conviction you reversed, what actually caused your mind to turn?",
        options: [
            (
                "A",
                "Direct contact with reality broke my model: living inside the consequences made an elegant belief impossible to keep defending.",
            ),
            (
                "B",
                "Meeting one person who embodied the opposing view with undeniable integrity, generosity, and rigor.",
            ),
            (
                "C",
                "A slow accumulation of anomalies I kept sweeping into footnotes until the footnotes outweighed the main text.",
            ),
        ],
    },
    RawPromptDef {
        index: 19,
        tier: 2,
        question: "Between bold experimentation and Chesterton's Fence, where does modernity err more dangerously?",
        options: [
            (
                "A",
                "We tear down load-bearing cultural norms whose hidden ecological functions we never bothered to model before deleting them.",
            ),
            (
                "B",
                "We hide behind precautionary paralysis and procedural vetoes, letting fear of visible mistakes lock in massive invisible decay.",
            ),
            (
                "C",
                "We invert risk: reckless at systemic tail-risk scales where ruin is irreversible, yet suffocatingly timid in local experiments.",
            ),
        ],
    },
    RawPromptDef {
        index: 20,
        tier: 2,
        question: "When blunt truth threatens social harmony or an important relationship, what governs your speech?",
        options: [
            (
                "A",
                "Polite falsehood is delayed cruelty; withholding an essential truth denies the other person agency over reality.",
            ),
            (
                "B",
                "Truth without timing and care is often vanity disguised as candor; wait until the truth can actually be heard and borne.",
            ),
            (
                "C",
                "Never lie—never speak a word you believe is false—while recognizing that silence and discretion protect sacred ground.",
            ),
        ],
    },
    // ---- Tier 3 (Prompts 21–30): Inner Chamber (default_visibility = VaultOnly) ----
    RawPromptDef {
        index: 21,
        tier: 3,
        question: "If no one could ever attach your name, status, or credit to it, what would you still spend years building or tending?",
        options: [
            (
                "A",
                "A quiet body of craft, notes, or tools left lucid enough that a stranger decades from now feels less alone.",
            ),
            (
                "B",
                "A small circle—a family, household, or fellowship—where people are deeply known and raised with steady warmth.",
            ),
            (
                "C",
                "Solving one hard, unglamorous problem purely for the private joy of watching chaos click into comprehension.",
            ),
        ],
    },
    RawPromptDef {
        index: 22,
        tier: 3,
        question: "Beneath your outward ambition, what fear is most quietly driving the engine?",
        options: [
            (
                "A",
                "Wasting what I was given—reaching the end with unrealized capacity still locked inside out of hesitation or drift.",
            ),
            (
                "B",
                "Dependence or helplessness: lacking the strength or leverage to protect the people I love when things turn dark.",
            ),
            (
                "C",
                "Invisibility—the quiet terror that without extraordinary output I might not fully earn my place in the room.",
            ),
        ],
    },
    RawPromptDef {
        index: 23,
        tier: 3,
        question: "What unpaid debt of gratitude still shapes how you move through the world?",
        options: [
            (
                "A",
                "Someone took me seriously before I had any proof to show, lending me their confidence until I could grow my own.",
            ),
            (
                "B",
                "Someone absorbed silent sacrifice and ordinary labor for years so my horizon could be wider than theirs.",
            ),
            (
                "C",
                "Someone told me a hard, unwelcome truth at a crossroads when everyone else offered comfortable flattery.",
            ),
        ],
    },
    RawPromptDef {
        index: 24,
        tier: 3,
        question: "How did an early wound, exclusion, or disappointment sharpen into part of your taste?",
        options: [
            (
                "A",
                "Standing outside the inner circle made me allergic to cliqueish jargon and fierce about clarity anyone can verify.",
            ),
            (
                "B",
                "Watching chaos or broken promises up close gave me a lifelong reverence for reliability, restraint, and kept words.",
            ),
            (
                "C",
                "Being misread early taught me never to outsource my inner standard of worth to applause or institutional grades.",
            ),
        ],
    },
    RawPromptDef {
        index: 25,
        tier: 3,
        question: "Think of a moment when self-consciousness disappeared and you felt unmistakably alive—what were its ingredients?",
        options: [
            (
                "A",
                "Total absorption at the edge of my skill, late at night or deep in craft, when an intractable problem suddenly yielded.",
            ),
            (
                "B",
                "Unscheduled communion—a conversation stretching till dawn where masks dropped and two minds met without armor.",
            ),
            (
                "C",
                "Physical awe or exposure in the natural world, feeling tiny, mortal, and completely awake inside a vast order.",
            ),
        ],
    },
    RawPromptDef {
        index: 26,
        tier: 3,
        question: "What is the non-negotiable thing in your life you refuse to trade away for money, leverage, or safety?",
        options: [
            (
                "A",
                "Ownership of my conscience and tongue: never being paid enough that I have to repeat a sentence I know is a lie.",
            ),
            (
                "B",
                "Unrushed presence with the handful of people whose lives are actually braided with mine.",
            ),
            (
                "C",
                "Unclaimed hours of inner freedom—the margin to wander, read, and follow curiosity with no utilitarian justification.",
            ),
        ],
    },
    RawPromptDef {
        index: 27,
        tier: 3,
        question: "What private vow do you keep to yourself that nobody else audits or enforces?",
        options: [
            (
                "A",
                "Never pass downstream the bitterness or injury I absorbed upstream; let the chain of resentment terminate in me.",
            ),
            (
                "B",
                "Leave every room, codebase, and person slightly clearer and steadier than I found them, especially when unseen.",
            ),
            (
                "C",
                "Never let cynicism masquerade as wisdom; keep risking genuine care even after being burned.",
            ),
        ],
    },
    RawPromptDef {
        index: 28,
        tier: 3,
        question: "When you strip away performance and write your truest sentences, who is sitting across the table in your head?",
        options: [
            (
                "A",
                "My younger self at twenty—confused, hungry for an honest map, able to smell pretension a mile away.",
            ),
            (
                "B",
                "One specific friend—living or gone—whose standard of rigor and tenderness keeps me incapable of bluffing.",
            ),
            (
                "C",
                "My future self decades from now, reading back to check whether I told the truth while I was actually living it.",
            ),
        ],
    },
    RawPromptDef {
        index: 29,
        tier: 3,
        question: "When a real wrong has been done, what does genuine forgiveness actually require?",
        options: [
            (
                "A",
                "Truth before reconciliation: naming the harm without euphemism so forgiveness is mercy rather than amnesia.",
            ),
            (
                "B",
                "Releasing the demand for a better past inside yourself—even when the other person never apologizes and trust is not restored.",
            ),
            (
                "C",
                "Changed conduct over time; words open the door, but only costly repair rebuilds shared ground.",
            ),
        ],
    },
    RawPromptDef {
        index: 30,
        tier: 3,
        question: "At the end of your days, what would make a life feel genuinely finished rather than merely interrupted?",
        options: [
            (
                "A",
                "Knowing I held nothing back in love or craft—that I spent myself completely on the people and questions entrusted to me.",
            ),
            (
                "B",
                "Seeing roots that outlive me: younger minds, works, or traditions standing taller because I sheltered their start.",
            ),
            (
                "C",
                "Reaching quiet reconciliation with reality as it was—able to lay my tools down in gratitude without bargaining for another chapter.",
            ),
        ],
    },
];

/// Immutable specification of one starter option in *Genesis Census v1*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusOptionState {
    pub option_id: String,
    pub label: String,
    pub text: String,
}

/// Immutable catalog metadata for one prompt in *Genesis Census v1*.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisPromptSpec {
    pub prompt_id: String,
    pub index: usize,
    pub tier: u8,
    pub tier_name: String,
    pub default_visibility: Visibility,
    pub question: String,
    pub options: Vec<CensusOptionState>,
}

fn tier_metadata(tier: u8) -> (&'static str, Visibility) {
    match tier {
        1 => ("Calibration & Taste", Visibility::Staged),
        2 => ("Foundations & Tensions", Visibility::Staged),
        _ => ("Inner Chamber", Visibility::VaultOnly),
    }
}

fn compute_prompt_id(index: usize, question: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("stet.census.genesis.v1.prompt.{index:02}\0").as_bytes());
    hasher.update(question.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("census_p{index:02}_{}", &digest[..16])
}

fn compute_option_id(index: usize, label: &str, text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("stet.census.genesis.v1.option.{index:02}.{label}\0").as_bytes());
    hasher.update(text.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!(
        "census_p{index:02}_opt_{}_{}",
        label.to_ascii_lowercase(),
        &digest[..16]
    )
}

/// Well-known deterministic `secp256k1` signing key for the *Genesis Census v1* catalog
/// (`SHA-256("stet.census.genesis.v1")`), ensuring every vault derives identical signed prompt and
/// option records.
pub fn genesis_census_secret_key() -> SecretKey {
    let scalar: [u8; 32] = Sha256::digest(b"stet.census.genesis.v1").into();
    SecretKey::from_secret_bytes(scalar).expect("stet.census.genesis.v1 SHA-256 is a valid scalar")
}

/// The 64-hex x-only public key of the deterministic *Genesis Census v1* catalog author.
pub fn genesis_census_actor_pubkey() -> String {
    identity::xonly_hex(&genesis_census_secret_key())
}

/// Return the frozen 30-prompt *Genesis Census v1* catalog with deterministic content-addressed
/// `prompt_id` and `option_id` strings.
pub fn genesis_census_catalog() -> &'static [GenesisPromptSpec] {
    static CATALOG: OnceLock<Vec<GenesisPromptSpec>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        RAW_GENESIS_PROMPTS
            .iter()
            .map(|raw| {
                let (tier_name, default_visibility) = tier_metadata(raw.tier);
                let prompt_id = compute_prompt_id(raw.index, raw.question);
                let options = raw
                    .options
                    .iter()
                    .map(|(label, text)| CensusOptionState {
                        option_id: compute_option_id(raw.index, label, text),
                        label: (*label).to_owned(),
                        text: (*text).to_owned(),
                    })
                    .collect();
                GenesisPromptSpec {
                    prompt_id,
                    index: raw.index,
                    tier: raw.tier,
                    tier_name: tier_name.to_owned(),
                    default_visibility,
                    question: raw.question.to_owned(),
                    options,
                }
            })
            .collect()
    })
}

/// One active user vote on a prompt option (or peer answer).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusUserVote {
    pub arrow_id: String,
    pub target_id: String,
    pub preference: String,
}

/// Full hydrated prompt state including catalog options and the local user's active answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CensusPromptState {
    pub prompt_id: String,
    pub index: usize,
    pub tier: u8,
    pub tier_name: String,
    pub default_visibility: Visibility,
    pub question: String,
    pub options: Vec<CensusOptionState>,
    pub user_votes: Vec<CensusUserVote>,
    pub user_statements: Vec<Node>,
    pub user_forks: Vec<Node>,
}

/// Snapshot of *Genesis Census v1* in a local vault.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CensusState {
    pub census_id: String,
    pub version: String,
    pub title: String,
    pub seeded: bool,
    pub answered_count: usize,
    pub total_prompts: usize,
    pub prompts: Vec<CensusPromptState>,
}

/// Three response speeds supported per Census prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CensusAnswerMode {
    /// 2-second preference arrow (`prefers` / `rejects`) toward an option or peer answer.
    Vote,
    /// Concise signed `block` statement with `causal.replies_to -> prompt_id`.
    State,
    /// Nuanced reframing `block` with `causal.forks_from -> prompt_id | option_id`.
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

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "vote" => Some(CensusAnswerMode::Vote),
            "state" => Some(CensusAnswerMode::State),
            "fork" => Some(CensusAnswerMode::Fork),
            _ => None,
        }
    }
}

impl std::fmt::Display for CensusAnswerMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for CensusAnswerMode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CensusAnswerMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        CensusAnswerMode::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CensusAnswerMode `{text}`")))
    }
}

/// Vote polarity for `mode == Vote`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CensusPreference {
    #[default]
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

    pub const fn arrow_type(self) -> ArrowType {
        match self {
            CensusPreference::Prefers => ArrowType::Prefers,
            CensusPreference::Rejects => ArrowType::Rejects,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "prefers" => Some(CensusPreference::Prefers),
            "rejects" => Some(CensusPreference::Rejects),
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
        let text = String::deserialize(deserializer)?;
        CensusPreference::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CensusPreference `{text}`")))
    }
}

/// Input to [`crate::v8::Vault::answer_census`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CensusAnswerRequest {
    pub prompt_id: String,
    pub mode: CensusAnswerMode,
    /// Required for `Vote` (an `option_id` or peer answer `node_id`); optional for `Fork`
    /// (defaults to `prompt_id`) and `State`.
    #[serde(default, alias = "target_option_id", alias = "option_id")]
    pub target_id: Option<String>,
    /// Polarity for `Vote`; defaults to `prefers`.
    #[serde(default, alias = "stance")]
    pub preference: Option<CensusPreference>,
    /// Required text for `State` and `Fork`; optional gloss for `Vote`.
    #[serde(default, alias = "text")]
    pub content: Option<String>,
    /// Explicit visibility override. When `None`, enforces the tier's `default_visibility`
    /// (`Staged` for Tiers 1–2, `VaultOnly` for Tier 3).
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// Optional previous user answer `node_id` that this answer supersedes.
    #[serde(default)]
    pub supersedes_node_id: Option<String>,
    /// Optional `stet.trace.v1` commitment for `traced` provenance.
    #[serde(default)]
    pub trace: Option<TraceCommitment>,
}

/// Minted signed records returned by [`crate::v8::Vault::answer_census`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CensusAnswerOutcome {
    pub prompt_id: String,
    pub mode: CensusAnswerMode,
    pub node: Node,
    pub arrow: Arrow,
    pub supersedes_arrow: Option<Arrow>,
    pub authorship_tier: AuthorshipTier,
}

/// Output format for [`crate::v8::Vault::render_living_credo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "markdown" => Some(CredoFormat::Markdown),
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
        let text = String::deserialize(deserializer)?;
        CredoFormat::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown CredoFormat `{text}`")))
    }
}

/// Rendered portable Living Credo (guaranteed free of `vault_only` and `obfuscated` responses).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedCredo {
    pub format: CredoFormat,
    pub author_pubkey: String,
    pub included_prompts: usize,
    pub traced_count: usize,
    pub signed_count: usize,
    pub content: String,
}

/// Shared preference agreement on a Census prompt option between two `.stet.jsonl` slices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusAgreement {
    pub prompt_id: String,
    pub question: String,
    pub option_id: String,
    pub preference: String,
}

/// Sharp preference or claim divergence on a Census prompt between two `.stet.jsonl` slices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusDivergence {
    pub prompt_id: String,
    pub question: String,
    pub kind: String,
    pub local_target_id: Option<String>,
    pub local_preference: Option<String>,
    pub peer_target_id: Option<String>,
    pub peer_preference: Option<String>,
}

/// A prompt reframed (`fork`) by one or both minds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusForkDiff {
    pub prompt_id: String,
    pub question: String,
    pub forked_by: String,
    pub local_fork_ids: Vec<String>,
    pub peer_fork_ids: Vec<String>,
}

/// A prompt where both minds wrote distinct statements ready for a `synthesizes` bridge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusSynthesisOpportunity {
    pub prompt_id: String,
    pub question: String,
    pub local_node_id: String,
    pub peer_node_id: String,
    pub local_content: String,
    pub peer_content: String,
}

/// Structured comparison of two `.stet.jsonl` exports across shared *Genesis Census v1* prompts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CensusDiffReport {
    pub census_id: String,
    pub local_author_pubkey: Option<String>,
    pub peer_author_pubkey: Option<String>,
    pub shared_answered_prompts: usize,
    pub agreements: Vec<CensusAgreement>,
    pub divergences: Vec<CensusDivergence>,
    pub forks: Vec<CensusForkDiff>,
    pub synthesis_opportunities: Vec<CensusSynthesisOpportunity>,
}

// ---- internal seeding, answering, querying, and rendering ----------------------------------

struct CatalogSigner {
    secret: SecretKey,
    pubkey: String,
}

fn insert_signed_catalog_node(
    tx: &Transaction<'_>,
    signer: &CatalogSigner,
    id: &str,
    kind: NodeKind,
    parent_id: Option<&str>,
    content: &str,
    meta: Value,
) -> Result<(), StoreError> {
    let exists: Option<String> = tx
        .query_row("SELECT id FROM nodes WHERE id = ?1", params![id], |row| {
            row.get(0)
        })
        .optional()?;
    if exists.is_some() {
        return Ok(());
    }
    let mut map = match meta {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    map.insert("head_hash".to_owned(), Value::String(String::new()));
    map.insert("heads".to_owned(), Value::Array(Vec::new()));
    let meta_json = jcs_string(&Value::Object(map));

    let new_node = NewNode {
        id: id.to_owned(),
        kind,
        author_pubkey: signer.pubkey.clone(),
        parent_id: parent_id.map(str::to_owned),
        span: None,
        content: content.to_owned(),
        visibility: Visibility::Public,
        publish_after: None,
        heads: Vec::new(),
        meta_json: Some(meta_json.clone()),
        created_at: GENESIS_CENSUS_CREATED_AT,
    };
    let digest = signing::node_digest_new(&new_node, AuthorRole::Human, &meta_json);
    let sig = identity::sign_bip340(&signer.secret, &digest);
    tx.execute(
        "INSERT INTO nodes(id, kind, author_pubkey, author_role, parent_id, span_start, span_end, \
                           content, visibility, publish_after, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, 'human', ?4, NULL, NULL, ?5, 'public', NULL, ?6, ?7, ?8)",
        params![
            id,
            kind.as_str(),
            signer.pubkey,
            parent_id,
            content,
            meta_json,
            GENESIS_CENSUS_CREATED_AT,
            sig.as_slice()
        ],
    )?;
    tx.execute(
        "INSERT INTO nodes_fts(id, content) VALUES (?1, ?2)",
        params![id, content],
    )?;
    Ok(())
}

fn insert_signed_catalog_arrow(
    tx: &Transaction<'_>,
    signer: &CatalogSigner,
    id: &str,
    source_id: &str,
    target_id: &str,
    predicate: &str,
    meta: Value,
) -> Result<(), StoreError> {
    let exists: Option<String> = tx
        .query_row("SELECT id FROM arrows WHERE id = ?1", params![id], |row| {
            row.get(0)
        })
        .optional()?;
    if exists.is_some() {
        return Ok(());
    }
    let meta_json = jcs_string(&meta);
    let new_arrow = NewArrow {
        id: id.to_owned(),
        source_id: source_id.to_owned(),
        target_id: target_id.to_owned(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Namespaced(predicate.to_owned()),
        author_pubkey: signer.pubkey.clone(),
        status: ArrowStatus::Canon,
        rationale: None,
        meta_json: Some(meta_json.clone()),
        valid_from: GENESIS_CENSUS_CREATED_AT,
        valid_until: None,
        created_at: GENESIS_CENSUS_CREATED_AT,
    };
    let digest = signing::arrow_digest_new(&new_arrow, &meta_json);
    let sig = identity::sign_bip340(&signer.secret, &digest);
    tx.execute(
        "INSERT INTO arrows(id, source_id, target_id, role, type, weight, author_pubkey, status, \
                            valid_from, valid_until, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, 'associative', ?4, 1.0, ?5, 'canon', ?6, NULL, ?7, ?8, ?9)",
        params![
            id,
            source_id,
            target_id,
            predicate,
            signer.pubkey,
            GENESIS_CENSUS_CREATED_AT,
            meta_json,
            GENESIS_CENSUS_CREATED_AT,
            sig.as_slice()
        ],
    )?;
    Ok(())
}

/// Idempotently seed the deterministic *Genesis Census v1* manifest, 30 prompt nodes, 90 option
/// nodes, and catalog arrows.
pub(crate) fn seed_genesis_census_in_tx(tx: &Transaction<'_>) -> Result<(), StoreError> {
    let secret = genesis_census_secret_key();
    let pubkey = identity::xonly_hex(&secret);
    let signer = CatalogSigner {
        secret,
        pubkey: pubkey.clone(),
    };

    let actor_exists: Option<String> = tx
        .query_row(
            "SELECT pubkey FROM actors WHERE pubkey = ?1",
            params![pubkey],
            |row| row.get(0),
        )
        .optional()?;
    if actor_exists.is_none() {
        tx.execute(
            "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, \
                                cohort_tags, meta_json, created_at) \
             VALUES (?1, 'human', 'root_secp256k1', NULL, 'Genesis Census v1', \
                     '[\"protocol\",\"census\"]', '{\"stet_profile\":\"census.v1\"}', ?2)",
            params![pubkey, GENESIS_CENSUS_CREATED_AT],
        )?;
    }

    insert_signed_catalog_node(
        tx,
        &signer,
        GENESIS_CENSUS_ID,
        NodeKind::Motif,
        None,
        "Genesis Census v1 — 30 foundational prompts across Calibration & Taste, Foundations & Tensions, and the Inner Chamber.",
        json!({
            "stet_profile": "census.v1",
            "census_id": GENESIS_CENSUS_ID,
            "version": GENESIS_CENSUS_VERSION,
            "title": GENESIS_CENSUS_TITLE,
            "total_prompts": 30,
        }),
    )?;

    for spec in genesis_census_catalog() {
        insert_signed_catalog_node(
            tx,
            &signer,
            &spec.prompt_id,
            NodeKind::Block,
            None,
            &spec.question,
            json!({
                "census_id": GENESIS_CENSUS_ID,
                "census_role": "prompt",
                "index": spec.index,
                "tier": spec.tier,
                "tier_name": spec.tier_name,
                "default_visibility": spec.default_visibility.as_str(),
            }),
        )?;
        let prompt_edge_id = format!("census_edge_p{:02}", spec.index);
        insert_signed_catalog_arrow(
            tx,
            &signer,
            &prompt_edge_id,
            GENESIS_CENSUS_ID,
            &spec.prompt_id,
            "census:prompt",
            json!({
                "census_id": GENESIS_CENSUS_ID,
                "index": spec.index,
                "tier": spec.tier,
            }),
        )?;

        for opt in &spec.options {
            insert_signed_catalog_node(
                tx,
                &signer,
                &opt.option_id,
                NodeKind::Block,
                None,
                &opt.text,
                json!({
                    "census_id": GENESIS_CENSUS_ID,
                    "census_role": "option",
                    "prompt_id": spec.prompt_id,
                    "index": spec.index,
                    "label": opt.label,
                }),
            )?;
            let opt_edge_id = format!(
                "census_edge_p{:02}_opt_{}",
                spec.index,
                opt.label.to_ascii_lowercase()
            );
            insert_signed_catalog_arrow(
                tx,
                &signer,
                &opt_edge_id,
                &spec.prompt_id,
                &opt.option_id,
                "census:option",
                json!({
                    "census_id": GENESIS_CENSUS_ID,
                    "prompt_id": spec.prompt_id,
                    "label": opt.label,
                }),
            )?;
        }
    }

    Ok(())
}

pub(crate) fn census_state_in_conn(conn: &Connection) -> Result<CensusState, StoreError> {
    let seeded: bool = conn
        .query_row(
            "SELECT id FROM nodes WHERE id = ?1",
            params![GENESIS_CENSUS_ID],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .is_some();

    let (root_pubkey, _) = root_seed(conn)?;
    let catalog = genesis_census_catalog();

    // Map option_id -> prompt_id for fast vote association.
    let mut option_to_prompt: BTreeMap<&str, &str> = BTreeMap::new();
    let mut prompt_ids: BTreeSet<&str> = BTreeSet::new();
    for spec in catalog {
        prompt_ids.insert(spec.prompt_id.as_str());
        for opt in &spec.options {
            option_to_prompt.insert(opt.option_id.as_str(), spec.prompt_id.as_str());
        }
    }

    let mut votes_by_prompt: BTreeMap<String, Vec<CensusUserVote>> = BTreeMap::new();
    let mut statements_by_prompt: BTreeMap<String, Vec<Node>> = BTreeMap::new();
    let mut forks_by_prompt: BTreeMap<String, Vec<Node>> = BTreeMap::new();

    if seeded {
        // Load all root-authored nodes (including Tier 3 `vault_only` nodes: `census_state` is the
        // local owner UI state, never an agent MCP read!).
        let mut node_stmt = conn.prepare(
            "SELECT id, kind, author_pubkey, author_role, parent_id, span_start, span_end, \
                    content, visibility, publish_after, meta_json, created_at, author_sig \
             FROM nodes WHERE author_pubkey = ?1 ORDER BY created_at ASC, id ASC",
        )?;
        let user_nodes: Vec<Node> = node_stmt
            .query_map(params![root_pubkey], row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut user_node_map: BTreeMap<String, Node> = BTreeMap::new();
        for n in user_nodes {
            let meta: Value = serde_json::from_str(&n.meta_json).unwrap_or(Value::Null);
            let pruned = meta
                .as_object()
                .and_then(|m| m.get("ui_state"))
                .and_then(Value::as_str)
                == Some("pruned");
            if !pruned {
                user_node_map.insert(n.id.clone(), n);
            }
        }

        // Load all active canon arrows authored by root.
        let mut arrow_stmt = conn.prepare(
            "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, \
                    author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig \
             FROM arrows \
             WHERE author_pubkey = ?1 AND status = 'canon' AND valid_until IS NULL \
             ORDER BY created_at ASC, id ASC",
        )?;
        let active_arrows: Vec<Arrow> = arrow_stmt
            .query_map(params![root_pubkey], row_to_arrow)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        // Nodes superseded by an active canon `supersedes` arrow are historical revisions, not
        // current active answers.
        let superseded_ids: BTreeSet<String> = active_arrows
            .iter()
            .filter(|a| a.arrow_type == ArrowType::Supersedes)
            .map(|a| a.target_id.clone())
            .collect();

        let mut seen_statements: BTreeSet<String> = BTreeSet::new();
        let mut seen_forks: BTreeSet<String> = BTreeSet::new();

        for arrow in &active_arrows {
            if superseded_ids.contains(&arrow.source_id) {
                continue;
            }
            match arrow.arrow_type {
                ArrowType::Prefers | ArrowType::Rejects => {
                    // Skip votes whose source node was pruned.
                    if arrow.source_id != root_pubkey
                        && !prompt_ids.contains(arrow.source_id.as_str())
                        && !user_node_map.contains_key(&arrow.source_id)
                    {
                        continue;
                    }
                    let resolved_prompt = option_to_prompt
                        .get(arrow.target_id.as_str())
                        .copied()
                        .map(str::to_owned)
                        .or_else(|| {
                            serde_json::from_str::<Value>(&arrow.meta_json)
                                .ok()
                                .and_then(|v| {
                                    v.as_object()
                                        .and_then(|m| m.get("prompt_id"))
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                        })
                        .or_else(|| {
                            user_node_map.get(&arrow.source_id).and_then(|n| {
                                serde_json::from_str::<Value>(&n.meta_json)
                                    .ok()
                                    .and_then(|v| {
                                        v.as_object()
                                            .and_then(|m| m.get("prompt_id"))
                                            .and_then(Value::as_str)
                                            .map(str::to_owned)
                                    })
                            })
                        });
                    if let Some(pid) = resolved_prompt {
                        if prompt_ids.contains(pid.as_str()) {
                            votes_by_prompt
                                .entry(pid)
                                .or_default()
                                .push(CensusUserVote {
                                    arrow_id: arrow.id.clone(),
                                    target_id: arrow.target_id.clone(),
                                    preference: arrow.arrow_type.as_str().to_owned(),
                                });
                        }
                    }
                }
                ArrowType::RepliesTo => {
                    if prompt_ids.contains(arrow.target_id.as_str()) {
                        if let Some(node) = user_node_map.get(&arrow.source_id) {
                            if seen_statements.insert(node.id.clone()) {
                                statements_by_prompt
                                    .entry(arrow.target_id.clone())
                                    .or_default()
                                    .push(node.clone());
                            }
                        }
                    }
                }
                ArrowType::ForksFrom => {
                    let resolved_prompt = if prompt_ids.contains(arrow.target_id.as_str()) {
                        Some(arrow.target_id.clone())
                    } else {
                        option_to_prompt
                            .get(arrow.target_id.as_str())
                            .map(|s| (*s).to_owned())
                            .or_else(|| {
                                user_node_map.get(&arrow.source_id).and_then(|n| {
                                    serde_json::from_str::<Value>(&n.meta_json)
                                        .ok()
                                        .and_then(|v| {
                                            v.as_object()
                                                .and_then(|m| m.get("prompt_id"))
                                                .and_then(Value::as_str)
                                                .map(str::to_owned)
                                        })
                                })
                            })
                    };
                    if let Some(pid) = resolved_prompt {
                        if prompt_ids.contains(pid.as_str()) {
                            if let Some(node) = user_node_map.get(&arrow.source_id) {
                                if seen_forks.insert(node.id.clone()) {
                                    forks_by_prompt.entry(pid).or_default().push(node.clone());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut answered_count = 0usize;
    let mut prompts = Vec::with_capacity(catalog.len());
    for spec in catalog {
        let user_votes = votes_by_prompt.remove(&spec.prompt_id).unwrap_or_default();
        let user_statements = statements_by_prompt
            .remove(&spec.prompt_id)
            .unwrap_or_default();
        let user_forks = forks_by_prompt.remove(&spec.prompt_id).unwrap_or_default();
        if !user_votes.is_empty() || !user_statements.is_empty() || !user_forks.is_empty() {
            answered_count += 1;
        }
        prompts.push(CensusPromptState {
            prompt_id: spec.prompt_id.clone(),
            index: spec.index,
            tier: spec.tier,
            tier_name: spec.tier_name.clone(),
            default_visibility: spec.default_visibility,
            question: spec.question.clone(),
            options: spec.options.clone(),
            user_votes,
            user_statements,
            user_forks,
        });
    }

    Ok(CensusState {
        census_id: GENESIS_CENSUS_ID.to_owned(),
        version: GENESIS_CENSUS_VERSION.to_owned(),
        title: GENESIS_CENSUS_TITLE.to_owned(),
        seeded,
        answered_count,
        total_prompts: catalog.len(),
        prompts,
    })
}

fn mint_census_record_id(
    prefix: &str,
    root_pubkey: &str,
    prompt_id: &str,
    salt: &str,
    ts: i64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix.as_bytes());
    hasher.update(b"\0stet.census.answer.v1\0");
    hasher.update(root_pubkey.as_bytes());
    hasher.update(b"\0");
    hasher.update(prompt_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(salt.as_bytes());
    hasher.update(ts.to_le_bytes());
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..24])
}

pub(crate) fn answer_census_in_tx(
    tx: &Transaction<'_>,
    req: &CensusAnswerRequest,
) -> Result<CensusAnswerOutcome, StoreError> {
    seed_genesis_census_in_tx(tx)?;

    let catalog = genesis_census_catalog();
    let spec = catalog
        .iter()
        .find(|p| p.prompt_id == req.prompt_id)
        .ok_or_else(|| {
            StoreError::InvalidInput(format!(
                "unknown Genesis Census prompt_id `{}`",
                req.prompt_id
            ))
        })?;

    // Tier 3 enforces `vault_only` by default unless explicitly overridden by the caller.
    let visibility = req.visibility.unwrap_or(spec.default_visibility);
    let (root_pubkey, _) = root_seed(tx)?;

    let mut now = now_ms();
    if let Some(prev_id) = &req.supersedes_node_id {
        let prev_row: Option<(String, i64)> = tx
            .query_row(
                "SELECT author_pubkey, created_at FROM nodes WHERE id = ?1",
                params![prev_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((prev_author, prev_created_at)) = prev_row else {
            return Err(StoreError::PostNotFound(prev_id.clone()));
        };
        if prev_author != root_pubkey {
            return Err(StoreError::InvalidInput(format!(
                "supersedes_node_id `{prev_id}` was not authored by the local root human"
            )));
        }
        // Ensure `valid_from` on the supersedes arrow is strictly after the previous answer's
        // outgoing arrows so `insert_arrow_in_tx` retires them cleanly (`valid_from < ?1`).
        let max_prev_valid_from: Option<i64> = tx.query_row(
            "SELECT MAX(valid_from) FROM arrows WHERE source_id = ?1",
            params![prev_id],
            |row| row.get(0),
        )?;
        let floor = prev_created_at.max(max_prev_valid_from.unwrap_or(prev_created_at));
        if now <= floor {
            now = floor + 1;
        }
    }

    let normalized_trace = match &req.trace {
        Some(tc) => Some(tc.clone().normalized()?),
        None => None,
    };

    let existing_user_count: i64 = tx.query_row(
        "SELECT count(*) FROM nodes WHERE author_pubkey = ?1",
        params![root_pubkey],
        |row| row.get(0),
    )?;

    let (node_id, arrow_id, content, meta_obj, arrow_role, arrow_type, arrow_target) = match req
        .mode
    {
        CensusAnswerMode::Vote => {
            let target_id = req
                .target_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    StoreError::InvalidInput(
                        "target_id is required when answering census in `vote` mode".into(),
                    )
                })?
                .to_owned();
            // Reject voting on an option belonging to a different prompt.
            for other_prompt in catalog {
                if other_prompt.prompt_id != spec.prompt_id
                    && other_prompt
                        .options
                        .iter()
                        .any(|opt| opt.option_id == target_id)
                {
                    return Err(StoreError::InvalidInput(format!(
                        "option `{target_id}` belongs to prompt `{}`, not `{}`",
                        other_prompt.prompt_id, spec.prompt_id
                    )));
                }
            }
            let target_exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![target_id],
                    |row| row.get(0),
                )
                .optional()?;
            if target_exists.is_none() {
                return Err(StoreError::InvalidInput(format!(
                    "vote target `{target_id}` does not exist"
                )));
            }
            let pref = req.preference.unwrap_or_default();
            let gloss = req
                .content
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{} {}", pref.as_str(), target_id));
            let salt = format!("vote:{existing_user_count}:{target_id}:{}", pref.as_str());
            let nid = mint_census_record_id("cvote", &root_pubkey, &spec.prompt_id, &salt, now);
            let aid = mint_census_record_id("ca_vote", &root_pubkey, &spec.prompt_id, &salt, now);
            let mut meta = json!({
                "census_id": GENESIS_CENSUS_ID,
                "census_mode": "vote",
                "prompt_id": spec.prompt_id,
                "target_id": target_id,
                "preference": pref.as_str(),
            });
            if let Some(tc) = &normalized_trace {
                meta.as_object_mut().unwrap().insert(
                    "trace".to_owned(),
                    serde_json::to_value(tc).map_err(|e| StoreError::Internal(e.to_string()))?,
                );
            }
            (
                nid,
                aid,
                gloss,
                meta,
                ArrowRole::Preference,
                pref.arrow_type(),
                target_id,
            )
        }
        CensusAnswerMode::State => {
            let text = req
                .content
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    StoreError::InvalidInput(
                        "non-empty content is required when answering census in `state` mode"
                            .into(),
                    )
                })?
                .to_owned();
            let salt = format!("state:{existing_user_count}:{text}");
            let nid = mint_census_record_id("cstate", &root_pubkey, &spec.prompt_id, &salt, now);
            let aid = mint_census_record_id("ca_state", &root_pubkey, &spec.prompt_id, &salt, now);
            let mut meta = json!({
                "census_id": GENESIS_CENSUS_ID,
                "census_mode": "state",
                "prompt_id": spec.prompt_id,
            });
            if let Some(tc) = &normalized_trace {
                meta.as_object_mut().unwrap().insert(
                    "trace".to_owned(),
                    serde_json::to_value(tc).map_err(|e| StoreError::Internal(e.to_string()))?,
                );
            }
            (
                nid,
                aid,
                text,
                meta,
                ArrowRole::Causal,
                ArrowType::RepliesTo,
                spec.prompt_id.clone(),
            )
        }
        CensusAnswerMode::Fork => {
            let text = req
                .content
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    StoreError::InvalidInput(
                        "non-empty content is required when answering census in `fork` mode".into(),
                    )
                })?
                .to_owned();
            let fork_target = req
                .target_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(spec.prompt_id.as_str())
                .to_owned();
            let target_exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM nodes WHERE id = ?1",
                    params![fork_target],
                    |row| row.get(0),
                )
                .optional()?;
            if target_exists.is_none() {
                return Err(StoreError::InvalidInput(format!(
                    "fork target `{fork_target}` does not exist"
                )));
            }
            let salt = format!("fork:{existing_user_count}:{fork_target}:{text}");
            let nid = mint_census_record_id("cfork", &root_pubkey, &spec.prompt_id, &salt, now);
            let aid = mint_census_record_id("ca_fork", &root_pubkey, &spec.prompt_id, &salt, now);
            let mut meta = json!({
                "census_id": GENESIS_CENSUS_ID,
                "census_mode": "fork",
                "prompt_id": spec.prompt_id,
                "fork_target_id": fork_target,
            });
            if let Some(tc) = &normalized_trace {
                meta.as_object_mut().unwrap().insert(
                    "trace".to_owned(),
                    serde_json::to_value(tc).map_err(|e| StoreError::Internal(e.to_string()))?,
                );
            }
            (
                nid,
                aid,
                text,
                meta,
                ArrowRole::Causal,
                ArrowType::ForksFrom,
                fork_target,
            )
        }
    };

    insert_node_in_tx(
        tx,
        &NewNode {
            id: node_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pubkey.clone(),
            parent_id: None,
            span: None,
            content,
            visibility,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(jcs_string(&meta_obj)),
            created_at: now,
        },
    )?;

    let arrow_meta = json!({
        "census_id": GENESIS_CENSUS_ID,
        "prompt_id": spec.prompt_id,
        "census_mode": req.mode.as_str(),
    });
    insert_arrow_in_tx(
        tx,
        &NewArrow {
            id: arrow_id.clone(),
            source_id: node_id.clone(),
            target_id: arrow_target,
            role: arrow_role,
            arrow_type,
            author_pubkey: root_pubkey.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: Some(jcs_string(&arrow_meta)),
            valid_from: now,
            valid_until: None,
            created_at: now,
        },
    )?;

    let supersedes_arrow = if let Some(prev_id) = &req.supersedes_node_id {
        let sup_id = mint_census_record_id(
            "ca_sup",
            &root_pubkey,
            &spec.prompt_id,
            &format!("{node_id}->{prev_id}"),
            now,
        );
        insert_arrow_in_tx(
            tx,
            &NewArrow {
                id: sup_id.clone(),
                source_id: node_id.clone(),
                target_id: prev_id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root_pubkey,
                status: ArrowStatus::Canon,
                rationale: Some(format!("supersedes prior census answer `{prev_id}`")),
                meta_json: Some(jcs_string(&json!({
                    "census_id": GENESIS_CENSUS_ID,
                    "prompt_id": spec.prompt_id,
                }))),
                valid_from: now,
                valid_until: None,
                created_at: now,
            },
        )?;
        Some(tx.query_row(ARROW_SELECT, params![sup_id], row_to_arrow)?)
    } else {
        None
    };

    let node = tx.query_row(NODE_SELECT, params![node_id], row_to_node)?;
    let arrow = tx.query_row(ARROW_SELECT, params![arrow_id], row_to_arrow)?;
    let authorship_tier = node_authorship_tier(&node);

    Ok(CensusAnswerOutcome {
        prompt_id: spec.prompt_id.clone(),
        mode: req.mode,
        node,
        arrow,
        supersedes_arrow,
        authorship_tier,
    })
}

fn visibility_allowed_in_credo(vis: Visibility, include_staged: bool) -> bool {
    match vis {
        Visibility::Public => true,
        Visibility::Staged => include_staged,
        Visibility::Obfuscated | Visibility::VaultOnly => false,
    }
}

fn effective_vis_of(conn: &Connection, node_id: &str) -> Result<Visibility, StoreError> {
    let raw: String = conn.query_row(
        "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
        params![node_id],
        |row| row.get(0),
    )?;
    Visibility::from_stored(&raw)
}

pub(crate) fn render_living_credo_in_conn(
    conn: &Connection,
    format: CredoFormat,
    include_staged: bool,
) -> Result<RenderedCredo, StoreError> {
    let (author_pubkey, _) = root_seed(conn)?;
    let state = census_state_in_conn(conn)?;

    // Build map of arrow_id -> source_id + effective visibility check for votes so `vault_only`
    // vote nodes are NEVER included in any Living Credo format.
    struct VisiblePromptAnswers<'a> {
        spec: &'a CensusPromptState,
        votes: Vec<(
            &'a CensusUserVote,
            Option<&'a CensusOptionState>,
            AuthorshipTier,
        )>,
        statements: Vec<(&'a Node, AuthorshipTier)>,
        forks: Vec<(&'a Node, AuthorshipTier)>,
    }

    let mut visible_prompts = Vec::new();
    let mut traced_count = 0usize;
    let mut signed_count = 0usize;

    for prompt in &state.prompts {
        let mut v_votes = Vec::new();
        for vote in &prompt.user_votes {
            let source_id: Option<String> = conn
                .query_row(
                    "SELECT source_id FROM arrows WHERE id = ?1",
                    params![vote.arrow_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(src_id) = source_id {
                let src_node: Option<Node> = conn
                    .query_row(NODE_SELECT, params![src_id], row_to_node)
                    .optional()?;
                if let Some(src_node) = src_node {
                    let eff = effective_vis_of(conn, &src_node.id)?;
                    if !visibility_allowed_in_credo(src_node.visibility, include_staged)
                        || !visibility_allowed_in_credo(eff, include_staged)
                    {
                        continue;
                    }
                    let tier = node_authorship_tier(&src_node);
                    match tier {
                        AuthorshipTier::Traced => traced_count += 1,
                        AuthorshipTier::Signed => signed_count += 1,
                    }
                    let matched_opt = prompt
                        .options
                        .iter()
                        .find(|opt| opt.option_id == vote.target_id);
                    v_votes.push((vote, matched_opt, tier));
                }
            }
        }

        let mut v_statements = Vec::new();
        for stmt in &prompt.user_statements {
            let eff = effective_vis_of(conn, &stmt.id)?;
            if visibility_allowed_in_credo(stmt.visibility, include_staged)
                && visibility_allowed_in_credo(eff, include_staged)
            {
                let tier = node_authorship_tier(stmt);
                match tier {
                    AuthorshipTier::Traced => traced_count += 1,
                    AuthorshipTier::Signed => signed_count += 1,
                }
                v_statements.push((stmt, tier));
            }
        }

        let mut v_forks = Vec::new();
        for fork in &prompt.user_forks {
            let eff = effective_vis_of(conn, &fork.id)?;
            if visibility_allowed_in_credo(fork.visibility, include_staged)
                && visibility_allowed_in_credo(eff, include_staged)
            {
                let tier = node_authorship_tier(fork);
                match tier {
                    AuthorshipTier::Traced => traced_count += 1,
                    AuthorshipTier::Signed => signed_count += 1,
                }
                v_forks.push((fork, tier));
            }
        }

        if !v_votes.is_empty() || !v_statements.is_empty() || !v_forks.is_empty() {
            visible_prompts.push(VisiblePromptAnswers {
                spec: prompt,
                votes: v_votes,
                statements: v_statements,
                forks: v_forks,
            });
        }
    }

    let included_prompts = visible_prompts.len();

    let content = match format {
        CredoFormat::Jsonl => super::jsonl::export_jsonl_in_conn(conn, include_staged)?.jsonl,
        CredoFormat::Markdown => {
            let mut md = String::new();
            md.push_str("# Living Credo — Genesis Census v1\n\n");
            md.push_str(&format!("- **Author:** `{author_pubkey}`\n"));
            md.push_str(&format!("- **Answered Prompts:** {included_prompts}\n"));
            md.push_str(&format!(
                "- **Provenance:** {traced_count} `traced`, {signed_count} `signed`\n\n"
            ));
            let mut current_tier = 0u8;
            for item in &visible_prompts {
                if item.spec.tier != current_tier {
                    current_tier = item.spec.tier;
                    md.push_str(&format!(
                        "## Tier {}: {}\n\n",
                        item.spec.tier, item.spec.tier_name
                    ));
                }
                md.push_str(&format!(
                    "### {}. {}\n*Prompt ID:* `{}`\n\n",
                    item.spec.index, item.spec.question, item.spec.prompt_id
                ));
                for (vote, opt, tier) in &item.votes {
                    if let Some(opt) = opt {
                        md.push_str(&format!(
                            "- **Vote ({})** [{}]: **Option {}** — {}\n",
                            vote.preference, tier, opt.label, opt.text
                        ));
                    } else {
                        md.push_str(&format!(
                            "- **Vote ({})** [{}]: `{}`\n",
                            vote.preference, tier, vote.target_id
                        ));
                    }
                }
                for (stmt, tier) in &item.statements {
                    if let Some(tc) = extract_trace_commitment(stmt) {
                        md.push_str(&format!(
                            "- **Statement** [`{}` · `{}` · {} bursts]: {}\n",
                            tier, stmt.id, tc.burst_count, stmt.content
                        ));
                    } else {
                        md.push_str(&format!(
                            "- **Statement** [`{}` · `{}`]: {}\n",
                            tier, stmt.id, stmt.content
                        ));
                    }
                }
                for (fork, tier) in &item.forks {
                    md.push_str(&format!(
                        "- **Fork** [`{}` · `{}`]: {}\n",
                        tier, fork.id, fork.content
                    ));
                }
                md.push('\n');
            }
            md
        }
        CredoFormat::Html => {
            let mut html = String::new();
            html.push_str(
                "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n",
            );
            html.push_str("<title>Living Credo — Genesis Census v1</title>\n</head>\n<body>\n");
            html.push_str("<article class=\"stet-living-credo\">\n");
            html.push_str("<header>\n<h1>Living Credo</h1>\n");
            html.push_str(&format!(
                "<p class=\"author\">Author: <code>{}</code></p>\n",
                escape_html(&author_pubkey)
            ));
            html.push_str(&format!(
                "<p class=\"provenance\">{included_prompts} prompts · {traced_count} traced · {signed_count} signed</p>\n</header>\n"
            ));
            for item in &visible_prompts {
                html.push_str(&format!(
                    "<section class=\"census-prompt\" data-prompt-id=\"{}\" data-tier=\"{}\">\n",
                    escape_html(&item.spec.prompt_id),
                    item.spec.tier
                ));
                html.push_str(&format!(
                    "<h2>{}. {}</h2>\n",
                    item.spec.index,
                    escape_html(&item.spec.question)
                ));
                for (vote, opt, tier) in &item.votes {
                    let label = match opt {
                        Some(o) => format!("Option {}: {}", o.label, o.text),
                        None => vote.target_id.clone(),
                    };
                    html.push_str(&format!(
                        "<p class=\"census-vote\" data-preference=\"{}\" data-tier=\"{}\"><strong>{}</strong>: {}</p>\n",
                        escape_html(&vote.preference),
                        tier,
                        escape_html(&vote.preference),
                        escape_html(&label)
                    ));
                }
                for (stmt, tier) in &item.statements {
                    html.push_str(&format!(
                        "<blockquote class=\"census-statement\" data-node-id=\"{}\" data-provenance=\"{}\">{}</blockquote>\n",
                        escape_html(&stmt.id),
                        tier,
                        escape_html(&stmt.content)
                    ));
                }
                for (fork, tier) in &item.forks {
                    html.push_str(&format!(
                        "<blockquote class=\"census-fork\" data-node-id=\"{}\" data-provenance=\"{}\">{}</blockquote>\n",
                        escape_html(&fork.id),
                        tier,
                        escape_html(&fork.content)
                    ));
                }
                html.push_str("</section>\n");
            }
            html.push_str("</article>\n</body>\n</html>\n");
            html
        }
    };

    Ok(RenderedCredo {
        format,
        author_pubkey,
        included_prompts,
        traced_count,
        signed_count,
        content,
    })
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

// ---- diff_census_jsonl ----------------------------------------------------------------------

#[derive(Default)]
struct ParsedPromptSlice {
    /// `(target_id, "prefers" | "rejects")`
    votes: Vec<(String, String)>,
    statements: Vec<WireNode>,
    forks: Vec<WireNode>,
}

struct ParsedCensusStream {
    primary_author: Option<String>,
    by_prompt: BTreeMap<String, ParsedPromptSlice>,
    all_nodes: BTreeMap<String, WireNode>,
    contradicts: Vec<WireArrow>,
}

fn parse_census_stream(jsonl: &str) -> Result<ParsedCensusStream, StoreError> {
    let envelopes = parse_and_verify_jsonl(jsonl)?;
    let catalog_pubkey = genesis_census_actor_pubkey();
    let catalog = genesis_census_catalog();

    let mut prompt_ids: BTreeSet<&str> = BTreeSet::new();
    let mut option_to_prompt: BTreeMap<&str, &str> = BTreeMap::new();
    for spec in catalog {
        prompt_ids.insert(spec.prompt_id.as_str());
        for opt in &spec.options {
            option_to_prompt.insert(opt.option_id.as_str(), spec.prompt_id.as_str());
        }
    }

    let mut delegations: BTreeMap<String, DelegationRecord> = BTreeMap::new();
    let mut nodes: Vec<WireNode> = Vec::new();
    let mut arrows: Vec<WireArrow> = Vec::new();
    let mut pruned_targets: BTreeSet<String> = BTreeSet::new();

    for env in envelopes {
        match env {
            WireEnvelope::Delegation(d) => {
                delegations.insert(d.child_pubkey.clone(), d);
            }
            WireEnvelope::Node(n) => nodes.push(n),
            WireEnvelope::Arrow(a) => arrows.push(a),
            WireEnvelope::Attestation(att) => {
                if matches!(
                    att.standing,
                    AttestationStanding::Pruned | AttestationStanding::Revoked
                ) {
                    pruned_targets.insert(att.target_id);
                } else if att.standing == AttestationStanding::Canon {
                    pruned_targets.remove(&att.target_id);
                }
            }
        }
    }

    // Verify non-human nodes carry delegations in the stream.
    for n in &nodes {
        if n.author_role != AuthorRole::Human && !delegations.contains_key(&n.author_pubkey) {
            return Err(StoreError::InvalidInput(format!(
                "non-human node `{}` in census jsonl lacks a signed DelegationRecord",
                n.id
            )));
        }
    }

    let active_arrows: Vec<WireArrow> = arrows
        .into_iter()
        .filter(|a| !pruned_targets.contains(&a.id))
        .collect();

    let superseded_nodes: BTreeSet<String> = active_arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::Supersedes)
        .map(|a| a.target_id.clone())
        .collect();

    let mut all_nodes: BTreeMap<String, WireNode> = BTreeMap::new();
    let mut primary_author: Option<String> = None;
    for n in nodes {
        if pruned_targets.contains(&n.id) || superseded_nodes.contains(&n.id) {
            continue;
        }
        if n.author_pubkey != catalog_pubkey && primary_author.is_none() {
            let root_author = delegations
                .get(&n.author_pubkey)
                .map(|d| d.operator_pubkey.clone())
                .unwrap_or_else(|| n.author_pubkey.clone());
            primary_author = Some(root_author);
        }
        all_nodes.insert(n.id.clone(), n);
    }

    let mut by_prompt: BTreeMap<String, ParsedPromptSlice> = BTreeMap::new();
    let mut seen_statements: BTreeSet<String> = BTreeSet::new();
    let mut seen_forks: BTreeSet<String> = BTreeSet::new();
    let mut contradicts: Vec<WireArrow> = Vec::new();

    for arrow in active_arrows {
        if arrow.author_pubkey == catalog_pubkey || superseded_nodes.contains(&arrow.source_id) {
            continue;
        }
        if primary_author.is_none() {
            let root_author = delegations
                .get(&arrow.author_pubkey)
                .map(|d| d.operator_pubkey.clone())
                .unwrap_or_else(|| arrow.author_pubkey.clone());
            primary_author = Some(root_author);
        }
        match arrow.arrow_type {
            ArrowType::Prefers | ArrowType::Rejects => {
                let resolved_prompt = option_to_prompt
                    .get(arrow.target_id.as_str())
                    .map(|s| (*s).to_owned())
                    .or_else(|| {
                        arrow
                            .meta
                            .as_object()
                            .and_then(|m| m.get("prompt_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .or_else(|| {
                        all_nodes.get(&arrow.source_id).and_then(|n| {
                            n.meta
                                .as_object()
                                .and_then(|m| m.get("prompt_id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                    });
                if let Some(pid) = resolved_prompt {
                    if prompt_ids.contains(pid.as_str()) {
                        by_prompt.entry(pid).or_default().votes.push((
                            arrow.target_id.clone(),
                            arrow.arrow_type.as_str().to_owned(),
                        ));
                    }
                }
            }
            ArrowType::RepliesTo => {
                if prompt_ids.contains(arrow.target_id.as_str()) {
                    if let Some(node) = all_nodes.get(&arrow.source_id) {
                        if seen_statements.insert(node.id.clone()) {
                            by_prompt
                                .entry(arrow.target_id.clone())
                                .or_default()
                                .statements
                                .push(node.clone());
                        }
                    }
                }
            }
            ArrowType::ForksFrom => {
                let resolved_prompt = if prompt_ids.contains(arrow.target_id.as_str()) {
                    Some(arrow.target_id.clone())
                } else {
                    option_to_prompt
                        .get(arrow.target_id.as_str())
                        .map(|s| (*s).to_owned())
                        .or_else(|| {
                            all_nodes.get(&arrow.source_id).and_then(|n| {
                                n.meta
                                    .as_object()
                                    .and_then(|m| m.get("prompt_id"))
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)
                            })
                        })
                };
                if let Some(pid) = resolved_prompt {
                    if prompt_ids.contains(pid.as_str()) {
                        if let Some(node) = all_nodes.get(&arrow.source_id) {
                            if seen_forks.insert(node.id.clone()) {
                                by_prompt.entry(pid).or_default().forks.push(node.clone());
                            }
                        }
                    }
                }
            }
            ArrowType::Contradicts => {
                contradicts.push(arrow);
            }
            _ => {}
        }
    }

    Ok(ParsedCensusStream {
        primary_author,
        by_prompt,
        all_nodes,
        contradicts,
    })
}

fn node_prompt_id<'a>(
    node_id: &str,
    local: &'a ParsedCensusStream,
    peer: &'a ParsedCensusStream,
) -> Option<String> {
    let lookup = |stream: &ParsedCensusStream| -> Option<String> {
        stream.all_nodes.get(node_id).and_then(|n| {
            n.meta
                .as_object()
                .and_then(|m| m.get("prompt_id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    };
    lookup(local).or_else(|| lookup(peer))
}

/// Cryptographically verify and diff two `.stet.jsonl` exports across shared *Genesis Census v1*
/// deterministic `prompt_id` and `option_id` binding sites.
pub fn diff_census_jsonl(
    local_jsonl: &str,
    peer_jsonl: &str,
) -> Result<CensusDiffReport, StoreError> {
    let local = parse_census_stream(local_jsonl)?;
    let peer = parse_census_stream(peer_jsonl)?;
    let catalog = genesis_census_catalog();

    let mut shared_answered_prompts = 0usize;
    let mut agreements = Vec::new();
    let mut divergences = Vec::new();
    let mut forks = Vec::new();
    let mut synthesis_opportunities = Vec::new();

    // Index any explicit `contradicts` arrows by prompt_id.
    let mut explicit_contradicts: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for arrow in local.contradicts.iter().chain(peer.contradicts.iter()) {
        if let Some(pid) = node_prompt_id(&arrow.source_id, &local, &peer)
            .or_else(|| node_prompt_id(&arrow.target_id, &local, &peer))
        {
            explicit_contradicts
                .entry(pid)
                .or_default()
                .push((arrow.source_id.clone(), arrow.target_id.clone()));
        }
    }

    for spec in catalog {
        let l_slice = local.by_prompt.get(&spec.prompt_id);
        let p_slice = peer.by_prompt.get(&spec.prompt_id);

        let l_answered = l_slice.is_some_and(|s| {
            !s.votes.is_empty() || !s.statements.is_empty() || !s.forks.is_empty()
        });
        let p_answered = p_slice.is_some_and(|s| {
            !s.votes.is_empty() || !s.statements.is_empty() || !s.forks.is_empty()
        });
        if l_answered && p_answered {
            shared_answered_prompts += 1;
        }

        // Forks (prompts reframed by either or both minds).
        let l_forks: Vec<String> = l_slice
            .map(|s| s.forks.iter().map(|n| n.id.clone()).collect())
            .unwrap_or_default();
        let p_forks: Vec<String> = p_slice
            .map(|s| s.forks.iter().map(|n| n.id.clone()).collect())
            .unwrap_or_default();
        if !l_forks.is_empty() || !p_forks.is_empty() {
            let forked_by = match (!l_forks.is_empty(), !p_forks.is_empty()) {
                (true, true) => "both",
                (true, false) => "local",
                (false, true) => "peer",
                (false, false) => unreachable!(),
            };
            forks.push(CensusForkDiff {
                prompt_id: spec.prompt_id.clone(),
                question: spec.question.clone(),
                forked_by: forked_by.to_owned(),
                local_fork_ids: l_forks,
                peer_fork_ids: p_forks,
            });
        }

        if let (Some(ls), Some(ps)) = (l_slice, p_slice) {
            let mut local_votes: BTreeMap<&str, &str> = BTreeMap::new();
            for (target, pref) in &ls.votes {
                local_votes.insert(target.as_str(), pref.as_str());
            }
            let mut peer_votes: BTreeMap<&str, &str> = BTreeMap::new();
            for (target, pref) in &ps.votes {
                peer_votes.insert(target.as_str(), pref.as_str());
            }

            // 1. Same option_id voted on by both minds -> agreement or opposite-polarity divergence.
            let mut shared_option_agreement = false;
            let mut opposite_recorded = false;
            for (target, &l_pref) in &local_votes {
                if let Some(&p_pref) = peer_votes.get(target) {
                    if l_pref == p_pref {
                        if l_pref == "prefers" {
                            shared_option_agreement = true;
                        }
                        agreements.push(CensusAgreement {
                            prompt_id: spec.prompt_id.clone(),
                            question: spec.question.clone(),
                            option_id: (*target).to_owned(),
                            preference: l_pref.to_owned(),
                        });
                    } else {
                        opposite_recorded = true;
                        divergences.push(CensusDivergence {
                            prompt_id: spec.prompt_id.clone(),
                            question: spec.question.clone(),
                            kind: "opposite_preference".to_owned(),
                            local_target_id: Some((*target).to_owned()),
                            local_preference: Some(l_pref.to_owned()),
                            peer_target_id: Some((*target).to_owned()),
                            peer_preference: Some(p_pref.to_owned()),
                        });
                    }
                }
            }

            // 2. Competing `prefers` choices on the same prompt (e.g. Option A vs Option B).
            if !shared_option_agreement && !opposite_recorded {
                let l_preferred: Vec<&str> = local_votes
                    .iter()
                    .filter(|(_, &pref)| pref == "prefers")
                    .map(|(&target, _)| target)
                    .collect();
                let p_preferred: Vec<&str> = peer_votes
                    .iter()
                    .filter(|(_, &pref)| pref == "prefers")
                    .map(|(&target, _)| target)
                    .collect();
                for &lt in &l_preferred {
                    for &pt in &p_preferred {
                        if lt != pt {
                            divergences.push(CensusDivergence {
                                prompt_id: spec.prompt_id.clone(),
                                question: spec.question.clone(),
                                kind: "competing_options".to_owned(),
                                local_target_id: Some(lt.to_owned()),
                                local_preference: Some("prefers".to_owned()),
                                peer_target_id: Some(pt.to_owned()),
                                peer_preference: Some("prefers".to_owned()),
                            });
                        }
                    }
                }
            }

            // 3. Synthesis opportunities: both minds wrote statements with distinct claims/anchors.
            for l_stmt in &ls.statements {
                for p_stmt in &ps.statements {
                    if l_stmt.id != p_stmt.id && l_stmt.content.trim() != p_stmt.content.trim() {
                        synthesis_opportunities.push(CensusSynthesisOpportunity {
                            prompt_id: spec.prompt_id.clone(),
                            question: spec.question.clone(),
                            local_node_id: l_stmt.id.clone(),
                            peer_node_id: p_stmt.id.clone(),
                            local_content: l_stmt.content.clone(),
                            peer_content: p_stmt.content.clone(),
                        });
                    }
                }
            }
        }

        // 4. Explicit `contradicts` arrows on this prompt.
        if let Some(pairs) = explicit_contradicts.get(&spec.prompt_id) {
            for (src, dst) in pairs {
                divergences.push(CensusDivergence {
                    prompt_id: spec.prompt_id.clone(),
                    question: spec.question.clone(),
                    kind: "contradicts_arrow".to_owned(),
                    local_target_id: Some(src.clone()),
                    local_preference: None,
                    peer_target_id: Some(dst.clone()),
                    peer_preference: None,
                });
            }
        }
    }

    Ok(CensusDiffReport {
        census_id: GENESIS_CENSUS_ID.to_owned(),
        local_author_pubkey: local.primary_author,
        peer_author_pubkey: peer.primary_author,
        shared_answered_prompts,
        agreements,
        divergences,
        forks,
        synthesis_opportunities,
    })
}
