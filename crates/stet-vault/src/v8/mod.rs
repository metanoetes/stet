//! The v8 vault: typed graph core (`nodes` / `arrows` / `arrow_witnesses`), one mutable text
//! scratchpad (`live_projections`), key identity, and the one-way v7 → v8 migration.
//!
//! This module is the sole vault runtime (`v8` typed graph). It reuses `crate::store`'s shared
//! [`Key`], [`DurableAck`] (returned only after `COMMIT` under `synchronous=FULL`), [`StoreError`],
//! and the v1–v6 → v7 schema upgrade path; after v7 → v8 migration the `v7_*` tables remain as a
//! read-only encrypted archive inside the vault.
//!
//! **Open** ([`Vault::open`] / [`Vault::open_in_memory`]): unlock → locked pragmas →
//! by `PRAGMA user_version`: `8` verifies; `7` migrates atomically; `0` creates v8 only if the
//! file has no user objects; anything else fails closed. Then the root identity is created once
//! if absent. Only then is the connection moved onto the writer thread.
//!
//! **Identity** is silent: a 24-word BIP-39 phrase and secp256k1 root keypair are generated on
//! first open and stored only inside the encrypted file. [`Vault::export_recovery_phrase`] is the
//! single explicit way out. No first-launch UI.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::store::{DurableAck, Key, PragmaState, StoreError};

pub mod active;
pub mod autowire;
pub mod brief;
pub mod census;
pub mod crawler;
pub mod credo_prompts;
pub mod daemon;
pub mod densify;
pub mod doctor;
pub mod embedding;
pub mod identity;
pub mod mcp_tools;
pub mod memome;
pub mod model;
pub mod nostr;
pub mod posture;
pub mod privacy;
pub mod project;
pub mod prompt_essay;
pub mod protocol;
pub mod retrieval;
pub mod routing;
pub mod schema;
pub mod sensor_trace;
pub mod settle_gate;
pub mod signing;
pub mod sleep;
pub mod stances;
pub mod themes;
pub mod trace;
pub(crate) mod util;
pub mod weiqi_gauge;
mod writer;

use schema::{apply_pragmas, read_pragma_state, set_busy_timeout, unlock};
use writer::{ReaderPool, Writer, DEFAULT_READER_POOL_SIZE};

pub use active::{
    ensure_v8_taste_tables, AddTasteRuleRequest, ReanalyzeTasteOutcome, ReanalyzeTasteRequest,
    SetTasteRuleActiveRequest,
};
pub use autowire::{
    extract_autowire_signals, is_stopword_meme_label, normalize_meme_label, strip_code_regions,
    AutowireReport, AutowireSignals, CompileOntologyOutcome, CompileOntologyRequest,
    ProposeNodeOutcome, ProposeNodeRequest, ProposedNodeArrowInput,
    MAX_PROPOSED_BOT_NODES_PER_HOUR,
};
pub use brief::{
    BriefCanonItem, BriefDpoContrast, BriefGhostMeme, BriefMemeItem, BriefMemeRelation,
    BriefNegativeSpace, BriefPivotItem, BriefSupersededItem, BriefSynthesisItem, BriefTensionItem,
    BriefVoiceAndPosture, CachedDistillation, HumanDecisionEntry, TentativeDecisionEntry,
    TopicBrief, TopicBriefRequest,
};
pub use crawler::{
    CrawlReport, CrawlRequest, CrawlerFindingSummary, CrawlerSpecies, HasseEdgeView,
    MemomeStrandsReport, MemomeStrandsRequest, MemosomeNodeView, MemosomeStrand, PatchBudget,
    PatchNode, PauseReleaseGate, ReceptivePatch, SpeciesCrawlReport,
};
pub use credo_prompts::{
    classify_micro_turn_stance, compact_assistant_proposal_excerpt,
    extract_mermaid_flowchart_block, is_context_only_local_meta, is_credo_frontmatter,
    is_micro_prompt_text, is_micro_turn_node, is_substantive_assistant_proposal,
    meta_has_prompt_friction, parse_mermaid_credo, prompt_signal_class,
    read_hermes_user_prompts_readonly, ChronologyFindingsRequest, ChronologyFindingsResponse,
    HermesPromptRow, MemeWebQueryRequest, MemeWebQueryResponse, MermaidCredoEdge,
    MermaidCredoIngestOutcome, MermaidCredoNode, MicroTurnStance, ParsedMermaidCredo,
    PreparedTurnNode, PromptQuoteHit, MICRO_PROMPT_MAX_CHARS,
};
pub use densify::{
    DensifyGraphOutcome, DensifyGraphRequest, DEFAULT_KNN_SIM_THRESHOLD,
    DEFAULT_MEME_SIM_THRESHOLD, PRED_SEMANTIC_BRIDGE,
};
pub use doctor::{
    DoctorFixSummary, DoctorIssue, DoctorReport, DoctorRequest, DoctorSeverity, DoctorStats,
};
pub use embedding::{
    EmbedderConfig, EmbedderGate, HttpQueryEmbedder, QueryEmbedder, ACTIVE_EMBEDDING_SPACE_KEY,
    DEFAULT_EMBEDDING_SPACE,
};
pub use identity::RootEntropy;
pub use mcp_tools::{
    ensure_mcp_tables, CandidateTasteRule, CognitiveProfile, CognitiveProfileRequest,
    FrictionEvents, FrictionRequest, LineageRequest, ListPeerSlicesOutcome, ListPeerSlicesRequest,
    MarginCardAction, MarginCardDecision, MarginCardOutcome, MarginCardProposal, McpToolError,
    NewMarginCardProposal, NodeLineage, PeerSliceArrowView, PeerSliceNodeView, PeerSliceView,
    ProfileScope, ResolveMarginCardOutcome, ResolveMarginCardRequest, Superposition,
    SuperpositionRequest, TasteProfile, TimeWindow,
};
pub use memome::{
    ClearMemomeFlagRequest, EmitCrawlerFindingOutcome, EmitCrawlerFindingRequest, FindingKind,
    FlagMarkKind, FlagPolarity, FlagSource, InboxAction, InboxState, ListMemomeFlagsRequest,
    ListSubconsciousInboxRequest, MemomeFlag, RegionInboxItem, ResolveInboxItemOutcome,
    ResolveInboxItemRequest, ResolvedBindingProfile, SetMemomeFlagRequest,
    SubconsciousInboxResponse, SuggestedEdge, MAX_UNREAD_PER_SPECIES,
};
pub use model::{
    Actor, Arrow, ArrowRole, ArrowStatus, ArrowType, ArrowWitness, Attestation,
    AttestationStanding, AuthorRole, Delegation, DpoPair, KeyOrigin, LiveProjection, NewArrow,
    NewArrowWitness, NewLiveProjection, NewNode, Node, NodeKind, ProjectionKind, Visibility,
};
pub use posture::{
    cap_active_profile, derived_bot_label, ensure_dpo_model_columns, ensure_model_posture_tables,
    extract_model_from_actor_label, model_matches, normalize_model_id, normalize_optional_model_id,
    EffectiveModelPolicy, ModelAiPosture, ModelDpoHint, ModelPostureOverview, ModelPosturePolicy,
    SetModelPosturePolicyRequest,
};
pub use privacy::{
    coarsen_utc_day_ms, keychain_status_for_key_file, parse_keychain_sentinel,
    read_key_from_macos_keychain, restore_encrypted_snapshot, strip_stylometric_trace_meta,
    unwrap_key_file_from_macos_keychain, wrap_key_file_in_macos_keychain, BackupManifest,
    BackupVaultOutcome, BackupVaultRequest, KeychainStatus, RestoreVaultOutcome,
    SetOffTheRecordOutcome, SetOffTheRecordRequest, ShredScratchpadOutcome, ShredScratchpadRequest,
    KEYCHAIN_SENTINEL_PREFIX, KEYCHAIN_SERVICE,
};
pub use project::{
    discover_project_slug_from_dir, normalize_project_slug, sanitize_slug_candidate,
    ListProjectsResponse, ProjectCodeDecisionsRequest, ProjectCodeDecisionsResponse,
    ProjectCodeRefInput, ProjectDecisionView, ProjectNoteKind, ProjectSummaryItem,
    ProjectTensionView, RecordProjectNoteOutcome, RecordProjectNoteRequest,
    RenderProjectMarkdownRequest, RenderProjectMarkdownResponse,
    SetProjectThoughtFieldVisibilityRequest, SliceScope,
};
pub use prompt_essay::{
    parse_stet_refs_from_prompt, EngagedEssayRef, ImportDshTurnEngagement, ImportedToolEvent,
    MintQuoteSpanOutcome, MintQuoteSpanRequest, StagePromptTraceOutcome, StagePromptTraceRequest,
    PRED_CATALYZED_BY, PRED_EDITS_DRAFT, PRED_PROMPTS_ON, PRED_QUOTES,
};
pub use protocol::{
    extract_meme_formula, extract_meme_synthesis, sanitize_meme_formula, AttestArrowOutcome,
    AttestArrowRequest, BurstGraphOutcome, BurstGraphRequest, CiteExternalSourceOutcome,
    CiteExternalSourceRequest, CreateArrowRequest, CreateDocumentRequest, CreateTraceGlossOutcome,
    CreateTraceGlossRequest, EnsureMemeOutcome, EnsureMemeRequest, EssayDraftBlockInput,
    ExportJsonlOutcome, ImportDshTurnOutcome, ImportDshTurnRequest, ImportJsonlOutcome,
    ImportJsonlRequest, IngestTraceOutcome, IngestV8PulseOutcome, InvalidJsonlLine,
    LoadEssayAutomergeOutcome, LoadEssayAutomergeRequest, MemeQuoteGloss, MemeSynthesis,
    PeerImportReport, ProposeArrowRequest, SaveEssayDraftOutcome, SaveEssayDraftRequest,
    SettleEditionOutcome, SettleEditionRequest, TraceSummary,
};
pub use retrieval::{
    CompactSearchFieldResult, CompactSearchHit, ListUnembeddedNodesOutcome,
    ListUnembeddedNodesRequest, NodeSubgraph, PendingSemanticNode, SearchFieldExtendedRequest,
    SearchFieldRequest, SearchFieldResult, SearchHit, SearchRouteRank, SearchSort, TimelineItem,
    TimelineQueryRequest, TimelineQueryResult, TopologyLens, UpsertEmbeddingRequest,
    WalkArrowsRequest, WalkArrowsResult, WalkNode, DEFAULT_RETRIEVAL_KINDS,
};
pub use routing::{
    classify_meme_grounding, ensure_compile_meta_table, extract_inline_quote_attribution,
    extract_markdown_authored_at_ms, extract_markdown_provenance, format_epoch_ms_iso_date,
    parse_chronology_audit_json, parse_compiler_json, parse_essay_argument_json,
    parse_meme_synthesis_json, resolve_effective_routing, ChronologyAuditReport, ChronologyFinding,
    EffectiveRoleRoute, EffectiveRoutingTable, EssayArgumentMap, EssayMemeItem, HttpChatEndpoint,
    MemeArgumentWeb, MemeRelationItem, ModelRole, ModelRoleSlot, ModelRoutingConfig,
    ModelRoutingOverview, ParsedEssayMeme, ParsedMemeRelation, QuoteProvenance,
    SetModelRoutingRequest, WebEssaySummary, WebMemeEdge, WebMemeNode, MODEL_ROUTING_META_KEY,
};
pub use schema::{MigrationReport, SCHEMA_VERSION_V7, SCHEMA_VERSION_V8};
pub use sensor_trace::{
    evaluate_sensor_burst, normalize_sensor_host_app, resolve_sensor_host_app, sensor_host_matches,
    ConsumedSensorTrace, SensorBiometricSummary, SensorBurstBiometrics, SensorKeyEvent,
    SensorKeyKind, StageSensorBurstOutcome, StageSensorBurstRequest, BURST_PAUSE_US,
};
pub use settle_gate::{
    evaluate_pinned_rule_on_block, is_rule_deterministically_lintable, CanonCollisionWarning,
    PendingAgentBlock, PreviewSettleOutcome, PreviewSettleRequest, TasteRuleViolation,
    VaultOnlyCollision,
};
pub use sleep::{AlignMemesOutcome, AlignMemesRequest, AlignedMemePair};
pub use stances::{
    CanonizeStanceRequest, CompileStancesOutcome, CompileStancesRequest,
    ListProposedStancesRequest, ListProposedStancesResponse, ProposedStanceItem,
    PruneStanceOutcome, PruneStanceRequest, ReclassifyStanceOutcome, ReclassifyStanceRequest,
    PRED_REFINES,
};
pub use themes::{
    CompileThemesOutcome, CompileThemesRequest, ThemeCandidatePreview, THEME_PROMOTER_SPECIES,
    THEME_PROPOSAL_FINDING_SLUG,
};
pub use weiqi_gauge::{
    is_anchored_provenance, is_retirement_relation, provenance_weight, relation_polarity,
    relation_polarity_with_rebuttals, AjiTrace, AuditAjiTrace, AuditEdgeView, AuditFrustratedCycle,
    AuditKoThreatSuggestion, AuditNodeView, AuditScopeSplit, EpistemicAuditReport,
    EpistemicAuditRequest, EpistemicAuditSummary, EpistemicEdge, EpistemicNode, KoThreatQuery,
    ScopeSplit, SignedLaplacianSpectrum, WeiqiGaugeKernel, WeiqiGaugeOutcome, ANCHORED_PROVENANCE,
    NEGATIVE_RELATIONS, POSITIVE_RELATIONS, RETIREMENT_RELATIONS,
};

/// Unix epoch milliseconds, or `0` if the clock is before the epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// One row of the `actor_derivations` ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivationRecord {
    /// The operator (root) pubkey.
    pub operator_key: String,
    /// The child's role.
    pub author_role: AuthorRole,
    /// The label the child was minted under.
    pub label: String,
    /// The stable derivation index (not a secret).
    pub deriv_index: i64,
    /// The child's 64-hex x-only pubkey.
    pub child_pubkey: String,
    /// Unix epoch milliseconds.
    pub created_at: i64,
}

/// Filtered request options for [`Vault::get_session_turns_filtered`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionTurnsRequest {
    pub session_id: String,
    #[serde(default)]
    pub around_node_id: Option<String>,
    #[serde(default)]
    pub window: Option<usize>,
    #[serde(default)]
    pub dedup: Option<bool>,
    #[serde(default)]
    pub compact: Option<bool>,
    #[serde(default)]
    pub include_assistant: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Compact turn projection returned by [`Vault::get_session_turns_filtered`] when `compact: true`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompactSessionTurn {
    pub id: String,
    pub kind: NodeKind,
    pub created_at: i64,
    pub date_iso: String,
    pub author_role: AuthorRole,
    pub provenance_role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub content_truncated: bool,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_peer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tentative_stance_rationale: Option<String>,
}

impl CompactSessionTurn {
    fn from_node(node: Node) -> Self {
        let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
        let local_meta = serde_json::from_str::<Value>(&node.local_meta_json).ok();
        let provenance_role = retrieval::resolve_node_provenance_role(
            node.author_role,
            meta.as_ref(),
            local_meta.as_ref(),
        );
        let model = posture::extract_node_model(&node);
        let host = retrieval::extract_node_host(meta.as_ref());
        let session_id = retrieval::extract_node_session_id(meta.as_ref());
        let turn_index = retrieval::extract_node_turn_index(meta.as_ref(), local_meta.as_ref());
        let date_iso = routing::format_epoch_ms_iso_date(node.created_at);
        let (content, content_truncated) = retrieval::truncate_compact_content(
            &node.content,
            retrieval::COMPACT_CONTENT_MAX_CHARS,
        );
        Self {
            id: node.id,
            kind: node.kind,
            created_at: node.created_at,
            date_iso,
            author_role: node.author_role,
            provenance_role,
            model,
            host,
            session_id,
            turn_index,
            parent_id: node.parent_id,
            content_truncated,
            content,
            human_stance: None,
            stance_peer_id: None,
            tentative_stance: None,
            tentative_stance_peer_id: None,
            tentative_stance_confidence: None,
            tentative_stance_rationale: None,
        }
    }
}

/// Request to settle a document's live scratchpad into immutable nodes.
///
/// `block_ids` selects which `(doc_id, block_id)` rows to settle; an empty list settles every
/// live block of the document. A named block that has no live row is refused, so a settle is
/// always all-or-nothing and never silently partial.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleRequest {
    /// The document node; must exist.
    pub doc_id: String,
    /// The blocks to settle; empty means all of them.
    #[serde(default)]
    pub block_ids: Vec<String>,
}

/// One live block after settle: the immutable node minted from it and its `contains` arrow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledBlock {
    /// The settled `(doc_id, block_id)` key's block half.
    pub block_id: String,
    /// The new immutable node (`kind = block`, `parent_id = doc_id`).
    pub node_id: String,
    /// The canon `contains` arrow from the document to the node.
    pub arrow_id: String,
    /// The projection's head digest as stored on the scratchpad.
    pub projection_head_hash: String,
    /// The canonical head identity of the minted node (`meta_json.head_hash`).
    pub head_hash: String,
    /// The canonical heads of the minted node (`meta_json.heads`).
    pub heads: Vec<String>,
}

/// The result of one settle transaction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettleOutcome {
    /// The document that was settled.
    pub doc_id: String,
    /// The blocks settled, in `block_id` order.
    pub settled: Vec<SettledBlock>,
    /// Live blocks of the document still on the scratchpad after the settle.
    pub remaining: usize,
}

/// An open v8 encrypted vault. Dropping it closes pooled read-only WAL handles first, then drains
/// queued writes, checkpoints/stops the writer thread, and closes the writer SQLCipher connection;
/// [`Vault::close`] does the same with an explicit error.
/// Exact hidden/total counts returned alongside `field_state({ scope: "console" })`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleFieldCounts {
    pub dsh_turn_count: usize,
    pub burst_count: usize,
    pub total_matching_nodes: usize,
    pub total_matching_arrows: usize,
    pub truncated_nodes: bool,
    pub truncated_arrows: bool,
}

pub struct Vault {
    pub(crate) readers: ReaderPool,
    writer: Writer,
    pub(crate) topology_cache: Mutex<Option<Arc<retrieval::TopologySnapshot>>>,
    pub(crate) embedder: Arc<embedding::EmbedderGate>,
    pub(crate) active: active::V8ActiveSession,
    pub(crate) prompt_traces: prompt_essay::V8PromptTraceRing,
}

// ---- open / close ------------------------------------------------------------------------

fn user_objects(conn: &Connection) -> Result<i64, StoreError> {
    Ok(conn.query_row(
        "SELECT count(*) FROM sqlite_master \
         WHERE type IN ('table','index','trigger','view') AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?)
}

/// Create the root identity once, inside one transaction. Returns the root pubkey.
fn ensure_root_identity(
    conn: &mut Connection,
    entropy: Option<RootEntropy>,
) -> Result<String, StoreError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT root_pubkey FROM vault_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(pubkey) = existing {
        return Ok(pubkey);
    }
    let entropy = match entropy {
        Some(entropy) => entropy,
        None => identity::generate_entropy()?,
    };
    let material = identity::derive_root(&entropy)?;
    let created_at = now_ms();
    let tx = conn.transaction()?;
    let already: Option<String> = tx
        .query_row(
            "SELECT root_pubkey FROM vault_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(pubkey) = already {
        return Ok(pubkey);
    }
    tx.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at) \
         VALUES (?1, 'human', 'root_secp256k1', NULL, 'root', ?2)",
        params![material.pubkey_hex, created_at],
    )?;
    tx.execute(
        "INSERT INTO vault_identity(id, mnemonic, seed, root_pubkey, created_at) \
         VALUES (1, ?1, ?2, ?3, ?4)",
        params![
            material.mnemonic,
            material.seed.as_slice(),
            material.pubkey_hex,
            created_at
        ],
    )?;
    tx.commit()?;
    Ok(material.pubkey_hex)
}

/// Common connection setup for file and in-memory vaults.
fn configure(
    conn: &mut Connection,
    key: &Key,
    file_backed: bool,
    entropy: Option<RootEntropy>,
) -> Result<(), StoreError> {
    set_busy_timeout(conn)?;
    unlock(conn, key)?;
    apply_pragmas(conn, file_backed)?;
    schema::ensure_sqlite_vec(conn)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match version {
        SCHEMA_VERSION_V8 => {
            schema::ensure_signature_columns(conn)?;
            schema::verify_schema(conn)?;
        }
        1..=SCHEMA_VERSION_V7 => {
            if version < SCHEMA_VERSION_V7 {
                crate::store::schema::setup_schema(conn)?;
            }
            schema::migrate_v7_to_v8(conn)?;
        }
        0 => {
            if user_objects(conn)? != 0 {
                return Err(StoreError::UnversionedSchema);
            }
            schema::create_v8(conn)?;
        }
        found => {
            return Err(StoreError::SchemaVersion {
                found,
                expected: SCHEMA_VERSION_V8,
            });
        }
    }
    ensure_root_identity(conn, entropy)?;
    schema::verify_schema(conn)?;
    Ok(())
}

impl Vault {
    /// Open (creating if absent) the encrypted v8 database at `path` with the injected key.
    ///
    /// A v7 file is migrated in place, atomically. First open generates the root identity from OS
    /// entropy; nothing is prompted, logged, or written outside the SQLCipher file.
    pub fn open(path: impl AsRef<Path>, key: Key) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(Some(path.as_ref()), key, None, true)
    }

    /// Open an in-memory v8 database with the same key/pragmas/schema (no WAL).
    pub fn open_in_memory(key: Key) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(None, key, None, false)
    }

    /// [`Vault::open`] with injected root entropy. Test-only: it keeps tests off OS randomness.
    #[doc(hidden)]
    pub fn open_with_entropy(
        path: impl AsRef<Path>,
        key: Key,
        entropy: RootEntropy,
    ) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(Some(path.as_ref()), key, Some(entropy), true)
    }

    /// [`Vault::open_in_memory`] with injected root entropy. Test-only.
    #[doc(hidden)]
    pub fn open_in_memory_with_entropy(key: Key, entropy: RootEntropy) -> Result<Self, StoreError> {
        schema::register_sqlite_vec();
        Self::open_inner(None, key, Some(entropy), false)
    }

    fn open_inner(
        path: Option<&Path>,
        key: Key,
        entropy: Option<RootEntropy>,
        file_backed: bool,
    ) -> Result<Self, StoreError> {
        let mut conn = match path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        configure(&mut conn, &key, file_backed, entropy)?;
        let routing_cfg = routing::load_model_routing_in_conn(&conn).unwrap_or_default();
        let embedder = Arc::new(embedding::EmbedderGate::from_routing_or_env(&routing_cfg));
        let readers = match path {
            Some(p) if file_backed => {
                ReaderPool::open_file_backed(p, &key, DEFAULT_READER_POOL_SIZE)?
            }
            _ => ReaderPool::in_memory(),
        };
        Ok(Vault {
            readers,
            writer: Writer::spawn(conn),
            topology_cache: Mutex::new(None),
            embedder,
            active: active::V8ActiveSession::new(),
            prompt_traces: prompt_essay::V8PromptTraceRing::new(),
        })
    }

    /// Execute a read-only SQLite closure on the concurrent WAL [`ReaderPool`] (or on the writer
    /// connection when `:memory:`), with zero writer-queue blocking on file-backed vaults (`WP-U2`).
    pub(crate) fn read_only<T, F>(&self, run: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        self.readers.read(&self.writer, run)
    }

    /// Monotonic committed write epoch (`WP-U2`).
    pub fn graph_epoch(&self) -> u64 {
        self.writer.epoch()
    }

    /// Active semantic query/backfill embedding model name, if configured.
    pub fn embedder_model(&self) -> Option<String> {
        self.embedder.active_model()
    }

    /// Inject a custom/mock [`QueryEmbedder`] (for deterministic tests or local ONNX providers).
    pub fn set_query_embedder(
        &self,
        provider: Option<Arc<dyn QueryEmbedder>>,
        allow_remote_query_embed: bool,
    ) {
        self.embedder
            .set_provider(provider, allow_remote_query_embed);
    }

    /// Resolve the vault's default human `provenance_label` for `stet ingest` so pre-existing
    /// vaults preserve exact RFC 8785 JCS content-addressed IDs across re-ingestion without
    /// hardcoding any personal name in source code.
    ///
    /// Checks `vault_meta['ingest_default_author_label']` first, then the dominant non-empty
    /// `meta_json.provenance_label` already stored on root-authored `turn_user` rows, returning
    /// `None` for brand-new vaults with no prior turns.
    pub fn default_ingest_author_label(&self) -> Result<Option<String>, StoreError> {
        self.read_only(|conn| {
            let meta_val: Option<String> = conn
                .query_row(
                    "SELECT value FROM vault_meta WHERE key = 'ingest_default_author_label'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(raw) = meta_val {
                if let Ok(Value::String(s)) = serde_json::from_str::<Value>(&raw) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return Ok(Some(trimmed.to_owned()));
                    }
                }
            }
            let root_pk: Option<String> = conn
                .query_row(
                    "SELECT root_pubkey FROM vault_identity WHERE id = 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(root_pk) = root_pk else {
                return Ok(None);
            };
            let existing: Option<String> = conn
                .query_row(
                    "SELECT trim(json_extract(meta_json, '$.provenance_label')) AS lbl \
                     FROM nodes \
                     WHERE kind = 'turn_user' AND author_pubkey = ?1 \
                       AND typeof(json_extract(meta_json, '$.provenance_label')) = 'text' \
                       AND length(trim(json_extract(meta_json, '$.provenance_label'))) > 0 \
                     GROUP BY lbl \
                     ORDER BY count(*) DESC, max(created_at) DESC \
                     LIMIT 1",
                    params![root_pk],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(existing.filter(|s| !s.is_empty()))
        })
    }

    /// Drain pooled WAL readers, drain queued writes, stop and join the writer thread, and close.
    pub fn close(mut self) -> Result<(), StoreError> {
        self.readers.close();
        if let Ok(mut guard) = self.topology_cache.lock() {
            *guard = None;
        }
        self.writer.shutdown()
    }

    /// The schema version this build emits and accepts.
    pub const fn expected_schema_version() -> i64 {
        SCHEMA_VERSION_V8
    }

    /// `PRAGMA user_version` on the writer connection.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        self.writer
            .read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?))
    }

    /// The writer connection's locked pragma state (WAL / FULL / foreign_keys / user_version).
    pub fn pragma_state(&self) -> Result<PragmaState, StoreError> {
        self.writer.read(read_pragma_state)
    }

    /// The linked sqlite-vec version.
    pub fn vec_version(&self) -> Result<String, StoreError> {
        self.writer
            .read(|conn| Ok(conn.query_row("SELECT vec_version()", [], |row| row.get(0))?))
    }

    /// The stored v7 → v8 migration report, if this file was migrated.
    pub fn migration_report(&self) -> Result<Option<MigrationReport>, StoreError> {
        self.writer.read(|conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value FROM vault_meta WHERE key = 'migration_report'",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            raw.map(|json| {
                serde_json::from_str(&json)
                    .map_err(|error| StoreError::InvalidStoredValue(error.to_string()))
            })
            .transpose()
        })
    }

    /// Count the rows of every `v7_*` archive table.
    pub fn archive_counts(&self) -> Result<BTreeMap<String, i64>, StoreError> {
        self.writer.read(schema::archive_counts)
    }

    /// Number of `PRAGMA foreign_key_check` violations (0 for a healthy vault).
    pub fn foreign_key_check(&self) -> Result<usize, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare("SELECT count(*) FROM pragma_foreign_key_check")?;
            let n: i64 = stmt.query_row([], |row| row.get(0))?;
            Ok(n.max(0) as usize)
        })
    }

    // ---- identity --------------------------------------------------------------------------

    /// The root actor (`key_origin = root_secp256k1`, `author_role = human`).
    pub fn root_actor(&self) -> Result<Actor, StoreError> {
        self.writer.read(|conn| {
            conn.query_row(
                "SELECT a.pubkey, a.author_role, a.key_origin, a.operator_key, a.display_name, a.created_at \
                 FROM actors a JOIN vault_identity v ON v.root_pubkey = a.pubkey WHERE v.id = 1",
                [],
                row_to_actor,
            )
            .map_err(|_| StoreError::Internal("root identity row is missing its actor".into()))
        })
    }

    /// Explicitly reveal the 24-word recovery phrase. The one exit for the phrase; callers
    /// surface it only in an explicit Settings action.
    pub fn export_recovery_phrase(&self) -> Result<String, StoreError> {
        self.writer.read(|conn| {
            Ok(conn.query_row(
                "SELECT mnemonic FROM vault_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )?)
        })
    }

    /// Mint (or return the already-minted) child actor for `(role, label)` under the root.
    ///
    /// Idempotent per `(operator, role, label)`: the first call takes the smallest unused
    /// derivation index, later calls return that same actor. Only proposing roles
    /// (`bot`, `proxy_sim`, `human_accepted_ai`) may be derived; the root is the only `human`.
    /// Also persists a root-signed `stet.delegation.v1` record in `delegations`.
    pub fn ensure_derived_actor(&self, role: AuthorRole, label: &str) -> Result<Actor, StoreError> {
        let label = label.trim().to_owned();
        if label.is_empty() {
            return Err(StoreError::InvalidInput("label must not be empty".into()));
        }
        if role == AuthorRole::Human {
            return Err(StoreError::InvalidInput(
                "only proposing roles (bot, proxy_sim, human_accepted_ai) may be derived".into(),
            ));
        }
        self.writer
            .write_value(move |tx| ensure_derived_actor_in_tx(tx, role, &label))
    }

    /// The pubkey a child would have at `index`, computed from the stored seed. Pure; mints
    /// nothing.
    pub fn derived_actor_pubkey(
        &self,
        role: AuthorRole,
        label: &str,
        index: u32,
    ) -> Result<String, StoreError> {
        let label = label.trim().to_owned();
        self.writer.read(move |conn| {
            let (operator, seed) = root_seed(conn)?;
            identity::derive_child_pubkey_hex(&seed, &operator, role, &label, index)
        })
    }

    /// The derivation ledger, in creation order.
    pub fn derivation_ledger(&self) -> Result<Vec<DerivationRecord>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT operator_key, author_role, label, deriv_index, child_pubkey, created_at \
                 FROM actor_derivations ORDER BY operator_key, author_role, label, deriv_index",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DerivationRecord {
                    operator_key: row.get(0)?,
                    author_role: AuthorRole::from_stored(&row.get::<_, String>(1)?)
                        .map_err(stored_err)?,
                    label: row.get(2)?,
                    deriv_index: row.get(3)?,
                    child_pubkey: row.get(4)?,
                    created_at: row.get(5)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Sign a 32-byte digest with the root key (BIP-340). The secret is re-derived from the
    /// stored seed inside the read job and never leaves the writer thread.
    pub fn sign_as_root(&self, message32: &[u8; 32]) -> Result<[u8; 64], StoreError> {
        let message32 = *message32;
        self.writer.read(move |conn| {
            let (_, seed) = root_seed(conn)?;
            let secret = identity::root_secret_key(&seed)?;
            Ok(identity::sign_bip340(&secret, &message32))
        })
    }

    // ---- actors ----------------------------------------------------------------------------

    pub fn actor(&self, pubkey: &str) -> Result<Option<Actor>, StoreError> {
        let pubkey = pubkey.to_owned();
        self.writer.read(move |conn| actor_in_tx(conn, &pubkey))
    }

    pub fn list_actors(&self) -> Result<Vec<Actor>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT pubkey, author_role, key_origin, operator_key, display_name, created_at \
                 FROM actors ORDER BY created_at, pubkey",
            )?;
            let rows = stmt.query_map([], row_to_actor)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    // ---- nodes / arrows / projections / witnesses -------------------------------------------

    pub fn node(&self, id: &str) -> Result<Option<Node>, StoreError> {
        let id = id.to_owned();
        self.writer.read(move |conn| {
            Ok(conn
                .query_row(NODE_SELECT, params![id], row_to_node)
                .optional()?)
        })
    }

    pub fn list_nodes(&self) -> Result<Vec<Node>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([], row_to_node)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Scoped graph read for the DSH Essay Palette and `<stet_composition>` bridge.
    ///
    /// Omits bulk imported conversation turns (`turn_user` / `turn_assistant`) and unrelated child
    /// blocks so `field_state({ scope: "palette", active_doc_id })` stays sub-megabyte and fast
    /// even when the vault holds tens of thousands of captured prompts. Preserves every essay root,
    /// `#meme` hub, `live_projections` / `margin_cards` target, child nodes of `active_doc_id`,
    /// and any `vault_only` / `off_the_record` / `shredded` causal+structural links touching kept
    /// nodes, plus all connecting arrows.
    pub fn list_palette_graph(
        &self,
        active_doc_id: Option<&str>,
        extra_node_ids: &[String],
    ) -> Result<(Vec<Node>, Vec<Arrow>), StoreError> {
        let active_id = active_doc_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let extras: Vec<String> = extra_node_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        self.read_only(move |conn| {
            let mut nodes = Vec::new();
            let mut seen_ids = std::collections::HashSet::new();

            {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes \
                     WHERE ( \
                         parent_id IS NULL AND ( \
                           kind = 'motif' \
                           OR COALESCE(json_extract(local_meta_json, '$.essay'), json_extract(meta_json, '$.essay'), 0) = 1 \
                         ) \
                       ) \
                       OR kind = 'meme' \
                       OR id IN (SELECT DISTINCT doc_id FROM live_projections) \
                       OR (?1 IS NOT NULL AND (id = ?1 OR parent_id = ?1)) \
                       OR (?1 IS NULL AND kind IN ('snapshot', 'trace_gloss') AND parent_id IS NOT NULL) \
                       OR ( \
                         kind NOT IN ('turn_user', 'turn_assistant') \
                         AND ( \
                           visibility = 'vault_only' \
                           OR COALESCE(json_extract(local_meta_json, '$.off_the_record'), 0) = 1 \
                           OR COALESCE(json_extract(local_meta_json, '$.shredded'), 0) = 1 \
                         ) \
                       ) \
                     ORDER BY created_at, id"
                ))?;
                let rows = stmt.query_map(params![active_id.as_deref()], row_to_node)?;
                for row in rows {
                    let node = row?;
                    if seen_ids.insert(node.id.clone()) {
                        nodes.push(node);
                    }
                }
            }

            for extra_id in &extras {
                if seen_ids.contains(extra_id) {
                    continue;
                }
                if let Some(node) = conn
                    .query_row(NODE_SELECT, params![extra_id], row_to_node)
                    .optional()?
                {
                    if seen_ids.insert(node.id.clone()) {
                        nodes.push(node);
                    }
                }
            }

            // Preserve fail-closed `vault_only` causal/structural closure for any kept node that
            // inherited `vault_only` from an omitted node (e.g. a `vault_only` parent or causal
            // ancestor), walking ONLY connected causal/structural ancestors rather than dumping
            // unrelated bulk `vault_only` conversation turns.
            let mut closure_queue = std::collections::VecDeque::new();
            let mut closure_visited = std::collections::BTreeSet::new();
            {
                let mut vis_stmt = conn.prepare(
                    "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                )?;
                for node in &nodes {
                    if node.visibility == Visibility::VaultOnly {
                        continue;
                    }
                    let eff: Option<String> = vis_stmt
                        .query_row(params![&node.id], |row| row.get(0))
                        .optional()?;
                    if eff.as_deref() == Some("vault_only") && closure_visited.insert(node.id.clone()) {
                        closure_queue.push_back(node.id.clone());
                    }
                }
            }
            if !closure_queue.is_empty() {
                const MAX_CLOSURE_NODES: usize = 512;
                let mut parent_stmt = conn.prepare("SELECT parent_id FROM nodes WHERE id = ?1")?;
                let mut link_stmt = conn.prepare(
                    "SELECT source_id, target_id FROM arrows \
                     WHERE (source_id = ?1 OR target_id = ?1) \
                       AND role IN ('causal', 'structural')",
                )?;
                let mut node_stmt = conn.prepare(NODE_SELECT)?;
                let mut added_closure = 0usize;
                while let Some(cur) = closure_queue.pop_front() {
                    if added_closure >= MAX_CLOSURE_NODES {
                        break;
                    }
                    let mut neighbors = Vec::new();
                    if let Some(Some(pid)) = parent_stmt
                        .query_row(params![&cur], |r| r.get::<_, Option<String>>(0))
                        .optional()?
                    {
                        neighbors.push(pid);
                    }
                    let rows = link_stmt.query_map(params![&cur], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (s, t) = row?;
                        if s != cur {
                            neighbors.push(s);
                        }
                        if t != cur {
                            neighbors.push(t);
                        }
                    }
                    for nb in neighbors {
                        if !closure_visited.insert(nb.clone()) {
                            continue;
                        }
                        if let Some(node) =
                            node_stmt.query_row(params![&nb], row_to_node).optional()?
                        {
                            let is_root_vo = node.visibility == Visibility::VaultOnly;
                            if seen_ids.insert(node.id.clone()) {
                                nodes.push(node);
                                added_closure += 1;
                                if added_closure >= MAX_CLOSURE_NODES {
                                    break;
                                }
                            }
                            if !is_root_vo {
                                closure_queue.push_back(nb);
                            }
                        }
                    }
                }
            }

            nodes.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

            // Query only arrows incident to kept `seen_ids` (avoiding a full-vault scan of bulk
            // conversation-turn arrows), retaining edges whose both endpoints are in `seen_ids`.
            let mut arrows = Vec::new();
            let mut seen_arrows = std::collections::HashSet::new();
            let kept_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
            for chunk in kept_ids.chunks(200) {
                let placeholders = (0..chunk.len())
                    .map(|idx| format!("?{}", idx + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE source_id IN ({placeholders}) AND target_id IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), row_to_arrow)?;
                for row in rows {
                    let arrow = row?;
                    if seen_arrows.insert(arrow.id.clone()) {
                        arrows.push(arrow);
                    }
                }
                // Also capture cross-chunk edges whose source is in this chunk and target is in
                // `seen_ids` (checked in Rust without scanning the full arrows table).
                if kept_ids.len() > 200 {
                    let sql_src = format!(
                        "SELECT {ARROW_COLUMNS} FROM arrows WHERE source_id IN ({placeholders})"
                    );
                    let mut stmt_src = conn.prepare(&sql_src)?;
                    let rows_src =
                        stmt_src.query_map(rusqlite::params_from_iter(chunk.iter()), row_to_arrow)?;
                    for row in rows_src {
                        let arrow = row?;
                        if seen_ids.contains(&arrow.target_id)
                            && seen_arrows.insert(arrow.id.clone())
                        {
                            arrows.push(arrow);
                        }
                    }
                }
            }
            arrows.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

            Ok((nodes, arrows))
        })
    }

    /// Bounded `ReaderPool` graph read for the DSH Stet Console (`Field & Arrows`, `Genesis Census`,
    /// and `Credo & Wire`).
    ///
    /// Prevents full-vault `field_state({})` dumps from freezing or crashing the WebView when a
    /// vault holds tens of thousands of captured prompts, bursts, blocks, and arrows. Excludes
    /// conversation turns (`turn_user`/`turn_assistant`/`board=dsh`) and `l2_burst` snapshots
    /// unless explicitly requested, prioritizes essays, Census nodes, live drafts, and `proposed`
    /// arrows, and enforces strict node/arrow caps while returning exact hidden/total counts.
    pub fn list_console_graph(
        &self,
        include_dsh_turns: bool,
        include_bursts: bool,
        readable_only: bool,
        node_limit: usize,
        arrow_limit: usize,
    ) -> Result<(Vec<Node>, Vec<Arrow>, ConsoleFieldCounts), StoreError> {
        let node_cap = node_limit.clamp(1, 2000);
        let arrow_cap = arrow_limit.clamp(1, 2000);

        self.read_only(move |conn| {
            const TURN_PRED: &str = "(n.kind IN ('turn_user', 'turn_assistant') \
                OR COALESCE(json_extract(n.local_meta_json, '$.board'), '') = 'dsh' \
                OR COALESCE(json_extract(n.meta_json, '$.board'), '') = 'dsh')";
            const BURST_PRED: &str = "(n.kind = 'snapshot' AND ( \
                COALESCE(json_extract(n.meta_json, '$.snapshot_role'), '') = 'l2_burst' \
                OR json_extract(n.meta_json, '$.burst') IS NOT NULL \
                OR COALESCE(json_extract(n.local_meta_json, '$.board'), '') = 'burst' \
            ))";
            const SECRET_ONLY_MEME_PRED: &str = "(n.kind = 'meme' \
                AND EXISTS ( \
                  SELECT 1 FROM arrows sm_a \
                  JOIN nodes sm_s ON sm_s.id = sm_a.source_id \
                  JOIN node_effective_visibility sm_ev ON sm_ev.node_id = sm_s.id \
                  WHERE sm_a.target_id = n.id \
                    AND sm_a.role = 'associative' AND sm_a.type = 'tagged_with' \
                    AND sm_a.status <> 'pruned' AND sm_a.valid_until IS NULL \
                    AND ( \
                      sm_ev.effective_visibility = 'vault_only' \
                      OR COALESCE(json_extract(sm_s.local_meta_json, '$.off_the_record'), 0) <> 0 \
                      OR COALESCE(json_extract(sm_s.local_meta_json, '$.shredded'), 0) <> 0 \
                      OR COALESCE(json_extract(sm_s.meta_json, '$.off_the_record'), 0) <> 0 \
                      OR COALESCE(json_extract(sm_s.meta_json, '$.shredded'), 0) <> 0 \
                    ) \
                ) \
                AND NOT EXISTS ( \
                  SELECT 1 FROM arrows vm_a \
                  JOIN nodes vm_s ON vm_s.id = vm_a.source_id \
                  JOIN node_effective_visibility vm_ev ON vm_ev.node_id = vm_s.id \
                  WHERE vm_a.target_id = n.id \
                    AND vm_a.role = 'associative' AND vm_a.type = 'tagged_with' \
                    AND vm_a.status <> 'pruned' AND vm_a.valid_until IS NULL \
                    AND vm_ev.effective_visibility <> 'vault_only' \
                    AND COALESCE(json_extract(vm_s.meta_json, '$.ui_state'), '') <> 'pruned' \
                    AND COALESCE(json_extract(vm_s.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                    AND COALESCE(json_extract(vm_s.local_meta_json, '$.off_the_record'), 0) = 0 \
                    AND COALESCE(json_extract(vm_s.local_meta_json, '$.shredded'), 0) = 0 \
                    AND COALESCE(json_extract(vm_s.meta_json, '$.off_the_record'), 0) = 0 \
                    AND COALESCE(json_extract(vm_s.meta_json, '$.shredded'), 0) = 0 \
                    AND NOT EXISTS ( \
                      SELECT 1 FROM arrows vm_pa \
                      WHERE vm_pa.source_id = vm_s.id AND vm_pa.role = 'causal' \
                        AND vm_pa.type = 'replies_to' AND vm_pa.status = 'pruned' \
                        AND (vm_pa.author_pubkey = vm_s.author_pubkey \
                             OR vm_pa.author_pubkey IN (SELECT pubkey FROM actors WHERE author_role = 'human')) \
                    ) \
                ))";
            let readable_join = if readable_only {
                "JOIN node_effective_visibility ev ON ev.node_id = n.id"
            } else {
                ""
            };
            let readable_where = if readable_only {
                format!(
                    "AND ({}) \
                     AND COALESCE(json_extract(n.meta_json, '$.off_the_record'), 0) = 0 \
                     AND COALESCE(json_extract(n.meta_json, '$.shredded'), 0) = 0 \
                     AND NOT {SECRET_ONLY_MEME_PRED}",
                    retrieval::READABLE_PREDICATE
                )
            } else {
                String::new()
            };

            let (dsh_turn_count, burst_count, total_matching_nodes): (usize, usize, usize) = conn
                .query_row(
                    &format!(
                        "SELECT \
                           COALESCE(SUM(CASE WHEN {TURN_PRED} THEN 1 ELSE 0 END), 0), \
                           COALESCE(SUM(CASE WHEN NOT {TURN_PRED} AND {BURST_PRED} THEN 1 ELSE 0 END), 0), \
                           COALESCE(SUM(CASE WHEN (?1 = 1 OR NOT {TURN_PRED}) \
                             AND (?2 = 1 OR NOT {BURST_PRED}) THEN 1 ELSE 0 END), 0) \
                         FROM nodes n {readable_join} \
                         WHERE 1=1 {readable_where}"
                    ),
                    params![i64::from(include_dsh_turns), i64::from(include_bursts)],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?.max(0) as usize,
                            row.get::<_, i64>(1)?.max(0) as usize,
                            row.get::<_, i64>(2)?.max(0) as usize,
                        ))
                    },
                )?;

            let mut nodes: Vec<Node> = Vec::new();
            let mut seen_ids = std::collections::HashSet::<String>::new();

            let is_node_allowed = |node: &Node| -> bool {
                let is_turn = matches!(node.kind, NodeKind::TurnUser | NodeKind::TurnAssistant)
                    || serde_json::from_str::<Value>(&node.local_meta_json)
                        .ok()
                        .and_then(|v| v.get("board").and_then(Value::as_str).map(|s| s == "dsh"))
                        .unwrap_or(false)
                    || serde_json::from_str::<Value>(&node.meta_json)
                        .ok()
                        .and_then(|v| v.get("board").and_then(Value::as_str).map(|s| s == "dsh"))
                        .unwrap_or(false);
                if !include_dsh_turns && is_turn {
                    return false;
                }
                if !include_bursts && node.kind == NodeKind::Snapshot {
                    let meta = serde_json::from_str::<Value>(&node.meta_json).ok();
                    let local = serde_json::from_str::<Value>(&node.local_meta_json).ok();
                    let is_burst = meta
                        .as_ref()
                        .is_some_and(|v| {
                            v.get("snapshot_role").and_then(Value::as_str) == Some("l2_burst")
                                || v.get("burst").is_some_and(|b| !b.is_null() && b != &Value::Bool(false))
                        })
                        || local
                            .as_ref()
                            .is_some_and(|v| v.get("board").and_then(Value::as_str) == Some("burst"));
                    if is_burst {
                        return false;
                    }
                }
                true
            };

            // Priority-ordered bounded node query: live drafts & margin-card targets, Census nodes,
            // essay roots, other non-turn/non-meme roots, direct child blocks, `#meme`s, then
            // recent turns/remaining rows so thousands of turns never crowd out essays, blocks, or
            // `#meme` hubs.
            {
                let margin_card_clause = if util::table_exists(conn, "margin_card_proposals")? {
                    "OR n.id IN (SELECT DISTINCT node_id FROM margin_card_proposals WHERE status = 'proposed')"
                } else {
                    ""
                };
                let mut stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n {readable_join} \
                     WHERE (?1 = 1 OR NOT {TURN_PRED}) \
                       AND (?2 = 1 OR NOT {BURST_PRED}) \
                       {readable_where} \
                     ORDER BY \
                       CASE \
                         WHEN n.id IN (SELECT DISTINCT doc_id FROM live_projections) \
                           {margin_card_clause} THEN 0 \
                         WHEN json_extract(n.local_meta_json, '$.census_code') IS NOT NULL \
                           OR json_extract(n.meta_json, '$.census_code') IS NOT NULL THEN 1 \
                         WHEN n.parent_id IS NULL AND ( \
                           n.kind = 'motif' \
                           OR COALESCE(json_extract(n.local_meta_json, '$.essay'), json_extract(n.meta_json, '$.essay'), 0) = 1 \
                         ) THEN 2 \
                         WHEN n.parent_id IS NULL AND n.kind NOT IN ('meme', 'trace_gloss', 'tool_run', 'turn_user', 'turn_assistant') THEN 3 \
                         WHEN n.parent_id IS NOT NULL AND n.kind = 'block' THEN 4 \
                         WHEN n.kind = 'meme' THEN 5 \
                         WHEN n.kind = 'turn_user' THEN 6 \
                         ELSE 7 \
                       END ASC, \
                       n.created_at DESC, n.id DESC \
                     LIMIT ?3"
                ))?;
                let rows = stmt.query_map(
                    params![
                        i64::from(include_dsh_turns),
                        i64::from(include_bursts),
                        node_cap as i64
                    ],
                    row_to_node,
                )?;
                for row in rows {
                    let node = row?;
                    if seen_ids.insert(node.id.clone()) {
                        nodes.push(node);
                    }
                }
            }

            // When conversation turns are requested, always include a bounded recent thread slice
            // (`turn_user` + their direct `turn_assistant` children) so neither essays/memes nor
            // recent paired thread turns vanish under the cap.
            if include_dsh_turns {
                let recent_turn_cap = node_cap.min(200) as i64;
                let mut turn_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n {readable_join} \
                     WHERE n.kind = 'turn_user' {readable_where} \
                     ORDER BY n.created_at DESC, n.id DESC LIMIT ?1"
                ))?;
                let recent_users: Vec<Node> = turn_stmt
                    .query_map(params![recent_turn_cap], row_to_node)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let mut kept_user_ids: Vec<String> = Vec::new();
                for u in recent_users {
                    kept_user_ids.push(u.id.clone());
                    if seen_ids.insert(u.id.clone()) {
                        nodes.push(u);
                    }
                }
                let mut child_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n {readable_join} \
                     WHERE n.parent_id = ?1 AND n.kind = 'turn_assistant' {readable_where} \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT 4"
                ))?;
                let mut extra_replies = 0usize;
                for uid in &kept_user_ids {
                    if extra_replies >= 256 {
                        break;
                    }
                    let children: Vec<Node> = child_stmt
                        .query_map(params![uid], row_to_node)?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    for child in children {
                        if seen_ids.insert(child.id.clone()) {
                            nodes.push(child);
                            extra_replies += 1;
                            if extra_replies >= 256 {
                                break;
                            }
                        }
                    }
                }
            }

            // Hydrate missing direct parents of kept children (capped) so threads stay attached.
            let mut node_stmt = conn.prepare(&format!(
                "SELECT {NODE_COLUMNS} FROM nodes n {readable_join} WHERE n.id = ?1 {readable_where}"
            ))?;
            let mut parent_queue: Vec<String> = nodes
                .iter()
                .filter_map(|n| n.parent_id.clone())
                .filter(|pid| !seen_ids.contains(pid))
                .collect();
            let mut extra_parents = 0usize;
            while let Some(pid) = parent_queue.pop() {
                if extra_parents >= 128 || seen_ids.contains(&pid) {
                    continue;
                }
                if let Some(parent) = node_stmt.query_row(params![&pid], row_to_node).optional()? {
                    if is_node_allowed(&parent) && seen_ids.insert(parent.id.clone()) {
                        if let Some(gp) = parent.parent_id.clone() {
                            if !seen_ids.contains(&gp) {
                                parent_queue.push(gp);
                            }
                        }
                        nodes.push(parent);
                        extra_parents += 1;
                    }
                }
            }

            // Hydrate endpoints of top pending `proposed` arrows so bot proposals are always curable.
            let mut arrows: Vec<Arrow> = Vec::new();
            let mut seen_arrows = std::collections::HashSet::<String>::new();
            {
                let mut prop_stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE status = 'proposed' AND valid_until IS NULL \
                     ORDER BY created_at DESC, id DESC LIMIT ?1"
                ))?;
                let prop_cap = arrow_cap.min(128) as i64;
                let prop_rows = prop_stmt.query_map(params![prop_cap], row_to_arrow)?;
                let mut extra_endpoints = 0usize;
                for row in prop_rows {
                    let arrow = row?;
                    if readable_only
                        && (!endpoint_is_non_vault_only_in(conn, &arrow.source_id, true)?
                            || !endpoint_is_non_vault_only_in(conn, &arrow.target_id, true)?)
                    {
                        continue;
                    }
                    let mut src_ok = seen_ids.contains(&arrow.source_id);
                    let mut dst_ok = seen_ids.contains(&arrow.target_id);
                    let mut fetched_src: Option<Node> = None;
                    let mut fetched_dst: Option<Node> = None;
                    if !src_ok && extra_endpoints < 128 {
                        if let Some(n) = node_stmt
                            .query_row(params![&arrow.source_id], row_to_node)
                            .optional()?
                        {
                            if is_node_allowed(&n) {
                                src_ok = true;
                                fetched_src = Some(n);
                            }
                        }
                    }
                    if !dst_ok && extra_endpoints < 128 {
                        if let Some(n) = node_stmt
                            .query_row(params![&arrow.target_id], row_to_node)
                            .optional()?
                        {
                            if is_node_allowed(&n) {
                                dst_ok = true;
                                fetched_dst = Some(n);
                            }
                        }
                    }
                    if src_ok && dst_ok {
                        if let Some(n) = fetched_src {
                            if seen_ids.insert(n.id.clone()) {
                                nodes.push(n);
                                extra_endpoints += 1;
                            }
                        }
                        if let Some(n) = fetched_dst {
                            if seen_ids.insert(n.id.clone()) {
                                nodes.push(n);
                                extra_endpoints += 1;
                            }
                        }
                        if seen_arrows.insert(arrow.id.clone()) {
                            arrows.push(arrow);
                        }
                    }
                }
            }

            // Fail-closed ancestry check for `readable_only`: drop any node whose `parent_id` chain
            // or active incoming `contains` container includes a `vault_only`, `off_the_record`,
            // `shredded`, or `pruned` ancestor (even if the ancestor was excluded by caps/filters).
            if readable_only && !nodes.is_empty() {
                fn check_node_and_ancestors_readable(
                    conn: &Connection,
                    id: &str,
                    depth: usize,
                    visiting: &mut std::collections::HashSet<String>,
                    cache: &mut std::collections::HashMap<String, bool>,
                ) -> Result<bool, StoreError> {
                    if let Some(&ok) = cache.get(id) {
                        return Ok(ok);
                    }
                    if depth > 32 || !visiting.insert(id.to_owned()) {
                        return Ok(false);
                    }
                    let row: Option<(Option<String>, bool)> = conn
                        .query_row(
                            &format!(
                                "SELECT n.parent_id, \
                                        CASE WHEN ({}) \
                                          AND COALESCE(json_extract(n.meta_json, '$.off_the_record'), 0) = 0 \
                                          AND COALESCE(json_extract(n.meta_json, '$.shredded'), 0) = 0 \
                                        THEN 1 ELSE 0 END \
                                 FROM nodes n \
                                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                                 WHERE n.id = ?1",
                                retrieval::READABLE_PREDICATE
                            ),
                            params![id],
                            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
                        )
                        .optional()?;
                    let mut ok = match row {
                        Some((parent_id, self_ok)) => {
                            if !self_ok {
                                false
                            } else if let Some(pid) = parent_id {
                                check_node_and_ancestors_readable(
                                    conn,
                                    &pid,
                                    depth + 1,
                                    visiting,
                                    cache,
                                )?
                            } else {
                                true
                            }
                        }
                        None => false,
                    };
                    if ok {
                        let mut c_stmt = conn.prepare(
                            "SELECT source_id FROM arrows \
                             WHERE target_id = ?1 AND type = 'contains' AND status <> 'pruned'",
                        )?;
                        let containers: Vec<String> = c_stmt
                            .query_map(params![id], |r| r.get(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        for cid in containers {
                            if !check_node_and_ancestors_readable(
                                conn,
                                &cid,
                                depth + 1,
                                visiting,
                                cache,
                            )? {
                                ok = false;
                                break;
                            }
                        }
                    }
                    visiting.remove(id);
                    cache.insert(id.to_owned(), ok);
                    Ok(ok)
                }

                let mut cache = std::collections::HashMap::<String, bool>::new();
                let mut visiting = std::collections::HashSet::<String>::new();
                let mut filtered_nodes = Vec::with_capacity(nodes.len());
                for node in nodes {
                    if check_node_and_ancestors_readable(
                        conn,
                        &node.id,
                        0,
                        &mut visiting,
                        &mut cache,
                    )? {
                        filtered_nodes.push(node);
                    } else {
                        seen_ids.remove(&node.id);
                    }
                }
                nodes = filtered_nodes;
                arrows.retain(|a| {
                    seen_ids.contains(&a.source_id) && seen_ids.contains(&a.target_id)
                });
                seen_arrows = arrows.iter().map(|a| a.id.clone()).collect();
            }

            // Fetch arrows connecting kept nodes using `idx_arrows_source` in 200-ID chunks.
            let kept_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
            let arrow_status_clause = if readable_only {
                " AND status <> 'pruned'"
            } else {
                ""
            };
            for chunk in kept_ids.chunks(200) {
                let placeholders = (0..chunk.len())
                    .map(|idx| format!("?{}", idx + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql_src = format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows WHERE source_id IN ({placeholders}){arrow_status_clause}"
                );
                let mut stmt_src = conn.prepare(&sql_src)?;
                let rows_src =
                    stmt_src.query_map(rusqlite::params_from_iter(chunk.iter()), row_to_arrow)?;
                for row in rows_src {
                    let arrow = row?;
                    if seen_ids.contains(&arrow.target_id)
                        && seen_arrows.insert(arrow.id.clone())
                    {
                        arrows.push(arrow);
                    }
                }
            }

            let total_matching_arrows = arrows.len();
            // Keep proposed arrows first, then newest arrows, before applying `arrow_cap`.
            arrows.sort_by(|a, b| {
                let a_prop = a.status == model::ArrowStatus::Proposed;
                let b_prop = b.status == model::ArrowStatus::Proposed;
                b_prop
                    .cmp(&a_prop)
                    .then_with(|| b.created_at.cmp(&a.created_at))
                    .then_with(|| b.id.cmp(&a.id))
            });
            let truncated_arrows = total_matching_arrows > arrow_cap;
            if truncated_arrows {
                arrows.truncate(arrow_cap);
            }
            arrows.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
            nodes.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

            let counts = ConsoleFieldCounts {
                dsh_turn_count,
                burst_count,
                total_matching_nodes,
                total_matching_arrows,
                truncated_nodes: total_matching_nodes > nodes.len(),
                truncated_arrows,
            };

            Ok((nodes, arrows, counts))
        })
    }

    /// Bounded `ReaderPool` summary of top non-pruned, non-`vault_only`-exclusive `#meme` hubs
    /// ordered by visible incoming `tagged_with` degree (`T9`/`R9`).
    pub fn list_top_memes(&self, limit: usize) -> Result<Vec<Value>, StoreError> {
        let cap = limit.clamp(1, 200) as i64;
        self.read_only(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.content, \
                   COALESCE(SUM(CASE \
                     WHEN a.id IS NOT NULL AND s.id IS NOT NULL \
                      AND sev.effective_visibility <> 'vault_only' \
                      AND COALESCE(json_extract(s.meta_json, '$.ui_state'), '') <> 'pruned' \
                      AND COALESCE(json_extract(s.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                      AND COALESCE(json_extract(s.local_meta_json, '$.off_the_record'), 0) = 0 \
                      AND COALESCE(json_extract(s.local_meta_json, '$.shredded'), 0) = 0 \
                     THEN 1 ELSE 0 END), 0) AS vis_cnt, \
                   COALESCE(SUM(CASE \
                     WHEN a.id IS NOT NULL AND s.id IS NOT NULL \
                      AND sev.effective_visibility <> 'vault_only' \
                      AND COALESCE(json_extract(s.meta_json, '$.ui_state'), '') <> 'pruned' \
                      AND COALESCE(json_extract(s.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                      AND COALESCE(json_extract(s.local_meta_json, '$.off_the_record'), 0) = 0 \
                      AND COALESCE(json_extract(s.local_meta_json, '$.shredded'), 0) = 0 \
                      AND a.status = 'canon' \
                     THEN 1 ELSE 0 END), 0) AS canon_cnt, \
                   COALESCE(SUM(CASE \
                     WHEN a.id IS NOT NULL AND s.id IS NOT NULL \
                      AND (sev.effective_visibility = 'vault_only' \
                           OR COALESCE(json_extract(s.local_meta_json, '$.off_the_record'), 0) <> 0) \
                     THEN 1 ELSE 0 END), 0) AS priv_cnt \
                 FROM nodes m \
                 JOIN node_effective_visibility mev ON mev.node_id = m.id \
                 LEFT JOIN arrows a \
                   ON a.target_id = m.id \
                  AND a.role = 'associative' AND a.type = 'tagged_with' \
                  AND a.status <> 'pruned' AND a.valid_until IS NULL \
                 LEFT JOIN nodes s ON s.id = a.source_id \
                 LEFT JOIN node_effective_visibility sev ON sev.node_id = a.source_id \
                 WHERE m.kind = 'meme' \
                   AND mev.effective_visibility <> 'vault_only' \
                   AND COALESCE(json_extract(m.meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(m.local_meta_json, '$.ui_state'), '') <> 'pruned' \
                   AND COALESCE(json_extract(m.local_meta_json, '$.off_the_record'), 0) = 0 \
                   AND COALESCE(json_extract(m.local_meta_json, '$.shredded'), 0) = 0 \
                 GROUP BY m.id, m.content \
                 HAVING NOT (priv_cnt > 0 AND vis_cnt = 0) \
                 ORDER BY vis_cnt DESC, LOWER(m.content) ASC, m.id ASC \
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![cap], |r| {
                Ok(json!({
                    "meme_id": r.get::<_, String>(0)?,
                    "label": r.get::<_, String>(1)?,
                    "count": r.get::<_, i64>(2)?,
                    "canon_count": r.get::<_, i64>(3)?,
                }))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Bounded `ReaderPool` lookup of specific node IDs (plus optional direct child blocks/bursts,
    /// incident non-pruned readable arrows, live projections, and `node_effective_visibility` map)
    /// so the DSH ontology host never dumps the full vault via `field_state` (`T9`/`R9`).
    ///
    /// Fail-closed privacy: never expands children or arrows of `vault_only`/`off_the_record`
    /// nodes, never hydrates `vault_only`/`off_the_record` neighbors, enforces global caps, and
    /// retains only arrows whose both endpoints were hydrated cleanly.
    pub fn get_nodes_by_ids(
        &self,
        ids: &[String],
        include_children: bool,
        include_arrows: bool,
        include_live_projections: bool,
    ) -> Result<Value, StoreError> {
        const MAX_HYDRATED_NODES: usize = 512;
        const MAX_HYDRATED_ARROWS: usize = 512;
        const MAX_LIVE_PROJECTIONS: usize = 256;

        let requested: Vec<String> = ids
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .take(256)
            .collect();
        self.read_only(move |conn| {
            let mut nodes: Vec<Node> = Vec::new();
            let mut seen_ids = std::collections::HashSet::<String>::new();
            let mut expandable_seeds: Vec<String> = Vec::new();
            let mut readable_requested: Vec<String> = Vec::new();
            let mut vis_by_id = serde_json::Map::new();

            let mut node_stmt = conn.prepare(NODE_SELECT)?;
            let mut vis_stmt = conn.prepare(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            )?;

            let is_node_readable = |node: &Node, eff: &str| -> bool {
                eff != "vault_only"
                    && !privacy::is_off_the_record_local_meta(&node.local_meta_json)
                    && !privacy::is_shredded_local_meta(&node.local_meta_json)
            };

            for id in &requested {
                if !seen_ids.insert(id.clone()) {
                    continue;
                }
                if let Some(node) = node_stmt.query_row(params![id], row_to_node).optional()? {
                    let eff = vis_stmt
                        .query_row(params![&node.id], |r| r.get::<_, String>(0))
                        .optional()?
                        .unwrap_or_else(|| node.visibility.as_str().to_owned());
                    let readable = is_node_readable(&node, &eff);
                    vis_by_id.insert(node.id.clone(), Value::String(eff));
                    if readable {
                        readable_requested.push(node.id.clone());
                        expandable_seeds.push(node.id.clone());
                    }
                    nodes.push(node);
                }
            }

            if include_children && !readable_requested.is_empty() {
                // Separate per-kind caps (`block` vs non-`block`) so >64 `l2_burst` `snapshot`
                // children never evict settled `kind = 'block'` children of an essay.
                let mut block_child_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.parent_id = ?1 AND n.kind = 'block' \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at DESC, n.id DESC LIMIT 64"
                ))?;
                let mut other_child_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.parent_id = ?1 AND n.kind <> 'block' \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at DESC, n.id DESC LIMIT 64"
                ))?;
                'children: for pid in &readable_requested {
                    for stmt in [&mut block_child_stmt, &mut other_child_stmt] {
                        let rows = stmt.query_map(params![pid], row_to_node)?;
                        for row in rows {
                            if nodes.len() >= MAX_HYDRATED_NODES {
                                break 'children;
                            }
                            let child = row?;
                            if seen_ids.insert(child.id.clone()) {
                                let eff = vis_stmt
                                    .query_row(params![&child.id], |r| r.get::<_, String>(0))
                                    .optional()?
                                    .unwrap_or_else(|| child.visibility.as_str().to_owned());
                                if is_node_readable(&child, &eff) {
                                    vis_by_id.insert(child.id.clone(), Value::String(eff));
                                    expandable_seeds.push(child.id.clone());
                                    nodes.push(child);
                                }
                            }
                        }
                    }
                }
            }

            let mut arrows: Vec<Arrow> = Vec::new();
            if include_arrows && !expandable_seeds.is_empty() {
                let mut seen_arrows = std::collections::HashSet::<String>::new();
                let mut extra_neighbor_ids = std::collections::BTreeSet::<String>::new();
                let mut arr_stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE (source_id = ?1 OR target_id = ?1) \
                       AND status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY created_at DESC, id DESC LIMIT 128"
                ))?;
                'arrows: for sid in &expandable_seeds {
                    let rows = arr_stmt.query_map(params![sid], row_to_arrow)?;
                    for row in rows {
                        if arrows.len() >= MAX_HYDRATED_ARROWS {
                            break 'arrows;
                        }
                        let arrow = row?;
                        if !seen_arrows.insert(arrow.id.clone()) {
                            continue;
                        }
                        // Fail-closed: never emit arrows touching `vault_only` or `off_the_record`
                        // endpoints, and never hydrate private neighbors.
                        if !endpoint_is_non_vault_only_in(conn, &arrow.source_id, false)?
                            || !endpoint_is_non_vault_only_in(conn, &arrow.target_id, false)?
                        {
                            continue;
                        }
                        if !seen_ids.contains(&arrow.source_id) {
                            extra_neighbor_ids.insert(arrow.source_id.clone());
                        }
                        if !seen_ids.contains(&arrow.target_id) {
                            extra_neighbor_ids.insert(arrow.target_id.clone());
                        }
                        arrows.push(arrow);
                    }
                }
                // Hydrate deduplicated readable neighbor nodes up to `MAX_HYDRATED_NODES` so
                // callers have deterministic endpoint metadata & `effective_visibility_by_id`.
                for nid in extra_neighbor_ids {
                    if nodes.len() >= MAX_HYDRATED_NODES {
                        break;
                    }
                    if !seen_ids.insert(nid.clone()) {
                        continue;
                    }
                    if let Some(node) =
                        node_stmt.query_row(params![&nid], row_to_node).optional()?
                    {
                        let eff = vis_stmt
                            .query_row(params![&node.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .unwrap_or_else(|| node.visibility.as_str().to_owned());
                        if is_node_readable(&node, &eff) {
                            vis_by_id.insert(node.id.clone(), Value::String(eff));
                            nodes.push(node);
                        }
                    }
                }
                // Retain only arrows whose node endpoints are hydrated in `vis_by_id` (or are
                // higher-order arrow IDs already validated as non-`vault_only`).
                arrows.retain(|a| {
                    (vis_by_id.contains_key(&a.source_id) || seen_arrows.contains(&a.source_id))
                        && (vis_by_id.contains_key(&a.target_id)
                            || seen_arrows.contains(&a.target_id))
                });
            }

            let mut live_projections: Vec<LiveProjection> = Vec::new();
            if include_live_projections && !readable_requested.is_empty() {
                let mut lp_stmt = conn.prepare(
                    "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                     FROM live_projections WHERE doc_id = ?1 ORDER BY ordinal, block_id LIMIT 256",
                )?;
                'lp: for did in &readable_requested {
                    let rows = lp_stmt.query_map(params![did], |r| {
                        Ok(LiveProjection {
                            doc_id: r.get(0)?,
                            block_id: r.get(1)?,
                            ordinal: r.get(2)?,
                            kind: ProjectionKind::from_stored(&r.get::<_, String>(3)?)
                                .map_err(stored_err)?,
                            content: r.get(4)?,
                            head_hash: r.get(5)?,
                            updated_at: r.get(6)?,
                        })
                    })?;
                    for row in rows {
                        if live_projections.len() >= MAX_LIVE_PROJECTIONS {
                            break 'lp;
                        }
                        live_projections.push(row?);
                    }
                }
            }

            Ok(json!({
                "nodes": nodes,
                "arrows": arrows,
                "effective_visibility_by_id": Value::Object(vis_by_id),
                "live_projections": live_projections,
            }))
        })
    }

    /// Strictly fail-closed `ReaderPool` hydration of up to 50 readable node IDs for MCP
    /// (`get_nodes` / `get_readable_nodes_by_ids`).
    ///
    /// Unlike [`Vault::get_nodes_by_ids`] (which allows the owner-local DSH UI to inspect directly
    /// requested `vault_only` IDs without expanding children/arrows), this method NEVER returns
    /// `vault_only`, `off_the_record`, `shredded`, or pruned nodes — even when requested directly
    /// by ID — silently omitting them identically to unknown IDs.
    pub fn get_readable_nodes_by_ids(
        &self,
        ids: &[String],
        include_arrows: bool,
    ) -> Result<Value, StoreError> {
        const MAX_MCP_IDS: usize = 50;
        const MAX_HYDRATED_NODES: usize = 512;
        const MAX_HYDRATED_ARROWS: usize = 512;

        if ids.is_empty() || ids.len() > MAX_MCP_IDS {
            return Err(StoreError::InvalidInput(format!(
                "ids must contain between 1 and {MAX_MCP_IDS} entries"
            )));
        }
        let mut requested = Vec::with_capacity(ids.len());
        let mut seen_req = std::collections::HashSet::<String>::new();
        for raw in ids {
            let clean = raw.trim();
            if clean.is_empty() {
                return Err(StoreError::InvalidInput(
                    "ids entries must be non-empty strings".into(),
                ));
            }
            if seen_req.insert(clean.to_owned()) {
                requested.push(clean.to_owned());
            }
        }

        self.read_only(move |conn| {
            let mut nodes: Vec<Node> = Vec::new();
            let mut seen_ids = std::collections::HashSet::<String>::new();
            let mut readable_seeds: Vec<String> = Vec::new();
            let mut vis_by_id = serde_json::Map::new();

            let mut readable_stmt = conn.prepare(&format!(
                "SELECT {NODE_COLUMNS}, ev.effective_visibility \
                 FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE n.id = ?1 \
                   AND {} \
                   AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                   AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0",
                retrieval::READABLE_PREDICATE
            ))?;

            let row_to_node_and_vis =
                |row: &rusqlite::Row<'_>| -> rusqlite::Result<(Node, String)> {
                    let node = row_to_node(row)?;
                    let eff: String = row.get(14)?;
                    Ok((node, eff))
                };

            for id in &requested {
                if !seen_ids.insert(id.clone()) {
                    continue;
                }
                if let Some((node, eff)) = readable_stmt
                    .query_row(params![id], row_to_node_and_vis)
                    .optional()?
                {
                    if eff != "vault_only"
                        && !privacy::is_off_the_record_local_meta(&node.local_meta_json)
                        && !privacy::is_shredded_local_meta(&node.local_meta_json)
                    {
                        vis_by_id.insert(node.id.clone(), Value::String(eff));
                        readable_seeds.push(node.id.clone());
                        nodes.push(node);
                    }
                }
            }

            let mut arrows: Vec<Arrow> = Vec::new();
            if include_arrows && !readable_seeds.is_empty() {
                let mut seen_arrows = std::collections::HashSet::<String>::new();
                let mut extra_neighbor_ids = std::collections::BTreeSet::<String>::new();
                let mut arr_stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE (source_id = ?1 OR target_id = ?1) \
                       AND status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY created_at DESC, id DESC LIMIT 128"
                ))?;
                'arrows: for sid in &readable_seeds {
                    let rows = arr_stmt.query_map(params![sid], row_to_arrow)?;
                    for row in rows {
                        if arrows.len() >= MAX_HYDRATED_ARROWS {
                            break 'arrows;
                        }
                        let arrow = row?;
                        if !seen_arrows.insert(arrow.id.clone()) {
                            continue;
                        }
                        if !endpoint_is_non_vault_only_in(conn, &arrow.source_id, true)?
                            || !endpoint_is_non_vault_only_in(conn, &arrow.target_id, true)?
                        {
                            continue;
                        }
                        if !seen_ids.contains(&arrow.source_id) {
                            extra_neighbor_ids.insert(arrow.source_id.clone());
                        }
                        if !seen_ids.contains(&arrow.target_id) {
                            extra_neighbor_ids.insert(arrow.target_id.clone());
                        }
                        arrows.push(arrow);
                    }
                }
                for nid in extra_neighbor_ids {
                    if nodes.len() >= MAX_HYDRATED_NODES {
                        break;
                    }
                    if !seen_ids.insert(nid.clone()) {
                        continue;
                    }
                    if let Some((node, eff)) = readable_stmt
                        .query_row(params![&nid], row_to_node_and_vis)
                        .optional()?
                    {
                        if eff != "vault_only"
                            && !privacy::is_off_the_record_local_meta(&node.local_meta_json)
                            && !privacy::is_shredded_local_meta(&node.local_meta_json)
                        {
                            vis_by_id.insert(node.id.clone(), Value::String(eff));
                            nodes.push(node);
                        }
                    }
                }
                arrows.retain(|a| {
                    (vis_by_id.contains_key(&a.source_id) || seen_arrows.contains(&a.source_id))
                        && (vis_by_id.contains_key(&a.target_id)
                            || seen_arrows.contains(&a.target_id))
                });
            }

            Ok(json!({
                "nodes": nodes,
                "arrows": arrows,
                "effective_visibility_by_id": Value::Object(vis_by_id),
            }))
        })
    }

    /// Bounded `ReaderPool` summary of composition/essay roots (`T9`/`R9`).
    pub fn list_compositions_summary(&self, limit: usize) -> Result<Vec<Value>, StoreError> {
        let cap = limit.clamp(1, 256) as i64;
        self.read_only(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT n.id, n.kind, n.content, n.visibility, ev.effective_visibility, \
                        n.created_at, n.meta_json, n.local_meta_json, \
                        (SELECT COUNT(*) FROM live_projections lp WHERE lp.doc_id = n.id) AS lp_count \
                 FROM nodes n \
                 JOIN node_effective_visibility ev ON ev.node_id = n.id \
                 WHERE ( \
                   n.parent_id IS NULL AND ( \
                     n.kind = 'motif' \
                     OR COALESCE(json_extract(n.local_meta_json, '$.essay'), json_extract(n.meta_json, '$.essay'), 0) = 1 \
                   ) \
                 ) OR EXISTS (SELECT 1 FROM live_projections lp2 WHERE lp2.doc_id = n.id) \
                 ORDER BY n.created_at DESC, n.id DESC \
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![cap], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "kind": r.get::<_, String>(1)?,
                    "content": r.get::<_, String>(2)?,
                    "visibility": r.get::<_, String>(3)?,
                    "effective_visibility": r.get::<_, String>(4)?,
                    "created_at": r.get::<_, i64>(5)?,
                    "meta_json": r.get::<_, String>(6)?,
                    "local_meta_json": r.get::<_, String>(7)?,
                    "live_projection_count": r.get::<_, i64>(8)?,
                }))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Bounded `ReaderPool` lookup of readable DSH turns for one `session_id` together with their
    /// attached readable `#meme` tags (`T9`/`R9`). Fail-closed: excludes `vault_only`,
    /// `off_the_record`, `shredded`, and pruned turns/memes and returns `effective_visibility_by_id`.
    pub fn get_session_turns(&self, session_id: &str, limit: usize) -> Result<Value, StoreError> {
        let sid = session_id.trim().to_owned();
        if sid.is_empty() {
            return Err(StoreError::InvalidInput(
                "session_id must not be empty".into(),
            ));
        }
        let cap = limit.clamp(1, 500) as i64;
        self.read_only(move |conn| {
            let mut nodes = Vec::<Node>::new();
            let mut seen_ids = std::collections::HashSet::<String>::new();
            let mut turn_ids = Vec::<String>::new();
            let mut vis_by_id = serde_json::Map::new();
            let mut vis_stmt = conn.prepare(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            )?;
            {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'turn_user' \
                       AND (json_extract(n.meta_json, '$.dsh.session_id') = ?1 \
                            OR json_extract(n.meta_json, '$.session_id') = ?1) \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT ?2",
                    retrieval::READABLE_PREDICATE
                ))?;
                let rows = stmt.query_map(params![&sid, cap], row_to_node)?;
                for row in rows {
                    let n = row?;
                    if seen_ids.insert(n.id.clone()) {
                        let eff = vis_stmt
                            .query_row(params![&n.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .unwrap_or_else(|| n.visibility.as_str().to_owned());
                        vis_by_id.insert(n.id.clone(), Value::String(eff));
                        turn_ids.push(n.id.clone());
                        nodes.push(n);
                    }
                }
            }
            let prompt_ids = turn_ids.clone();
            {
                let mut asst_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'turn_assistant' \
                       AND (json_extract(n.meta_json, '$.dsh.session_id') = ?1 \
                            OR json_extract(n.meta_json, '$.session_id') = ?1) \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT ?2",
                    retrieval::READABLE_PREDICATE
                ))?;
                let rows = asst_stmt.query_map(params![&sid, cap], row_to_node)?;
                for row in rows {
                    let n = row?;
                    if seen_ids.insert(n.id.clone()) {
                        let eff = vis_stmt
                            .query_row(params![&n.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .unwrap_or_else(|| n.visibility.as_str().to_owned());
                        vis_by_id.insert(n.id.clone(), Value::String(eff));
                        turn_ids.push(n.id.clone());
                        nodes.push(n);
                    }
                }
            }
            if !prompt_ids.is_empty() {
                let mut reply_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'turn_assistant' AND n.parent_id = ?1 \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT 16",
                    retrieval::READABLE_PREDICATE
                ))?;
                for pid in &prompt_ids {
                    let rows = reply_stmt.query_map(params![pid], row_to_node)?;
                    for row in rows {
                        let n = row?;
                        if seen_ids.insert(n.id.clone()) {
                            let eff = vis_stmt
                                .query_row(params![&n.id], |r| r.get::<_, String>(0))
                                .optional()?
                                .unwrap_or_else(|| n.visibility.as_str().to_owned());
                            vis_by_id.insert(n.id.clone(), Value::String(eff));
                            turn_ids.push(n.id.clone());
                            nodes.push(n);
                        }
                    }
                }
            }
            nodes.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            let mut arrows = Vec::<Arrow>::new();
            let mut seen_arrow_ids = std::collections::BTreeSet::<String>::new();
            let mut meme_ids = std::collections::BTreeSet::<String>::new();
            if !turn_ids.is_empty() {
                let mut arr_stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE source_id = ?1 \
                       AND ( \
                         (role = 'associative' AND type IN ('tagged_with', 'stet:refines')) \
                         OR (role = 'causal' AND type = 'replies_to') \
                         OR (role = 'preference' AND type IN ('prefers', 'rejects')) \
                       ) \
                       AND status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY created_at DESC, id DESC LIMIT 64"
                ))?;
                for tid in &turn_ids {
                    let rows = arr_stmt.query_map(params![tid], row_to_arrow)?;
                    for row in rows {
                        let a = row?;
                        if !seen_arrow_ids.insert(a.id.clone()) {
                            continue;
                        }
                        if !endpoint_is_non_vault_only_in(conn, &a.target_id, true)? {
                            continue;
                        }
                        if a.role == ArrowRole::Associative && a.arrow_type == ArrowType::TaggedWith
                        {
                            if !seen_ids.contains(&a.target_id) {
                                meme_ids.insert(a.target_id.clone());
                            }
                            arrows.push(a);
                        } else if seen_ids.contains(&a.target_id) {
                            arrows.push(a);
                        }
                    }
                }
                let mut readable_meme_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1 \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0",
                    retrieval::READABLE_PREDICATE
                ))?;
                for mid in meme_ids {
                    if !seen_ids.insert(mid.clone()) {
                        continue;
                    }
                    if let Some(m) = readable_meme_stmt
                        .query_row(params![&mid], row_to_node)
                        .optional()?
                    {
                        let eff = vis_stmt
                            .query_row(params![&m.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .unwrap_or_else(|| m.visibility.as_str().to_owned());
                        vis_by_id.insert(m.id.clone(), Value::String(eff));
                        nodes.push(m);
                    }
                }
                arrows.retain(|a| vis_by_id.contains_key(&a.target_id));
            }
            Ok(json!({
                "session_id": sid,
                "nodes": nodes,
                "arrows": arrows,
                "effective_visibility_by_id": Value::Object(vis_by_id),
            }))
        })
    }

    /// Filtered, fail-closed `ReaderPool` lookup of readable turns for one `session_id`,
    /// supporting optional `around_node_id`, `window`, `dedup`, `compact`, and
    /// `include_assistant` (default `true`). Strictly excludes `vault_only`, `off_the_record`,
    /// `shredded`, and pruned turns/memes.
    pub fn get_session_turns_filtered(
        &self,
        request: SessionTurnsRequest,
    ) -> Result<Value, StoreError> {
        let sid = request.session_id.trim().to_owned();
        if sid.is_empty() {
            return Err(StoreError::InvalidInput(
                "session_id must not be empty".into(),
            ));
        }
        let around_node_id = match request.around_node_id {
            Some(raw) => {
                let clean = raw.trim().to_owned();
                if clean.is_empty() {
                    return Err(StoreError::InvalidInput(
                        "around_node_id must not be empty".into(),
                    ));
                }
                Some(clean)
            }
            None => None,
        };
        let window = request.window.unwrap_or(5);
        if !(1..=50).contains(&window) {
            return Err(StoreError::InvalidInput("window must be in 1..=50".into()));
        }
        let cap = request.limit.unwrap_or(200);
        if !(1..=500).contains(&cap) {
            return Err(StoreError::InvalidInput("limit must be in 1..=500".into()));
        }
        let dedup = request.dedup.unwrap_or(false);
        let compact = request.compact.unwrap_or(false);
        let include_assistant = request.include_assistant.unwrap_or(true);
        let fetch_cap: i64 = if around_node_id.is_some() || dedup {
            2000
        } else {
            (cap as i64).max(500)
        };

        self.read_only(move |conn| {
            let mut turns = Vec::<Node>::new();
            let mut seen_ids = std::collections::HashSet::<String>::new();
            let mut prompt_ids = Vec::<String>::new();

            {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.kind = 'turn_user' \
                       AND (json_extract(n.meta_json, '$.dsh.session_id') = ?1 \
                            OR json_extract(n.meta_json, '$.session_id') = ?1) \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                     ORDER BY n.created_at ASC, n.id ASC LIMIT ?2",
                    retrieval::READABLE_PREDICATE
                ))?;
                let rows = stmt.query_map(params![&sid, fetch_cap], row_to_node)?;
                for row in rows {
                    let n = row?;
                    if seen_ids.insert(n.id.clone()) {
                        prompt_ids.push(n.id.clone());
                        turns.push(n);
                    }
                }
            }

            if include_assistant {
                // 1) Readable `turn_assistant` turns directly tagged with this `session_id`
                //    (e.g., `stet ingest` or `import_dsh_turn`).
                {
                    let mut asst_stmt = conn.prepare(&format!(
                        "SELECT {NODE_COLUMNS} FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE n.kind = 'turn_assistant' \
                           AND (json_extract(n.meta_json, '$.dsh.session_id') = ?1 \
                                OR json_extract(n.meta_json, '$.session_id') = ?1) \
                           AND ev.effective_visibility <> 'vault_only' \
                           AND {} \
                           AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                         ORDER BY n.created_at ASC, n.id ASC LIMIT ?2",
                        retrieval::READABLE_PREDICATE
                    ))?;
                    let rows = asst_stmt.query_map(params![&sid, fetch_cap], row_to_node)?;
                    for row in rows {
                        let n = row?;
                        if let Some(ref pid) = n.parent_id {
                            if !endpoint_is_non_vault_only_in(conn, pid, true)? {
                                continue;
                            }
                        }
                        if seen_ids.insert(n.id.clone()) {
                            turns.push(n);
                        }
                    }
                }
                // 2) Readable `turn_assistant` replies linked via `parent_id` to readable `turn_user` turns.
                if !prompt_ids.is_empty() {
                    let mut reply_stmt = conn.prepare(&format!(
                        "SELECT {NODE_COLUMNS} FROM nodes n \
                         JOIN node_effective_visibility ev ON ev.node_id = n.id \
                         WHERE n.kind = 'turn_assistant' AND n.parent_id = ?1 \
                           AND ev.effective_visibility <> 'vault_only' \
                           AND {} \
                           AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                           AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0 \
                         ORDER BY n.created_at ASC, n.id ASC LIMIT 16",
                        retrieval::READABLE_PREDICATE
                    ))?;
                    for pid in &prompt_ids {
                        let rows = reply_stmt.query_map(params![pid], row_to_node)?;
                        for row in rows {
                            let n = row?;
                            if seen_ids.insert(n.id.clone()) {
                                turns.push(n);
                            }
                        }
                    }
                }
            }

            turns.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));

            if dedup && turns.len() > 1 {
                let mut deduped: Vec<Node> = Vec::with_capacity(turns.len());
                let mut pos_by_key: BTreeMap<(String, String), usize> = BTreeMap::new();
                let mut asst_pos_by_ts: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
                let asst_richer = |cand: &Node, exist: &Node| -> bool {
                    let cand_len = cand.content.chars().count();
                    let exist_len = exist.content.chars().count();
                    let cand_model = posture::extract_node_model(cand).is_some();
                    let exist_model = posture::extract_node_model(exist).is_some();
                    (cand_len, cand_model) > (exist_len, exist_model)
                };
                for node in turns {
                    let norm_content = retrieval::normalize_dedup_content(&node.content);
                    let key = (node.kind.as_str().to_owned(), norm_content.clone());
                    if let Some(&existing_idx) = pos_by_key.get(&key) {
                        let within_window = node
                            .created_at
                            .abs_diff(deduped[existing_idx].created_at)
                            <= retrieval::SESSION_TURN_DEDUP_WINDOW_MS;
                        // Also collapse consecutive identical `turn_user` hook-wakeup duplicates
                        // when no intervening `turn_assistant` or different `turn_user` occurred.
                        let consecutive_user_wakeup = node.kind == NodeKind::TurnUser
                            && existing_idx + 1 == deduped.len();
                        if within_window || consecutive_user_wakeup {
                            let cand_anchor = around_node_id.as_deref() == Some(node.id.as_str());
                            let exist_anchor = around_node_id.as_deref()
                                == Some(deduped[existing_idx].id.as_str());
                            let prefer_cand = cand_anchor
                                || if node.kind == NodeKind::TurnAssistant {
                                    asst_richer(&node, &deduped[existing_idx])
                                } else {
                                    retrieval::node_has_richer_turn_index(
                                        &node,
                                        &deduped[existing_idx],
                                    )
                                };
                            if !exist_anchor && prefer_cand {
                                deduped[existing_idx] = node;
                            }
                            continue;
                        }
                    }
                    // Also collapse same-timestamp duplicate `turn_assistant` copies (e.g., pre/post
                    // model attribution or prose-fence compaction) keeping the richer copy.
                    if node.kind == NodeKind::TurnAssistant && node.created_at > 0 {
                        let cand_meta = serde_json::from_str::<Value>(&node.meta_json).ok();
                        let cand_local = serde_json::from_str::<Value>(&node.local_meta_json).ok();
                        let cand_ti = retrieval::extract_node_turn_index(
                            cand_meta.as_ref(),
                            cand_local.as_ref(),
                        );
                        if let Some(indices) = asst_pos_by_ts.get(&node.created_at) {
                            let dup_idx = indices.iter().copied().find(|&idx| {
                                let ex = &deduped[idx];
                                let ex_meta = serde_json::from_str::<Value>(&ex.meta_json).ok();
                                let ex_local =
                                    serde_json::from_str::<Value>(&ex.local_meta_json).ok();
                                let ex_ti = retrieval::extract_node_turn_index(
                                    ex_meta.as_ref(),
                                    ex_local.as_ref(),
                                );
                                if cand_ti.is_some() && ex_ti == cand_ti {
                                    return true;
                                }
                                let ex_norm = retrieval::normalize_dedup_content(&ex.content);
                                let pa = norm_content.trim_end_matches('…').trim_end();
                                let pb = ex_norm.trim_end_matches('…').trim_end();
                                if pa == pb {
                                    return true;
                                }
                                if pa.starts_with(pb) || pb.starts_with(pa) {
                                    return pa.chars().count().min(pb.chars().count()) >= 32;
                                }
                                pa.chars()
                                    .zip(pb.chars())
                                    .take_while(|(a, b)| a == b)
                                    .count()
                                    >= 64
                            });
                            if let Some(existing_idx) = dup_idx {
                                let cand_anchor =
                                    around_node_id.as_deref() == Some(node.id.as_str());
                                let exist_anchor = around_node_id.as_deref()
                                    == Some(deduped[existing_idx].id.as_str());
                                if !exist_anchor
                                    && (cand_anchor || asst_richer(&node, &deduped[existing_idx]))
                                {
                                    deduped[existing_idx] = node;
                                }
                                continue;
                            }
                        }
                    }
                    let new_idx = deduped.len();
                    pos_by_key.insert(key, new_idx);
                    if node.kind == NodeKind::TurnAssistant && node.created_at > 0 {
                        asst_pos_by_ts
                            .entry(node.created_at)
                            .or_default()
                            .push(new_idx);
                    }
                    deduped.push(node);
                }
                turns = deduped;
            }

            if let Some(ref anchor_id) = around_node_id {
                if let Some(idx) = turns.iter().position(|n| n.id == *anchor_id) {
                    let start = idx.saturating_sub(window);
                    let end = (idx + window).min(turns.len().saturating_sub(1));
                    turns = turns[start..=end].to_vec();
                } else {
                    // Fail-closed: hidden, pruned, wrong-session, and missing IDs return identical empty list.
                    turns.clear();
                }
            }

            turns.truncate(cap);

            if compact {
                let mut compact_nodes: Vec<CompactSessionTurn> =
                    turns.into_iter().map(CompactSessionTurn::from_node).collect();
                let turn_ids: Vec<String> = compact_nodes.iter().map(|n| n.id.clone()).collect();
                if !turn_ids.is_empty() {
                    let now = now_ms();
                    let visible_set: std::collections::HashSet<&str> =
                        turn_ids.iter().map(String::as_str).collect();
                    let mut canon_map: BTreeMap<String, (&'static str, String)> = BTreeMap::new();
                    let raw_canon = retrieval::query_active_human_preference_edges_in_conn(
                        conn, &turn_ids, now,
                    )?;
                    for edge in raw_canon {
                        if !endpoint_is_non_vault_only_in(conn, &edge.user_node_id, true)?
                            || !endpoint_is_non_vault_only_in(conn, &edge.assistant_node_id, true)?
                        {
                            continue;
                        }
                        if visible_set.contains(edge.user_node_id.as_str()) {
                            canon_map
                                .entry(edge.user_node_id.clone())
                                .or_insert_with(|| (edge.stance, edge.assistant_node_id.clone()));
                        }
                        if visible_set.contains(edge.assistant_node_id.as_str()) {
                            canon_map
                                .entry(edge.assistant_node_id.clone())
                                .or_insert_with(|| (edge.stance, edge.user_node_id.clone()));
                        }
                    }

                    let mut tent_map: BTreeMap<
                        String,
                        (&'static str, String, f64, Option<String>),
                    > = BTreeMap::new();
                    let raw_prop = retrieval::query_active_proposed_stance_edges_in_conn(
                        conn,
                        &turn_ids,
                        now,
                        posture::HIGH_CONF_STANCE_THRESHOLD,
                        true,
                    )?;
                    for edge in raw_prop {
                        if !endpoint_is_non_vault_only_in(conn, &edge.user_node_id, true)?
                            || !endpoint_is_non_vault_only_in(conn, &edge.assistant_node_id, true)?
                        {
                            continue;
                        }
                        if visible_set.contains(edge.user_node_id.as_str())
                            && !canon_map.contains_key(&edge.user_node_id)
                        {
                            tent_map
                                .entry(edge.user_node_id.clone())
                                .or_insert_with(|| {
                                    (
                                        edge.stance,
                                        edge.assistant_node_id.clone(),
                                        edge.confidence,
                                        edge.rationale.clone(),
                                    )
                                });
                        }
                        if visible_set.contains(edge.assistant_node_id.as_str())
                            && !canon_map.contains_key(&edge.assistant_node_id)
                        {
                            tent_map
                                .entry(edge.assistant_node_id.clone())
                                .or_insert_with(|| {
                                    (
                                        edge.stance,
                                        edge.user_node_id.clone(),
                                        edge.confidence,
                                        edge.rationale.clone(),
                                    )
                                });
                        }
                    }

                    for item in &mut compact_nodes {
                        if let Some((stance, peer_id)) = canon_map.get(&item.id) {
                            item.human_stance = Some((*stance).to_owned());
                            item.stance_peer_id = Some(peer_id.clone());
                        } else if let Some((stance, peer_id, conf, rat)) = tent_map.get(&item.id) {
                            item.tentative_stance = Some((*stance).to_owned());
                            item.tentative_stance_peer_id = Some(peer_id.clone());
                            item.tentative_stance_confidence = Some(*conf);
                            item.tentative_stance_rationale = rat.clone();
                        }
                    }
                }
                return Ok(json!({
                    "session_id": sid,
                    "compact": true,
                    "nodes": compact_nodes,
                }));
            }

            let mut vis_by_id = serde_json::Map::new();
            let mut vis_stmt = conn.prepare(
                "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            )?;
            let mut kept_ids = std::collections::HashSet::<String>::new();
            let mut turn_ids = Vec::<String>::with_capacity(turns.len());
            for n in &turns {
                let eff = vis_stmt
                    .query_row(params![&n.id], |r| r.get::<_, String>(0))
                    .optional()?
                    .unwrap_or_else(|| n.visibility.as_str().to_owned());
                vis_by_id.insert(n.id.clone(), Value::String(eff));
                kept_ids.insert(n.id.clone());
                turn_ids.push(n.id.clone());
            }

            let mut nodes = turns;
            let mut arrows = Vec::<Arrow>::new();
            let mut seen_arrow_ids = std::collections::BTreeSet::<String>::new();
            let mut meme_ids = std::collections::BTreeSet::<String>::new();
            if !turn_ids.is_empty() {
                let mut arr_stmt = conn.prepare(&format!(
                    "SELECT {ARROW_COLUMNS} FROM arrows \
                     WHERE source_id = ?1 \
                       AND ( \
                         (role = 'associative' AND type IN ('tagged_with', 'stet:refines')) \
                         OR (role = 'causal' AND type = 'replies_to') \
                         OR (role = 'preference' AND type IN ('prefers', 'rejects')) \
                       ) \
                       AND status <> 'pruned' AND valid_until IS NULL \
                     ORDER BY created_at DESC, id DESC LIMIT 64"
                ))?;
                for tid in &turn_ids {
                    let rows = arr_stmt.query_map(params![tid], row_to_arrow)?;
                    for row in rows {
                        let a = row?;
                        if !seen_arrow_ids.insert(a.id.clone()) {
                            continue;
                        }
                        if !endpoint_is_non_vault_only_in(conn, &a.target_id, true)? {
                            continue;
                        }
                        if a.role == ArrowRole::Associative && a.arrow_type == ArrowType::TaggedWith
                        {
                            if !kept_ids.contains(&a.target_id) {
                                meme_ids.insert(a.target_id.clone());
                            }
                            arrows.push(a);
                        } else if kept_ids.contains(&a.target_id) {
                            arrows.push(a);
                        }
                    }
                }
                let mut readable_meme_stmt = conn.prepare(&format!(
                    "SELECT {NODE_COLUMNS} FROM nodes n \
                     JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1 \
                       AND ev.effective_visibility <> 'vault_only' \
                       AND {} \
                       AND COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) = 0 \
                       AND COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) = 0",
                    retrieval::READABLE_PREDICATE
                ))?;
                let mut loaded_meme_ids = std::collections::BTreeSet::<String>::new();
                for mid in meme_ids {
                    if !kept_ids.insert(mid.clone()) {
                        continue;
                    }
                    if let Some(m) = readable_meme_stmt
                        .query_row(params![&mid], row_to_node)
                        .optional()?
                    {
                        let eff = vis_stmt
                            .query_row(params![&m.id], |r| r.get::<_, String>(0))
                            .optional()?
                            .unwrap_or_else(|| m.visibility.as_str().to_owned());
                        vis_by_id.insert(m.id.clone(), Value::String(eff));
                        if m.kind == NodeKind::Meme {
                            loaded_meme_ids.insert(m.id.clone());
                        }
                        nodes.push(m);
                    }
                }
                if !loaded_meme_ids.is_empty() {
                    let mut meme_arr_stmt = conn.prepare(&format!(
                        "SELECT {ARROW_COLUMNS} FROM arrows \
                         WHERE (source_id = ?1 OR target_id = ?1) \
                           AND role = 'associative' AND type <> 'tagged_with' \
                           AND status <> 'pruned' AND valid_until IS NULL \
                         ORDER BY created_at DESC, id DESC LIMIT 64"
                    ))?;
                    let mut candidate_meme_arrows = Vec::<Arrow>::new();
                    let mut extra_sup_meme_ids = std::collections::BTreeSet::<String>::new();
                    for mid in &loaded_meme_ids {
                        let rows = meme_arr_stmt.query_map(params![mid], row_to_arrow)?;
                        for row in rows {
                            let a = row?;
                            if seen_arrow_ids.contains(&a.id) {
                                continue;
                            }
                            if a.arrow_type == ArrowType::Supersedes {
                                if loaded_meme_ids.contains(&a.source_id)
                                    && !loaded_meme_ids.contains(&a.target_id)
                                {
                                    extra_sup_meme_ids.insert(a.target_id.clone());
                                } else if loaded_meme_ids.contains(&a.target_id)
                                    && !loaded_meme_ids.contains(&a.source_id)
                                {
                                    extra_sup_meme_ids.insert(a.source_id.clone());
                                }
                            }
                            candidate_meme_arrows.push(a);
                        }
                    }
                    for extra_id in extra_sup_meme_ids {
                        if !kept_ids.insert(extra_id.clone()) {
                            continue;
                        }
                        if let Some(m) = readable_meme_stmt
                            .query_row(params![&extra_id], row_to_node)
                            .optional()?
                        {
                            if m.kind == NodeKind::Meme {
                                let eff = vis_stmt
                                    .query_row(params![&m.id], |r| r.get::<_, String>(0))
                                    .optional()?
                                    .unwrap_or_else(|| m.visibility.as_str().to_owned());
                                vis_by_id.insert(m.id.clone(), Value::String(eff));
                                loaded_meme_ids.insert(m.id.clone());
                                nodes.push(m);
                            }
                        }
                    }
                    for a in candidate_meme_arrows {
                        if loaded_meme_ids.contains(&a.source_id)
                            && loaded_meme_ids.contains(&a.target_id)
                            && seen_arrow_ids.insert(a.id.clone())
                        {
                            arrows.push(a);
                        }
                    }
                }
                arrows.retain(|a| {
                    vis_by_id.contains_key(&a.source_id) && vis_by_id.contains_key(&a.target_id)
                });
            }
            Ok(json!({
                "session_id": sid,
                "nodes": nodes,
                "arrows": arrows,
                "effective_visibility_by_id": Value::Object(vis_by_id),
            }))
        })
    }

    pub fn arrow(&self, id: &str) -> Result<Option<Arrow>, StoreError> {
        let id = id.to_owned();
        self.writer.read(move |conn| {
            Ok(conn
                .query_row(ARROW_SELECT, params![id], row_to_arrow)
                .optional()?)
        })
    }

    pub fn list_arrows(&self) -> Result<Vec<Arrow>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ARROW_COLUMNS} FROM arrows ORDER BY created_at, id"
            ))?;
            let rows = stmt.query_map([], row_to_arrow)?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn list_witnesses(&self) -> Result<Vec<ArrowWitness>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT content_node_id, arrow_id, survived, session_day, created_at \
                 FROM arrow_witnesses ORDER BY content_node_id, arrow_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(ArrowWitness {
                    content_node_id: row.get(0)?,
                    arrow_id: row.get(1)?,
                    survived: row.get::<_, i64>(2)? != 0,
                    session_day: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    pub fn list_live_projections(&self) -> Result<Vec<LiveProjection>, StoreError> {
        self.writer.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT doc_id, block_id, ordinal, kind, content, head_hash, updated_at \
                 FROM live_projections ORDER BY doc_id, ordinal, block_id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(LiveProjection {
                    doc_id: row.get(0)?,
                    block_id: row.get(1)?,
                    ordinal: row.get(2)?,
                    kind: ProjectionKind::from_stored(&row.get::<_, String>(3)?)
                        .map_err(stored_err)?,
                    content: row.get(4)?,
                    head_hash: row.get(5)?,
                    updated_at: row.get(6)?,
                })
            })?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// The inherited visibility of a node (own state plus every ancestor's), the base of every
    /// export/read gate. `None` when the node does not exist.
    pub fn effective_visibility(&self, node_id: &str) -> Result<Option<Visibility>, StoreError> {
        let node_id = node_id.to_owned();
        self.writer.read(move |conn| {
            let vis: Option<String> = conn
                .query_row(
                    "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            vis.map(|v| Visibility::from_stored(&v)).transpose()
        })
    }

    /// Insert one immutable node. The author's role is copied from `actors` (never trusted from
    /// the caller). `meta_json` is merged with the canonical `head_hash` / `heads`. The FTS row is
    /// written in the same transaction.
    pub fn insert_node(&self, input: NewNode) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| insert_node_in_tx(tx, &input))
    }

    /// Insert one arrow. The writer checks role/type agreement, that both endpoints name an
    /// existing node or arrow, that the author exists, and that a proposing role may write only
    /// `proposed`. Status is always written explicitly.
    pub fn insert_arrow(&self, input: NewArrow) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| insert_arrow_in_tx(tx, &input))
    }

    /// Mutate an existing Arrow in place while keeping `nodes` strictly immutable.
    ///
    /// Enforces role/type validity, acyclic-role DAG constraints, fail-closed `vault_only`
    /// ratcheting (so rewiring a `causal`/`structural` arrow can never declassify a `vault_only`
    /// node), and the human vs. bot authorship boundary (non-human actors may only mutate their
    /// own `proposed` edges and may never promote to `canon` or touch `vault_only` endpoints).
    pub fn update_arrow(&self, req: UpdateArrowRequest) -> Result<Arrow, StoreError> {
        self.writer
            .write_value(move |tx| update_arrow_in_tx(tx, &req))
    }

    /// Delete an existing Arrow (and optionally any higher-order arrows pointing to it),
    /// cleaning up `arrow_witnesses`, `v8_inbox_markers`, and arrow-targeted `v8_memome_flags`.
    ///
    /// Preserves fail-closed privacy via a `vault_only` ratchet before/after removing any
    /// `causal`/`structural` arrow, and enforces the human vs. bot authorship boundary.
    pub fn delete_arrow(&self, req: DeleteArrowRequest) -> Result<DeleteArrowOutcome, StoreError> {
        self.writer
            .write_value(move |tx| delete_arrow_in_tx(tx, &req))
    }

    /// Upsert one live projection block (`(doc_id, block_id)`); `doc_id` must be a non-shredded node.
    pub fn upsert_live_projection(
        &self,
        input: NewLiveProjection,
    ) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| {
            let doc: Option<(String, String)> = tx
                .query_row(
                    "SELECT n.local_meta_json, ev.effective_visibility \
                     FROM nodes n JOIN node_effective_visibility ev ON ev.node_id = n.id \
                     WHERE n.id = ?1",
                    params![input.doc_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((local_meta_json, eff_vis)) = doc else {
                return Err(StoreError::PostNotFound(input.doc_id.clone()));
            };
            if privacy::is_shredded_local_meta(&local_meta_json) {
                return Err(StoreError::InvalidInput(
                    "cannot upsert live projection into a shredded scratchpad".into(),
                ));
            }
            if input.block_id.trim().is_empty() {
                return Err(StoreError::InvalidInput("block_id must not be empty".into()));
            }
            let effective_vis = if privacy::is_off_the_record_local_meta(&local_meta_json) {
                Visibility::VaultOnly.as_str().to_owned()
            } else {
                eff_vis
            };
            tx.execute(
                "INSERT INTO live_projections(doc_id, block_id, kind, content, head_hash, updated_at, visibility) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(doc_id, block_id) DO UPDATE SET \
                   kind = excluded.kind, content = excluded.content, \
                   head_hash = excluded.head_hash, updated_at = excluded.updated_at, \
                   visibility = excluded.visibility",
                params![
                    input.doc_id,
                    input.block_id,
                    input.kind.as_str(),
                    input.content,
                    input.head_hash,
                    input.updated_at,
                    effective_vis
                ],
            )?;
            Ok(())
        })
    }

    /// Delete one live projection row. Returns whether the row existed. The scratchpad is the
    /// one mutable table, so this is a plain delete; it never touches `nodes` or `arrows`.
    pub fn delete_live_projection(&self, doc_id: &str, block_id: &str) -> Result<bool, StoreError> {
        let doc_id = doc_id.to_owned();
        let block_id = block_id.to_owned();
        self.writer.write_value(move |tx| {
            let deleted = tx.execute(
                "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id],
            )?;
            Ok(deleted > 0)
        })
    }

    /// Settle live projection blocks of `request.doc_id` into immutable nodes, in one transaction.
    ///
    /// Each block becomes a new `kind = block` node authored by the root (human) actor with
    /// `parent_id = doc_id`, the document's *effective* visibility (so a `vault_only` document
    /// never mints a readable child), `heads` taken from the projection's `head_hash`, and a
    /// `settled_from` provenance object in `meta_json`. A canon `contains` arrow links the
    /// document to the new node. The settled scratchpad rows are then deleted. Every write goes
    /// through [`insert_node_in_tx`] / [`insert_arrow_in_tx`], so the existing validation,
    /// signing and FTS rules apply and no existing node is ever updated.
    pub fn settle_live_projections(
        &self,
        request: SettleRequest,
    ) -> Result<SettleOutcome, StoreError> {
        self.writer
            .write_value(move |tx| settle_in_tx(tx, &request, now_ms()))
    }

    /// Upsert one witness row on `(content_node_id, arrow_id)`; `survived` may flip.
    pub fn upsert_arrow_witness(&self, input: NewArrowWitness) -> Result<DurableAck, StoreError> {
        self.writer.write(move |tx| {
            let node: Option<String> = tx
                .query_row("SELECT id FROM nodes WHERE id = ?1", params![input.content_node_id], |row| row.get(0))
                .optional()?;
            if node.is_none() {
                return Err(StoreError::PostNotFound(input.content_node_id.clone()));
            }
            let arrow: Option<String> = tx
                .query_row("SELECT id FROM arrows WHERE id = ?1", params![input.arrow_id], |row| row.get(0))
                .optional()?;
            if arrow.is_none() {
                return Err(StoreError::EdgeNotFound(input.arrow_id.clone()));
            }
            if input.session_day.trim().is_empty() {
                return Err(StoreError::InvalidInput("session_day must not be empty".into()));
            }
            tx.execute(
                "INSERT INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(content_node_id, arrow_id) DO UPDATE SET \
                   survived = excluded.survived, session_day = excluded.session_day, \
                   created_at = excluded.created_at",
                params![
                    input.content_node_id,
                    input.arrow_id,
                    input.survived as i64,
                    input.session_day,
                    input.created_at
                ],
            )?;
            Ok(())
        })
    }
}

// ---- transaction helpers (run on the writer thread) ---------------------------------------

/// Map a stored-vocabulary error into the row-mapping error type.
pub(crate) fn stored_err(error: StoreError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
}

const ACTOR_SELECT: &str =
    "SELECT pubkey, author_role, key_origin, operator_key, display_name, created_at FROM actors WHERE pubkey = ?1";
pub(crate) const NODE_COLUMNS: &str = "id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, visibility, publish_after, meta_json, created_at, author_sig, local_meta_json";
pub(crate) const NODE_SELECT: &str = "SELECT id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, visibility, publish_after, meta_json, created_at, author_sig, local_meta_json FROM nodes WHERE id = ?1";
pub(crate) const ARROW_COLUMNS: &str = "id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig";
pub(crate) const ARROW_SELECT: &str = "SELECT id, source_id, target_id, role, type, votes, weight, canon_hits, ghost_hits, author_pubkey, status, valid_from, valid_until, meta_json, created_at, author_sig FROM arrows WHERE id = ?1";

fn row_to_actor(row: &rusqlite::Row<'_>) -> rusqlite::Result<Actor> {
    Ok(Actor {
        pubkey: row.get(0)?,
        author_role: AuthorRole::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
        key_origin: KeyOrigin::from_stored(&row.get::<_, String>(2)?).map_err(stored_err)?,
        operator_key: row.get(3)?,
        display_name: row.get(4)?,
        created_at: row.get(5)?,
    })
}

pub(crate) fn row_to_node(row: &rusqlite::Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: row.get(0)?,
        kind: NodeKind::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
        author_pubkey: row.get(2)?,
        author_role: AuthorRole::from_stored(&row.get::<_, String>(3)?).map_err(stored_err)?,
        parent_id: row.get(4)?,
        span_start: row.get(5)?,
        span_end: row.get(6)?,
        content: row.get(7)?,
        visibility: Visibility::from_stored(&row.get::<_, String>(8)?).map_err(stored_err)?,
        publish_after: row.get(9)?,
        meta_json: row.get(10)?,
        created_at: row.get(11)?,
        author_sig: row.get::<_, Option<Vec<u8>>>(12)?.map(hex::encode),
        local_meta_json: row.get(13)?,
    })
}

pub(crate) fn row_to_arrow(row: &rusqlite::Row<'_>) -> rusqlite::Result<Arrow> {
    Ok(Arrow {
        id: row.get(0)?,
        source_id: row.get(1)?,
        target_id: row.get(2)?,
        role: ArrowRole::from_stored(&row.get::<_, String>(3)?).map_err(stored_err)?,
        arrow_type: ArrowType::from_stored(&row.get::<_, String>(4)?).map_err(stored_err)?,
        votes: row.get(5)?,
        weight: row.get(6)?,
        canon_hits: row.get(7)?,
        ghost_hits: row.get(8)?,
        author_pubkey: row.get(9)?,
        status: ArrowStatus::from_stored(&row.get::<_, String>(10)?).map_err(stored_err)?,
        valid_from: row.get(11)?,
        valid_until: row.get(12)?,
        meta_json: row.get(13)?,
        created_at: row.get(14)?,
        author_sig: row.get::<_, Option<Vec<u8>>>(15)?.map(hex::encode),
    })
}

pub(crate) fn actor_in_tx(conn: &Connection, pubkey: &str) -> Result<Option<Actor>, StoreError> {
    Ok(conn
        .query_row(ACTOR_SELECT, params![pubkey], row_to_actor)
        .optional()?)
}

pub(crate) fn node_in_tx(conn: &Connection, id: &str) -> Result<Option<Node>, StoreError> {
    Ok(conn
        .query_row(NODE_SELECT, params![id], row_to_node)
        .optional()?)
}

/// `(root_pubkey, root_seed)` from the identity row.
pub(crate) fn root_seed(conn: &Connection) -> Result<(String, [u8; 64]), StoreError> {
    let row: Option<(String, Vec<u8>)> = conn
        .query_row(
            "SELECT root_pubkey, seed FROM vault_identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (pubkey, seed) =
        row.ok_or_else(|| StoreError::Internal("vault_identity is empty".into()))?;
    let seed: [u8; 64] = seed
        .try_into()
        .map_err(|_| StoreError::InvalidStoredValue("root seed is not 64 bytes".into()))?;
    Ok((pubkey, seed))
}

fn ensure_delegation_in_tx(
    tx: &rusqlite::Transaction<'_>,
    operator: &str,
    seed: &[u8; 64],
    child_pubkey: &str,
    role: AuthorRole,
    label: &str,
    created_at: i64,
) -> Result<(), StoreError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM delegations WHERE operator_pubkey = ?1 AND child_pubkey = ?2 LIMIT 1",
            params![operator, child_pubkey],
            |row| row.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Ok(());
    }
    let payload =
        signing::unsigned_delegation_payload(operator, child_pubkey, role, label, created_at, None);
    let digest = signing::domain_content_id(signing::DOMAIN_DELEGATION_V1, &payload);
    let id = hex::encode(digest);
    let root_sk = identity::root_secret_key(seed)?;
    let sig = identity::sign_bip340(&root_sk, &digest);
    tx.execute(
        "INSERT INTO delegations(id, operator_pubkey, child_pubkey, author_role, label, \
                                 created_at, expires_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7) \
         ON CONFLICT(id) DO NOTHING",
        params![
            id,
            operator,
            child_pubkey,
            role.as_str(),
            label,
            created_at,
            sig.as_slice()
        ],
    )?;
    Ok(())
}

pub(crate) fn ensure_derived_actor_in_tx(
    tx: &rusqlite::Transaction<'_>,
    role: AuthorRole,
    label: &str,
) -> Result<Actor, StoreError> {
    let label = label.trim();
    if label.is_empty() {
        return Err(StoreError::InvalidInput("label must not be empty".into()));
    }
    if role == AuthorRole::Human {
        return Err(StoreError::InvalidInput(
            "only proposing roles (bot, proxy_sim, human_accepted_ai) may be derived".into(),
        ));
    }
    let (operator, seed) = root_seed(tx)?;
    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT pubkey, created_at FROM actors \
             WHERE key_origin = 'derived_child' AND operator_key = ?1 \
               AND author_role = ?2 AND display_name = ?3 \
             ORDER BY created_at, pubkey LIMIT 1",
            params![operator, role.as_str(), label],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((pubkey, created_at)) = existing {
        ensure_delegation_in_tx(tx, &operator, &seed, &pubkey, role, label, created_at)?;
        return actor_in_tx(tx, &pubkey)?
            .ok_or_else(|| StoreError::Internal("derived actor vanished".into()));
    }
    let next_index: i64 = tx.query_row(
        "SELECT COALESCE(MAX(deriv_index), -1) + 1 FROM actor_derivations \
         WHERE operator_key = ?1 AND author_role = ?2 AND label = ?3",
        params![operator, role.as_str(), label],
        |row| row.get(0),
    )?;
    let child_pubkey = identity::derive_child_pubkey_hex(
        &seed,
        &operator,
        role,
        label,
        u32::try_from(next_index)
            .map_err(|_| StoreError::Internal("derivation index overflow".into()))?,
    )?;
    let created_at = now_ms();
    tx.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at) \
         VALUES (?1, ?2, 'derived_child', ?3, ?4, ?5)",
        params![child_pubkey, role.as_str(), operator, label, created_at],
    )?;
    tx.execute(
        "INSERT INTO actor_derivations(operator_key, author_role, label, deriv_index, child_pubkey, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            operator,
            role.as_str(),
            label,
            next_index,
            child_pubkey,
            created_at
        ],
    )?;
    ensure_delegation_in_tx(tx, &operator, &seed, &child_pubkey, role, label, created_at)?;
    actor_in_tx(tx, &child_pubkey)?
        .ok_or_else(|| StoreError::Internal("derived actor was not inserted".into()))
}

/// The author's stored role, looked up by pubkey. Actor role is never trusted from a caller.
pub(crate) fn author_role_in_tx(conn: &Connection, pubkey: &str) -> Result<AuthorRole, StoreError> {
    let role: String = conn
        .query_row(
            "SELECT author_role FROM actors WHERE pubkey = ?1",
            params![pubkey],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| StoreError::ActorNotFound(pubkey.to_owned()))?;
    AuthorRole::from_stored(&role)
}

/// Merge an optional caller JSON object into a base object; refuses a non-object.
pub(crate) fn merge_meta(
    base: serde_json::Value,
    extra: Option<&str>,
) -> Result<String, StoreError> {
    let mut meta = match base {
        serde_json::Value::Object(map) => map,
        _ => return Err(StoreError::Internal("meta base is not an object".into())),
    };
    if let Some(extra) = extra {
        let value: serde_json::Value = serde_json::from_str(extra).map_err(|error| {
            StoreError::InvalidInput(format!("meta_json is not valid JSON: {error}"))
        })?;
        match value {
            serde_json::Value::Object(entries) => meta.extend(entries),
            _ => {
                return Err(StoreError::InvalidInput(
                    "meta_json must be a JSON object".into(),
                ))
            }
        }
    }
    serde_json::to_string(&serde_json::Value::Object(meta))
        .map_err(|error| StoreError::Internal(error.to_string()))
}

pub(crate) fn insert_node_with_local_meta_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewNode,
    local_meta_json: &str,
) -> Result<String, StoreError> {
    if input.created_at < 0 {
        return Err(StoreError::InvalidInput("created_at must be >= 0".into()));
    }
    match input.span {
        Some((start, end)) if start >= 0 && end > start => {}
        Some(_) => {
            return Err(StoreError::InvalidInput(
                "span must satisfy 0 <= start < end".into(),
            ))
        }
        None => {}
    }
    if input.publish_after.is_some_and(|p| p < input.created_at) {
        return Err(StoreError::InvalidInput(
            "publish_after must be >= created_at".into(),
        ));
    }
    let parsed_local: serde_json::Value = serde_json::from_str(local_meta_json).map_err(|err| {
        StoreError::InvalidInput(format!("local_meta_json is not valid JSON: {err}"))
    })?;
    if !parsed_local.is_object() {
        return Err(StoreError::InvalidInput(
            "local_meta_json must be a JSON object".into(),
        ));
    }
    if let Some(parent) = &input.parent_id {
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![parent],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::PostNotFound(parent.clone()));
        }
    }
    let author_role = author_role_in_tx(tx, &input.author_pubkey)?;
    let canonical = model::canonical_heads(&input.heads);
    let base = serde_json::json!({
        "head_hash": canonical.head_hash,
        "heads": canonical.heads,
    });
    let meta_json = merge_meta(base, input.meta_json.as_deref())?;
    let digest = signing::node_digest_new(input, author_role, &meta_json);
    let node_id = if input.id.trim().is_empty() {
        hex::encode(digest)
    } else {
        input.id.clone()
    };
    let author_sig = signing::sign_for_actor(tx, &input.author_pubkey, &digest)?;
    tx.execute(
        "INSERT INTO nodes(id, kind, author_pubkey, author_role, parent_id, span_start, span_end, content, \
                            visibility, publish_after, meta_json, local_meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            node_id,
            input.kind.as_str(),
            input.author_pubkey,
            author_role.as_str(),
            input.parent_id,
            input.span.map(|s| s.0),
            input.span.map(|s| s.1),
            input.content,
            input.visibility.as_str(),
            input.publish_after,
            meta_json,
            local_meta_json,
            input.created_at,
            author_sig.as_slice()
        ],
    )?;
    tx.execute(
        "INSERT INTO nodes_fts(id, content) VALUES (?1, ?2)",
        params![node_id, input.content],
    )?;
    schema::sync_node_effective_visibility_on_insert_in_tx(
        tx,
        &node_id,
        input.parent_id.as_deref(),
        input.visibility,
    )?;
    let _ = retrieval::index_node_vector_if_eligible(
        tx,
        &node_id,
        input.kind,
        &meta_json,
        &input.content,
    )?;
    Ok(node_id)
}

fn insert_node_in_tx(tx: &rusqlite::Transaction<'_>, input: &NewNode) -> Result<(), StoreError> {
    insert_node_with_local_meta_in_tx(tx, input, "{}").map(|_| ())
}

/// One `live_projections` row, read inside the settle transaction.
struct LiveRow {
    block_id: String,
    kind: ProjectionKind,
    content: String,
    head_hash: String,
    updated_at: i64,
}

fn live_rows_in_tx(
    tx: &rusqlite::Transaction<'_>,
    doc_id: &str,
) -> Result<Vec<LiveRow>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT block_id, kind, content, head_hash, updated_at FROM live_projections \
         WHERE doc_id = ?1 ORDER BY block_id",
    )?;
    let rows = stmt.query_map(params![doc_id], |row| {
        Ok(LiveRow {
            block_id: row.get(0)?,
            kind: ProjectionKind::from_stored(&row.get::<_, String>(1)?).map_err(stored_err)?,
            content: row.get(2)?,
            head_hash: row.get(3)?,
            updated_at: row.get(4)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(StoreError::from)
}

/// Content-addressed id for a settled block. The same scratchpad row always maps to the same
/// id, while a later row carrying identical text (a new `updated_at`) never collides with the
/// node minted from the earlier one.
fn settle_id(
    prefix: &str,
    doc_id: &str,
    block_id: &str,
    head_hash: &str,
    updated_at: i64,
    content: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"\0stet-v8-settle\0");
    for part in [doc_id, block_id, head_hash] {
        hasher.update(part.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(updated_at.to_le_bytes());
    hasher.update(content.as_bytes());
    format!("{prefix}_{}", &hex::encode(hasher.finalize())[..24])
}

/// The settle transaction: live blocks of one document -> immutable nodes + canon `contains`
/// arrows, then the settled scratchpad rows are deleted. Runs on the writer thread only.
fn settle_in_tx(
    tx: &rusqlite::Transaction<'_>,
    request: &SettleRequest,
    now: i64,
) -> Result<SettleOutcome, StoreError> {
    let doc_id = request.doc_id.trim();
    if doc_id.is_empty() {
        return Err(StoreError::InvalidInput("doc_id must not be empty".into()));
    }
    let doc_local_meta: Option<String> = tx
        .query_row(
            "SELECT local_meta_json FROM nodes WHERE id = ?1",
            params![doc_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(doc_local_meta) = doc_local_meta else {
        return Err(StoreError::PostNotFound(doc_id.to_owned()));
    };
    if privacy::is_shredded_local_meta(&doc_local_meta) {
        return Err(StoreError::InvalidInput(
            "cannot settle a shredded scratchpad".into(),
        ));
    }
    if privacy::is_off_the_record_local_meta(&doc_local_meta) {
        return Err(StoreError::InvalidInput(
            "cannot settle an Off-the-Record scratchpad; disable Scratch mode first".into(),
        ));
    }
    // Inherited privacy: a child of a `vault_only` document is itself `vault_only`, whatever a
    // scratchpad row would say. The view ranks `vault_only > obfuscated > staged > public`.
    let effective: String = tx.query_row(
        "SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    let visibility = Visibility::from_stored(&effective)?;
    let rows = live_rows_in_tx(tx, doc_id)?;
    let selected: Vec<LiveRow> = if request.block_ids.is_empty() {
        rows
    } else {
        let mut wanted: std::collections::BTreeSet<String> = request
            .block_ids
            .iter()
            .map(|block| block.trim().to_owned())
            .filter(|block| !block.is_empty())
            .collect();
        if wanted.is_empty() {
            return Err(StoreError::InvalidInput(
                "block_ids must name at least one block".into(),
            ));
        }
        let selected = rows
            .into_iter()
            .filter(|row| wanted.remove(&row.block_id))
            .collect::<Vec<_>>();
        if let Some(missing) = wanted.iter().next() {
            return Err(StoreError::InvalidInput(format!(
                "document `{doc_id}` has no live block `{missing}`"
            )));
        }
        selected
    };
    let (root_pubkey, _root_seed) = root_seed(tx)?;
    let mut settled = Vec::with_capacity(selected.len());
    for LiveRow {
        block_id,
        kind,
        content,
        head_hash,
        updated_at,
    } in selected
    {
        // The scratchpad head may carry one digest or a whitespace/comma separated frontier.
        let heads: Vec<String> = head_hash
            .split(|c: char| c.is_whitespace() || c == ',')
            .map(str::trim)
            .filter(|head| !head.is_empty())
            .map(str::to_owned)
            .collect();
        let canonical = model::canonical_heads(&heads);
        let node_id = settle_id("n", doc_id, &block_id, &head_hash, updated_at, &content);
        let arrow_id = settle_id("a", doc_id, &block_id, &head_hash, updated_at, &content);
        let meta = serde_json::json!({
            "settled_from": {
                "doc_id": doc_id,
                "block_id": block_id,
                "kind": kind.as_str(),
                "projection_updated_at": updated_at,
                "projection_head_hash": head_hash,
                "non_hex_heads": canonical.non_hex_heads,
            }
        });
        insert_node_in_tx(
            tx,
            &NewNode {
                id: node_id.clone(),
                kind: NodeKind::Block,
                author_pubkey: root_pubkey.clone(),
                parent_id: Some(doc_id.to_owned()),
                span: None,
                content,
                visibility,
                publish_after: None,
                heads: canonical.heads.clone(),
                meta_json: Some(meta.to_string()),
                created_at: now,
            },
        )?;
        insert_arrow_in_tx(
            tx,
            &NewArrow {
                id: arrow_id.clone(),
                source_id: doc_id.to_owned(),
                target_id: node_id.clone(),
                role: ArrowRole::Structural,
                arrow_type: ArrowType::Contains,
                author_pubkey: root_pubkey.clone(),
                status: ArrowStatus::Canon,
                rationale: Some(format!("settled from live projection `{block_id}`")),
                meta_json: None,
                valid_from: now,
                valid_until: None,
                created_at: now,
            },
        )?;
        tx.execute(
            "DELETE FROM live_projections WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
        )?;
        settled.push(SettledBlock {
            block_id,
            node_id,
            arrow_id,
            projection_head_hash: head_hash,
            head_hash: canonical.head_hash,
            heads: canonical.heads,
        });
    }
    let remaining: i64 = tx.query_row(
        "SELECT count(*) FROM live_projections WHERE doc_id = ?1",
        params![doc_id],
        |row| row.get(0),
    )?;
    Ok(SettleOutcome {
        doc_id: doc_id.to_owned(),
        settled,
        remaining: remaining.max(0) as usize,
    })
}

/// True when adding or re-activating `source -> target` (under an acyclic role) would make a cycle
/// among acyclic-role arrows (excluding `exclude_arrow_id` if provided).
/// When `canon_only` is `true`, only `status = 'canon'` arrows constrain the new edge so
/// bot-proposed arrows can never block human `canon` writes.
/// A cycle exists exactly when `source` is already reachable from `target`.
pub(crate) fn arrow_would_cycle(
    conn: &Connection,
    role: ArrowRole,
    source: &str,
    target: &str,
    exclude_arrow_id: Option<&str>,
    canon_only: bool,
) -> Result<bool, StoreError> {
    if !matches!(
        role,
        ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
    ) {
        return Ok(false);
    }
    if source == target {
        return Ok(true);
    }
    let sql = if canon_only {
        "SELECT id, source_id, target_id FROM arrows \
         WHERE status = 'canon' AND role IN ('causal','structural','compilation')"
    } else {
        "SELECT id, source_id, target_id FROM arrows \
         WHERE status <> 'pruned' AND role IN ('causal','structural','compilation')"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut adjacency: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for row in rows {
        let (id, from, to) = row?;
        if exclude_arrow_id == Some(id.as_str()) {
            continue;
        }
        adjacency.entry(from).or_default().push(to);
    }
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    queue.push_back(target.to_owned());
    seen.insert(target.to_owned());
    while let Some(node) = queue.pop_front() {
        if node == source {
            return Ok(true);
        }
        if let Some(next) = adjacency.get(&node) {
            for candidate in next {
                if seen.insert(candidate.clone()) {
                    queue.push_back(candidate.clone());
                }
            }
        }
    }
    Ok(false)
}

/// Auto-prune any `status = 'proposed'` acyclic-role arrows that would form a cycle with a human
/// `status = 'canon'` arrow `source -> target`, ensuring bot proposals can never DoS human canon
/// writes while keeping the surviving non-pruned acyclic graph cycle-free.
pub(crate) fn prune_conflicting_proposed_acyclic_arrows_in_tx(
    tx: &rusqlite::Transaction<'_>,
    role: ArrowRole,
    source: &str,
    target: &str,
    exclude_arrow_id: Option<&str>,
) -> Result<usize, StoreError> {
    if !matches!(
        role,
        ArrowRole::Causal | ArrowRole::Structural | ArrowRole::Compilation
    ) || source == target
    {
        return Ok(0);
    }
    let edges: Vec<(String, String, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, source_id, target_id, status FROM arrows \
             WHERE status <> 'pruned' AND role IN ('causal','structural','compilation')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut forward: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut reverse: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for (id, from, to, _) in &edges {
        if exclude_arrow_id == Some(id.as_str()) {
            continue;
        }
        forward.entry(from.clone()).or_default().push(to.clone());
        reverse.entry(to.clone()).or_default().push(from.clone());
    }
    let mut from_target = std::collections::BTreeSet::new();
    let mut q = std::collections::VecDeque::new();
    from_target.insert(target.to_owned());
    q.push_back(target.to_owned());
    while let Some(cur) = q.pop_front() {
        if let Some(nexts) = forward.get(&cur) {
            for nxt in nexts {
                if from_target.insert(nxt.clone()) {
                    q.push_back(nxt.clone());
                }
            }
        }
    }
    if !from_target.contains(source) {
        return Ok(0);
    }
    let mut to_source = std::collections::BTreeSet::new();
    to_source.insert(source.to_owned());
    q.push_back(source.to_owned());
    while let Some(cur) = q.pop_front() {
        if let Some(prevs) = reverse.get(&cur) {
            for prv in prevs {
                if to_source.insert(prv.clone()) {
                    q.push_back(prv.clone());
                }
            }
        }
    }
    let mut pruned = 0usize;
    for (id, from, to, status) in &edges {
        if exclude_arrow_id == Some(id.as_str()) || status != "proposed" {
            continue;
        }
        if from_target.contains(from) && to_source.contains(to) {
            pruned += tx.execute(
                "UPDATE arrows SET status = 'pruned', weight = -1.0 \
                 WHERE id = ?1 AND status = 'proposed'",
                params![id],
            )?;
        }
    }
    Ok(pruned)
}

/// Verify that `endpoint_id` (a node or an arrow, walking referenced arrow endpoints transitively
/// up to depth 32) exists, has no cycles or excessive nesting, and reaches no `vault_only` or
/// `off_the_record` node. When `reject_pruned` is `true`, also rejects pruned nodes (`ui_state =
/// 'pruned'`) and pruned arrows (`status = 'pruned'`). Fails closed on unknown or cyclic chains.
pub(crate) fn endpoint_is_non_vault_only_in(
    conn: &Connection,
    endpoint_id: &str,
    reject_pruned: bool,
) -> Result<bool, StoreError> {
    const MAX_ARROW_ENDPOINT_DEPTH: usize = 32;

    fn visit(
        conn: &Connection,
        id: &str,
        reject_pruned: bool,
        depth: usize,
        on_stack: &mut std::collections::BTreeSet<String>,
        checked_safe: &mut std::collections::BTreeSet<String>,
    ) -> Result<bool, StoreError> {
        if depth > MAX_ARROW_ENDPOINT_DEPTH {
            return Ok(false);
        }
        if checked_safe.contains(id) {
            return Ok(true);
        }
        if !on_stack.insert(id.to_owned()) {
            return Ok(false);
        }
        let node_sql = format!(
            "SELECT ev.effective_visibility, \
                    (COALESCE(json_extract(n.meta_json, '$.ui_state'), '') = 'pruned' \
                     OR COALESCE(json_extract(n.local_meta_json, '$.ui_state'), '') = 'pruned' \
                     OR {}), \
                    (COALESCE(json_extract(n.local_meta_json, '$.off_the_record'), 0) <> 0 \
                     OR COALESCE(json_extract(n.local_meta_json, '$.shredded'), 0) <> 0) \
             FROM nodes n \
             JOIN node_effective_visibility ev ON ev.node_id = n.id \
             WHERE n.id = ?1",
            retrieval::PRUNED_REPLY_TOMBSTONE_EXISTS
        );
        let node_row: Option<(String, bool, bool)> = conn
            .query_row(&node_sql, params![id], |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, i64>(2)? != 0,
                ))
            })
            .optional()?;
        if let Some((eff_vis, is_pruned, is_otr)) = node_row {
            on_stack.remove(id);
            if eff_vis == "vault_only" || is_otr || (reject_pruned && is_pruned) {
                return Ok(false);
            }
            checked_safe.insert(id.to_owned());
            return Ok(true);
        }
        let arrow_row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT source_id, target_id, status FROM arrows WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((src, dst, status)) = arrow_row {
            if reject_pruned && status == "pruned" {
                on_stack.remove(id);
                return Ok(false);
            }
            let src_ok = visit(conn, &src, reject_pruned, depth + 1, on_stack, checked_safe)?;
            let dst_ok = if src_ok {
                visit(conn, &dst, reject_pruned, depth + 1, on_stack, checked_safe)?
            } else {
                false
            };
            on_stack.remove(id);
            if src_ok && dst_ok {
                checked_safe.insert(id.to_owned());
                return Ok(true);
            }
            return Ok(false);
        }
        on_stack.remove(id);
        Ok(false)
    }

    let mut on_stack = std::collections::BTreeSet::new();
    let mut checked_safe = std::collections::BTreeSet::new();
    visit(
        conn,
        endpoint_id,
        reject_pruned,
        0,
        &mut on_stack,
        &mut checked_safe,
    )
}

pub(crate) fn arrow_in_tx(conn: &Connection, id: &str) -> Result<Option<Arrow>, StoreError> {
    Ok(conn
        .query_row(ARROW_SELECT, params![id], row_to_arrow)
        .optional()?)
}

fn insert_arrow_returning_id_impl_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewArrow,
    skip_cycle_check: bool,
    skip_proposed_prune: bool,
) -> Result<String, StoreError> {
    if input.source_id == input.target_id {
        return Err(StoreError::InvalidInput(
            "an arrow may not point at itself".into(),
        ));
    }
    if input.created_at < 0 {
        return Err(StoreError::InvalidInput("created_at must be >= 0".into()));
    }
    if input.valid_until.is_some_and(|u| u <= input.valid_from) {
        return Err(StoreError::InvalidInput(
            "valid_until must be > valid_from".into(),
        ));
    }
    if input.arrow_type.role() != Some(input.role) {
        return Err(StoreError::EdgeConflict(format!(
            "type `{}` is not valid under role `{}`",
            input.arrow_type, input.role
        )));
    }
    // Causal, structural and compilation arrows are DAGs. Human `canon` writes are constrained
    // strictly by existing `status = 'canon'` arrows (auto-pruning any conflicting `proposed`
    // edges below) so bot proposals can never DoS human writes; new `proposed` arrows are checked
    // against all non-pruned acyclic arrows.
    if !skip_cycle_check && input.status != ArrowStatus::Pruned {
        let canon_only = input.status == ArrowStatus::Canon;
        if arrow_would_cycle(
            tx,
            input.role,
            &input.source_id,
            &input.target_id,
            None,
            canon_only,
        )? {
            return Err(StoreError::EdgeConflict(format!(
                "arrow {} -> {} would create a cycle in the acyclic Arrow roles",
                input.source_id, input.target_id
            )));
        }
    }
    // Either endpoint may name a node or an arrow; a pointer to nothing is rejected.
    for endpoint in [&input.source_id, &input.target_id] {
        let node: Option<String> = tx
            .query_row(
                "SELECT id FROM nodes WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        let arrow: Option<String> = tx
            .query_row(
                "SELECT id FROM arrows WHERE id = ?1",
                params![endpoint],
                |row| row.get(0),
            )
            .optional()?;
        if node.is_none() && arrow.is_none() {
            return Err(StoreError::InvalidInput(format!(
                "endpoint `{endpoint}` names neither a node nor an arrow"
            )));
        }
    }
    let author_role = author_role_in_tx(tx, &input.author_pubkey)?;
    if author_role != AuthorRole::Human {
        for endpoint in [&input.source_id, &input.target_id] {
            if !endpoint_is_non_vault_only_in(tx, endpoint, false)? {
                return Err(StoreError::VaultOnly(endpoint.clone()));
            }
        }
    }
    if matches!(author_role, AuthorRole::Bot | AuthorRole::ProxySim)
        && input.status != ArrowStatus::Proposed
    {
        return Err(StoreError::BotEdgeStatusForbidden {
            requested: match input.status {
                ArrowStatus::Canon => "canon",
                ArrowStatus::Pruned => "pruned",
                ArrowStatus::Proposed => "proposed",
            },
        });
    }
    if !skip_proposed_prune && input.status == ArrowStatus::Canon {
        prune_conflicting_proposed_acyclic_arrows_in_tx(
            tx,
            input.role,
            &input.source_id,
            &input.target_id,
            None,
        )?;
    }
    let weight = if input.status == ArrowStatus::Pruned {
        -1.0
    } else {
        1.0
    };
    let base = serde_json::json!({});
    let base = match &input.rationale {
        Some(rationale) => {
            let mut map = serde_json::Map::new();
            map.insert(
                "rationale".into(),
                serde_json::Value::String(rationale.clone()),
            );
            serde_json::Value::Object(map)
        }
        None => base,
    };
    let meta_json = merge_meta(base, input.meta_json.as_deref())?;
    let digest = signing::arrow_digest_new(input, &meta_json);
    let arrow_id = if input.id.trim().is_empty() {
        hex::encode(digest)
    } else {
        input.id.clone()
    };
    let author_sig = signing::sign_for_actor(tx, &input.author_pubkey, &digest)?;
    tx.execute(
        "INSERT INTO arrows(id, source_id, target_id, role, type, weight, author_pubkey, status, \
                            valid_from, valid_until, meta_json, created_at, author_sig) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            arrow_id,
            input.source_id,
            input.target_id,
            input.role.as_str(),
            input.arrow_type.as_str(),
            weight,
            input.author_pubkey,
            input.status.as_str(),
            input.valid_from,
            input.valid_until,
            meta_json,
            input.created_at,
            author_sig.as_slice()
        ],
    )?;
    // A canonized `supersedes` is the explicit retirement act. Its target keeps its history, but
    // its outgoing assertions stop being active at the new assertion's valid_from. Proposed
    // supersedes arrows (the bot/dormant-note path) do not retire anything until a human canonizes
    // them. Contradiction alone is never treated as invalidation.
    if input.arrow_type == ArrowType::Supersedes && input.status == ArrowStatus::Canon {
        tx.execute(
            "UPDATE arrows SET valid_until = ?1 \
             WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
               AND valid_from < ?1 AND (valid_until IS NULL OR valid_until > ?1)",
            params![input.valid_from, input.target_id, arrow_id],
        )?;
    }
    schema::sync_arrow_effective_visibility_on_insert_in_tx(
        tx,
        input.role,
        input.status,
        &input.source_id,
        &input.target_id,
    )?;
    Ok(arrow_id)
}

pub(crate) fn insert_arrow_returning_id_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewArrow,
) -> Result<String, StoreError> {
    insert_arrow_returning_id_impl_in_tx(tx, input, false, false)
}

/// Fast-path variant of [`insert_arrow_returning_id_in_tx`] for batch callers (such as
/// `v8::densify` Pass 2) that have already verified acyclicity in RAM against the complete
/// `canon` acyclic adjacency graph inside the same write transaction.
///
/// Shares every validation, endpoint/visibility check, JCS content-addressing, BIP-340 signing,
/// `INSERT INTO arrows`, `supersedes` retirement, and `effective_visibility` sync invariant,
/// skipping only the redundant per-insert `arrow_would_cycle` SQLite scan (when `status == Canon`)
/// and skipping `prune_conflicting_proposed_acyclic_arrows_in_tx` when `skip_proposed_prune` is
/// `true` (caller proved zero `proposed` acyclic arrows exist in `tx`).
pub(crate) fn insert_verified_acyclic_arrow_in_tx(
    tx: &rusqlite::Transaction<'_>,
    input: &NewArrow,
    skip_proposed_prune: bool,
) -> Result<String, StoreError> {
    let skip_cycle_check = input.status == ArrowStatus::Canon;
    insert_arrow_returning_id_impl_in_tx(tx, input, skip_cycle_check, skip_proposed_prune)
}

fn insert_arrow_in_tx(tx: &rusqlite::Transaction<'_>, input: &NewArrow) -> Result<(), StoreError> {
    insert_arrow_returning_id_in_tx(tx, input).map(|_| ())
}

/// Request to mutate an existing [`Arrow`] in place.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateArrowRequest {
    pub arrow_id: String,
    #[serde(default)]
    pub source_id: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub role: Option<ArrowRole>,
    #[serde(default)]
    pub arrow_type: Option<ArrowType>,
    #[serde(default)]
    pub status: Option<ArrowStatus>,
    #[serde(default)]
    pub weight: Option<f64>,
    #[serde(default)]
    pub votes: Option<i64>,
    #[serde(default)]
    pub valid_from: Option<i64>,
    /// `Some(None)` clears `valid_until`; `Some(Some(ts))` sets it; `None` leaves it unchanged.
    #[serde(default)]
    pub valid_until: Option<Option<i64>>,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub meta_json: Option<String>,
    /// Optional acting actor pubkey (defaults to the human root actor). Non-human actors may only
    /// mutate their own `proposed` arrows and cannot change status to `canon` or `pruned`.
    #[serde(default)]
    pub actor_pubkey: Option<String>,
}

/// Request to delete an existing [`Arrow`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteArrowRequest {
    pub arrow_id: String,
    /// Optional acting actor pubkey (defaults to the human root actor). Non-human actors may only
    /// delete their own `proposed` arrows.
    #[serde(default)]
    pub actor_pubkey: Option<String>,
    /// When `true` (default), transitively cascade-delete higher-order arrows referencing this
    /// arrow. When `false`, refuse with [`StoreError::EdgeConflict`] if any higher-order arrow
    /// references `arrow_id`.
    #[serde(default)]
    pub cascade_meta_arrows: Option<bool>,
}

/// Outcome of [`Vault::delete_arrow`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteArrowOutcome {
    pub deleted_arrow_ids: Vec<String>,
    pub deleted_witness_count: usize,
    pub ratcheted_vault_only_nodes: Vec<String>,
}

fn snapshot_vault_only_nodes_in_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Result<std::collections::BTreeSet<String>, StoreError> {
    let mut stmt = tx.prepare(
        "SELECT node_id FROM v8_node_effective_visibility WHERE effective_visibility = 'vault_only'",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?)
}

/// Recompute `v8_node_effective_visibility` and, if any node that was previously `vault_only`
/// dropped below `vault_only` (e.g. because a taint-carrying `causal`/`structural` arrow was
/// deleted or rewired), fail-closed ratchet `nodes.visibility = 'vault_only'` on those nodes so
/// edge mutability can never declassify private material.
fn recompute_and_ratchet_vault_only_in_tx(
    tx: &rusqlite::Transaction<'_>,
    prior_vault_only: Option<&std::collections::BTreeSet<String>>,
) -> Result<Vec<String>, StoreError> {
    schema::recompute_all_effective_visibility_in_tx(tx)?;
    let Some(prior) = prior_vault_only else {
        return Ok(Vec::new());
    };
    if prior.is_empty() {
        return Ok(Vec::new());
    }
    let after = snapshot_vault_only_nodes_in_tx(tx)?;
    let mut ratcheted = Vec::new();
    for nid in prior {
        if !after.contains(nid) {
            tx.execute(
                "UPDATE nodes SET visibility = 'vault_only' WHERE id = ?1",
                params![nid],
            )?;
            ratcheted.push(nid.clone());
        }
    }
    if !ratcheted.is_empty() {
        schema::recompute_all_effective_visibility_in_tx(tx)?;
        let _ = schema::purge_vault_only_semantic_vectors_in_conn(tx)?;
    }
    Ok(ratcheted)
}

pub(crate) fn arrow_endpoint_exists_in_tx(
    tx: &Connection,
    endpoint: &str,
) -> Result<bool, StoreError> {
    let in_nodes: bool = tx
        .query_row(
            "SELECT 1 FROM nodes WHERE id = ?1",
            params![endpoint],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if in_nodes {
        return Ok(true);
    }
    let in_arrows: bool = tx
        .query_row(
            "SELECT 1 FROM arrows WHERE id = ?1",
            params![endpoint],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    Ok(in_arrows)
}

fn arrow_references_arrow_cycle_in_tx(
    tx: &rusqlite::Transaction<'_>,
    arrow_id: &str,
    new_src: &str,
    new_dst: &str,
) -> Result<bool, StoreError> {
    if new_src == arrow_id || new_dst == arrow_id {
        return Ok(true);
    }
    let mut visited = std::collections::BTreeSet::new();
    let mut queue = std::collections::VecDeque::new();
    for start in [new_src, new_dst] {
        if visited.insert(start.to_owned()) {
            queue.push_back(start.to_owned());
        }
    }
    while let Some(cur) = queue.pop_front() {
        if cur == arrow_id {
            return Ok(true);
        }
        let pair: Option<(String, String)> = tx
            .query_row(
                "SELECT source_id, target_id FROM arrows WHERE id = ?1",
                params![cur],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((s, t)) = pair {
            if visited.insert(s.clone()) {
                queue.push_back(s);
            }
            if visited.insert(t.clone()) {
                queue.push_back(t);
            }
        }
    }
    Ok(false)
}

pub(crate) fn update_arrow_in_tx(
    tx: &rusqlite::Transaction<'_>,
    req: &UpdateArrowRequest,
) -> Result<Arrow, StoreError> {
    let arrow_id = req.arrow_id.trim();
    if arrow_id.is_empty() {
        return Err(StoreError::InvalidInput(
            "arrow_id must not be empty".into(),
        ));
    }
    let existing =
        arrow_in_tx(tx, arrow_id)?.ok_or_else(|| StoreError::EdgeNotFound(arrow_id.to_owned()))?;

    let (root_pubkey, _) = root_seed(tx)?;
    let actor_pubkey = req
        .actor_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&root_pubkey);
    let actor_role = author_role_in_tx(tx, actor_pubkey)?;

    let new_source = req
        .source_id
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.source_id)
        .to_owned();
    let new_target = req
        .target_id
        .as_deref()
        .map(str::trim)
        .unwrap_or(&existing.target_id)
        .to_owned();
    let new_role = req.role.unwrap_or(existing.role);
    let new_type = req
        .arrow_type
        .clone()
        .unwrap_or_else(|| existing.arrow_type.clone());
    let new_status = req.status.unwrap_or(existing.status);
    let new_weight = req.weight.unwrap_or(existing.weight);
    let new_votes = req.votes.unwrap_or(existing.votes);
    let new_valid_from = req.valid_from.unwrap_or(existing.valid_from);
    let new_valid_until = match req.valid_until {
        Some(v) => v,
        None => existing.valid_until,
    };

    if new_source.is_empty() || new_target.is_empty() {
        return Err(StoreError::InvalidInput(
            "arrow endpoints must not be empty".into(),
        ));
    }
    if new_source == new_target {
        return Err(StoreError::InvalidInput(
            "an arrow may not point at itself".into(),
        ));
    }
    if !new_weight.is_finite() {
        return Err(StoreError::InvalidInput(
            "arrow weight must be finite".into(),
        ));
    }
    if new_valid_until.is_some_and(|u| u <= new_valid_from) {
        return Err(StoreError::InvalidInput(
            "valid_until must be > valid_from".into(),
        ));
    }
    if new_type.role() != Some(new_role) {
        return Err(StoreError::EdgeConflict(format!(
            "type `{new_type}` is not valid under role `{new_role}`"
        )));
    }

    if actor_role != AuthorRole::Human {
        if existing.author_pubkey != actor_pubkey || existing.status != ArrowStatus::Proposed {
            return Err(StoreError::BotCannotChangeEdgeStatus);
        }
        if new_status != ArrowStatus::Proposed {
            return Err(StoreError::BotEdgeStatusForbidden {
                requested: new_status.as_str(),
            });
        }
        if new_role == ArrowRole::Structural
            || (new_role == ArrowRole::Causal && new_type == ArrowType::RepliesTo)
        {
            return Err(StoreError::BotCannotChangeEdgeStatus);
        }
        for ep in [&new_source, &new_target] {
            if !endpoint_is_non_vault_only_in(tx, ep, false)? {
                return Err(StoreError::VaultOnly(ep.clone()));
            }
        }
    }

    for ep in [&new_source, &new_target] {
        if !arrow_endpoint_exists_in_tx(tx, ep)? {
            return Err(StoreError::InvalidInput(format!(
                "endpoint `{ep}` names neither a node nor an arrow"
            )));
        }
    }
    if arrow_references_arrow_cycle_in_tx(tx, arrow_id, &new_source, &new_target)? {
        return Err(StoreError::EdgeConflict(format!(
            "mutating arrow `{arrow_id}` to `{new_source} -> {new_target}` would create a meta-arrow reference cycle"
        )));
    }

    if new_status != ArrowStatus::Pruned {
        let canon_only = new_status == ArrowStatus::Canon;
        if arrow_would_cycle(
            tx,
            new_role,
            &new_source,
            &new_target,
            Some(arrow_id),
            canon_only,
        )? {
            return Err(StoreError::EdgeConflict(format!(
                "arrow {new_source} -> {new_target} would create a cycle in the acyclic Arrow roles"
            )));
        }
    }

    let mut base_meta: serde_json::Value =
        serde_json::from_str(&existing.meta_json).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(rationale) = &req.rationale {
        if let serde_json::Value::Object(ref mut map) = base_meta {
            map.insert(
                "rationale".into(),
                serde_json::Value::String(rationale.clone()),
            );
        }
    }
    let new_meta_json = merge_meta(base_meta, req.meta_json.as_deref())?;

    let touches_visibility = matches!(existing.role, ArrowRole::Causal | ArrowRole::Structural)
        || matches!(new_role, ArrowRole::Causal | ArrowRole::Structural);
    let prior_vault_only = if touches_visibility {
        Some(snapshot_vault_only_nodes_in_tx(tx)?)
    } else {
        None
    };

    if new_status == ArrowStatus::Canon {
        prune_conflicting_proposed_acyclic_arrows_in_tx(
            tx,
            new_role,
            &new_source,
            &new_target,
            Some(arrow_id),
        )?;
    }

    let candidate_arrow = Arrow {
        id: existing.id.clone(),
        source_id: new_source.clone(),
        target_id: new_target.clone(),
        role: new_role,
        arrow_type: new_type.clone(),
        votes: new_votes,
        weight: new_weight,
        canon_hits: existing.canon_hits,
        ghost_hits: existing.ghost_hits,
        author_pubkey: existing.author_pubkey.clone(),
        status: new_status,
        valid_from: new_valid_from,
        valid_until: new_valid_until,
        meta_json: new_meta_json.clone(),
        created_at: existing.created_at,
        author_sig: existing.author_sig.clone(),
    };
    let digest = signing::arrow_digest(&candidate_arrow);
    let new_sig_blob: Option<Vec<u8>> =
        match signing::secret_key_for_local_actor(tx, &existing.author_pubkey)? {
            Some(secret) => Some(identity::sign_bip340(&secret, &digest).to_vec()),
            None => existing
                .author_sig
                .as_deref()
                .and_then(|h| hex::decode(h).ok()),
        };

    tx.execute(
        "UPDATE arrows \
         SET source_id = ?1, target_id = ?2, role = ?3, type = ?4, status = ?5, \
             weight = ?6, votes = ?7, valid_from = ?8, valid_until = ?9, \
             meta_json = ?10, author_sig = ?11 \
         WHERE id = ?12",
        params![
            new_source,
            new_target,
            new_role.as_str(),
            new_type.as_str(),
            new_status.as_str(),
            new_weight,
            new_votes,
            new_valid_from,
            new_valid_until,
            new_meta_json,
            new_sig_blob,
            arrow_id
        ],
    )?;

    if actor_role == AuthorRole::Human && new_status != existing.status {
        let orig_role: Option<String> = tx
            .query_row(
                "SELECT author_role FROM actors WHERE pubkey = ?1",
                params![existing.author_pubkey],
                |r| r.get(0),
            )
            .optional()?;
        if matches!(orig_role.as_deref(), Some("bot" | "proxy_sim")) {
            let standing = match new_status {
                ArrowStatus::Canon => Some(AttestationStanding::Canon),
                ArrowStatus::Pruned => Some(AttestationStanding::Pruned),
                ArrowStatus::Proposed => None,
            };
            if let Some(st) = standing {
                protocol::insert_root_attestation_in_tx(
                    tx,
                    arrow_id,
                    st,
                    new_valid_until,
                    now_ms(),
                )?;
            }
        }
    }

    if new_type == ArrowType::Supersedes && new_status == ArrowStatus::Canon {
        tx.execute(
            "UPDATE arrows SET valid_until = ?1 \
             WHERE source_id = ?2 AND id <> ?3 AND status <> 'pruned' \
               AND valid_from < ?1 AND (valid_until IS NULL OR valid_until > ?1)",
            params![new_valid_from, new_target, arrow_id],
        )?;
    }

    if touches_visibility {
        recompute_and_ratchet_vault_only_in_tx(tx, prior_vault_only.as_ref())?;
    }

    arrow_in_tx(tx, arrow_id)?.ok_or_else(|| StoreError::EdgeNotFound(arrow_id.to_owned()))
}

pub(crate) fn delete_arrow_in_tx(
    tx: &rusqlite::Transaction<'_>,
    req: &DeleteArrowRequest,
) -> Result<DeleteArrowOutcome, StoreError> {
    let arrow_id = req.arrow_id.trim();
    if arrow_id.is_empty() {
        return Err(StoreError::InvalidInput(
            "arrow_id must not be empty".into(),
        ));
    }
    let existing =
        arrow_in_tx(tx, arrow_id)?.ok_or_else(|| StoreError::EdgeNotFound(arrow_id.to_owned()))?;

    let (root_pubkey, _) = root_seed(tx)?;
    let actor_pubkey = req
        .actor_pubkey
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&root_pubkey);
    let actor_role = author_role_in_tx(tx, actor_pubkey)?;
    let cascade = req.cascade_meta_arrows.unwrap_or(true);

    let mut to_delete: Vec<Arrow> = vec![existing.clone()];
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    seen.insert(existing.id.clone());
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(existing.id.clone());
    while let Some(cur) = queue.pop_front() {
        let mut stmt = tx.prepare(&format!(
            "SELECT {ARROW_COLUMNS} FROM arrows WHERE source_id = ?1 OR target_id = ?1 ORDER BY id"
        ))?;
        let dependents = stmt
            .query_map(params![cur], row_to_arrow)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for dep in dependents {
            if !cascade {
                return Err(StoreError::EdgeConflict(format!(
                    "arrow `{}` is referenced by higher-order arrow `{}` (set cascade_meta_arrows=true to delete both)",
                    arrow_id, dep.id
                )));
            }
            if seen.insert(dep.id.clone()) {
                queue.push_back(dep.id.clone());
                to_delete.push(dep);
            }
        }
    }

    if actor_role != AuthorRole::Human {
        for a in &to_delete {
            if a.author_pubkey != actor_pubkey || a.status != ArrowStatus::Proposed {
                return Err(StoreError::BotCannotChangeEdgeStatus);
            }
        }
    }

    let touches_visibility = to_delete
        .iter()
        .any(|a| matches!(a.role, ArrowRole::Causal | ArrowRole::Structural));
    let prior_vault_only = if touches_visibility {
        Some(snapshot_vault_only_nodes_in_tx(tx)?)
    } else {
        None
    };

    let mut deleted_arrow_ids = Vec::with_capacity(to_delete.len());
    let mut deleted_witness_count = 0usize;
    for a in &to_delete {
        tx.execute(
            "DELETE FROM v8_inbox_markers WHERE arrow_id = ?1",
            params![a.id],
        )?;
        tx.execute(
            "DELETE FROM v8_memome_flags WHERE target_id = ?1",
            params![a.id],
        )?;
        deleted_witness_count += tx.execute(
            "DELETE FROM arrow_witnesses WHERE arrow_id = ?1",
            params![a.id],
        )?;
        tx.execute("DELETE FROM arrows WHERE id = ?1", params![a.id])?;
        deleted_arrow_ids.push(a.id.clone());
    }

    let ratcheted_vault_only_nodes = if touches_visibility {
        recompute_and_ratchet_vault_only_in_tx(tx, prior_vault_only.as_ref())?
    } else {
        Vec::new()
    };

    Ok(DeleteArrowOutcome {
        deleted_arrow_ids,
        deleted_witness_count,
        ratcheted_vault_only_nodes,
    })
}
