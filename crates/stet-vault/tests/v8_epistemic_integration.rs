//! Pass 1 epistemic integration tests covering:
//! 1. `get_topic_brief(lens="lineage")`: self-echo suppression (`exclude_session_id` + 15s
//!    identical-query guard), duplicate `TurnUser` deduplication, hybrid vector+BM25 chronological
//!    `prompt_quotes`, provenance-separated `working_syntheses`, `tentative_pivots` vs canon
//!    `pivot_trail`, and fail-closed `vault_only` isolation across every field.
//! 2. L2.5 deterministic autowiring: stopword/generic/filename `#meme` refusal vs real domain
//!    multi-word `#meme` stem matching on `turn_user` prompts.
//! 3. `Logician` crawler: 10-hour cross-session semantic overlap detection on recent dark-matter
//!    `turn_user` prompts (`use_llm: false`, deterministic `rng_seed`), exact-duplicate capture
//!    suppression, same-session non-trigger, and `vault_only` isolation.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use stet_vault::store::Key;
use stet_vault::v8::autowire::is_stopword_meme_label;
use stet_vault::v8::embedding::{hash_embedding_384, EMBEDDING_DIM};
use stet_vault::v8::{
    now_ms, ArrowRole, ArrowStatus, ArrowType, AttestArrowRequest, AttestationStanding, AuthorRole,
    CompactSearchFieldResult, CompileOntologyRequest, CrawlRequest, DensifyGraphRequest,
    DoctorRequest, FindingKind, ListSubconsciousInboxRequest, ListUnembeddedNodesRequest, NewArrow,
    NewNode, NodeKind, ProposeArrowRequest, QueryEmbedder, RootEntropy, SearchFieldExtendedRequest,
    SearchFieldRequest, TimelineQueryRequest, TopicBriefRequest, TopologyLens, Vault, Visibility,
};

const KEY: [u8; 32] = [0x63; 32];
const ENTROPY_A: [u8; 32] = [0x31; 32];
const ENTROPY_B: [u8; 32] = [0x32; 32];
const ENTROPY_C: [u8; 32] = [0x33; 32];
const ENTROPY_D: [u8; 32] = [0x34; 32];
const ENTROPY_E: [u8; 32] = [0x35; 32];
const ENTROPY_F: [u8; 32] = [0x36; 32];
const ENTROPY_G: [u8; 32] = [0x37; 32];
const ENTROPY_H: [u8; 32] = [0x38; 32];
const ENTROPY_I: [u8; 32] = [0x39; 32];
const ENTROPY_J: [u8; 32] = [0x3a; 32];
const ENTROPY_K: [u8; 32] = [0x3b; 32];
const ENTROPY_L: [u8; 32] = [0x3c; 32];
const ENTROPY_M: [u8; 32] = [0x3d; 32];
const ENTROPY_N: [u8; 32] = [0x3e; 32];
const ENTROPY_O: [u8; 32] = [0x3f; 32];
const ENTROPY_P: [u8; 32] = [0x40; 32];
const ENTROPY_Q: [u8; 32] = [0x41; 32];
const ENTROPY_R: [u8; 32] = [0x42; 32];
const ENTROPY_S: [u8; 32] = [0x43; 32];
const ENTROPY_T: [u8; 32] = [0x44; 32];
const ENTROPY_U: [u8; 32] = [0x45; 32];
const ENTROPY_V: [u8; 32] = [0x46; 32];

fn unit_vec_2d(x: f32, y: f32) -> [f32; EMBEDDING_DIM] {
    let norm = (f64::from(x) * f64::from(x) + f64::from(y) * f64::from(y)).sqrt();
    assert!(norm > 1e-9, "unit_vec_2d requires non-zero vector");
    let mut vec = [0.0_f32; EMBEDDING_DIM];
    vec[0] = (f64::from(x) / norm) as f32;
    vec[1] = (f64::from(y) / norm) as f32;
    vec
}

struct FixedQueryEmbedder {
    model_name: String,
    query_vec: [f32; EMBEDDING_DIM],
    calls: Arc<AtomicUsize>,
}

impl QueryEmbedder for FixedQueryEmbedder {
    fn model(&self) -> &str {
        &self.model_name
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![self.query_vec; texts.len()])
    }
}

fn open_mem(entropy: [u8; 32]) -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(entropy))
        .expect("open in-memory v8 vault")
}

#[allow(clippy::too_many_arguments)]
fn add_node_with_meta(
    vault: &Vault,
    id: &str,
    kind: NodeKind,
    author: &str,
    parent_id: Option<&str>,
    content: &str,
    visibility: Visibility,
    meta_json: Option<Value>,
    created_at: i64,
) {
    vault
        .insert_node(NewNode {
            id: id.into(),
            kind,
            author_pubkey: author.into(),
            parent_id: parent_id.map(Into::into),
            span: None,
            content: content.into(),
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: meta_json.map(|v| v.to_string()),
            created_at,
        })
        .expect("insert node");
}

#[allow(clippy::too_many_arguments)]
fn add_arrow(
    vault: &Vault,
    id: &str,
    source_id: &str,
    target_id: &str,
    role: ArrowRole,
    arrow_type: ArrowType,
    author: &str,
    status: ArrowStatus,
    rationale: Option<&str>,
    valid_from: i64,
) {
    vault
        .insert_arrow(NewArrow {
            id: id.into(),
            source_id: source_id.into(),
            target_id: target_id.into(),
            role,
            arrow_type,
            author_pubkey: author.into(),
            status,
            rationale: rationale.map(Into::into),
            meta_json: None,
            valid_from,
            valid_until: None,
            created_at: valid_from,
        })
        .expect("insert arrow");
}

#[test]
fn topic_brief_lineage_self_echo_dedup_hybrid_prompts_syntheses_tentative_pivots_and_vault_only_guard(
) {
    let vault = open_mem(ENTROPY_A);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:roadmap-bot")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_000_000_000;
    let query = "helical rope state gating";

    // 1. Human canon blocks with a canon `supersedes` chain (`canon_v2 -> canon_v1`) and a
    //    separate `proposed` `supersedes` arrow (`canon_alt -> canon_v2`).
    add_node_with_meta(
        &vault,
        "canon_v1",
        NodeKind::Block,
        &root,
        None,
        "Initial helical rope state gating design with fixed phase increments.",
        Visibility::Public,
        None,
        now - 10_000_000,
    );
    add_node_with_meta(
        &vault,
        "canon_v2",
        NodeKind::Block,
        &root,
        None,
        "Updated helical rope state gating with adaptive complex phase transitions.",
        Visibility::Public,
        None,
        now - 5_000_000,
    );
    add_arrow(
        &vault,
        "arr_canon_sup",
        "canon_v2",
        "canon_v1",
        ArrowRole::Associative,
        ArrowType::Supersedes,
        &root,
        ArrowStatus::Canon,
        Some("upgraded to adaptive phase transitions"),
        now - 5_000_000,
    );
    add_node_with_meta(
        &vault,
        "canon_alt",
        NodeKind::Block,
        &root,
        None,
        "Alternative helical rope state gating formulation using coupled oscillators.",
        Visibility::Public,
        None,
        now - 1_000_000,
    );
    add_arrow(
        &vault,
        "arr_tentative_sup",
        "canon_alt",
        "canon_v2",
        ArrowRole::Associative,
        ArrowType::Supersedes,
        &bot,
        ArrowStatus::Proposed,
        Some("tentative pivot toward coupled oscillators"),
        now - 1_000_000,
    );

    // 2. Readable bot roadmap synthesis blocks (plus exact duplicate) and a `compilation.distills`
    //    cache node that must stay excluded from `working_syntheses` and `live_canon`.
    add_node_with_meta(
        &vault,
        "bot_roadmap",
        NodeKind::Block,
        &bot,
        None,
        "Inverted Frontier Stack roadmap for helical rope state gating experiments and benchmarks.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Inverted-Frontier-Stack.md"})),
        now - 2_000_000,
    );
    add_node_with_meta(
        &vault,
        "bot_roadmap_dup",
        NodeKind::Block,
        &bot,
        None,
        "  Inverted Frontier Stack roadmap for helical rope state gating experiments and benchmarks. ",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Inverted-Frontier-Stack-copy.md"})),
        now - 1_900_000,
    );
    add_node_with_meta(
        &vault,
        "distill_cache",
        NodeKind::Block,
        &bot,
        None,
        "Cached distillation summary of helical rope state gating.",
        Visibility::Staged,
        None,
        now - 1_500_000,
    );
    add_arrow(
        &vault,
        "arr_distill",
        "distill_cache",
        "canon_v2",
        ArrowRole::Compilation,
        ArrowType::Distills,
        &bot,
        ArrowStatus::Proposed,
        Some("watermarked cache"),
        now - 1_500_000,
    );

    // 3. Human `TurnUser` prompts:
    //    - `turn_early_lex`: early lexical match
    //    - `turn_mid_vec_only`: mid-timeline semantic/vector-only match (zero substring overlap!)
    //    - `turn_late_dup_a` / `turn_late_dup_b`: whitespace-variant duplicate captures in same session
    //    - `turn_echo_session`: current-session prompt excluded via `exclude_session_id`
    //    - `turn_echo_recent_query`: 3s-old identical-query prompt excluded without session_id
    add_node_with_meta(
        &vault,
        "turn_early_lex",
        NodeKind::TurnUser,
        &root,
        None,
        "First question on helical rope state gating and phase stability.",
        Visibility::Public,
        Some(json!({"session_id": "sess-old-1"})),
        now - 8_000_000,
    );
    add_node_with_meta(
        &vault,
        "turn_mid_vec_only",
        NodeKind::TurnUser,
        &root,
        None,
        "Considering orthogonal bivector rotations inside recurrent attention layers.",
        Visibility::Public,
        Some(json!({"session_id": "sess-old-2"})),
        now - 4_000_000,
    );
    vault
        .upsert_embedding("turn_mid_vec_only", &hash_embedding_384(query))
        .expect("attach query-aligned vector for semantic-only prompt recall");
    add_node_with_meta(
        &vault,
        "turn_late_dup_a",
        NodeKind::TurnUser,
        &root,
        None,
        "Testing helical rope state gating convergence across long horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-old-3"})),
        now - 2_000_000,
    );
    add_node_with_meta(
        &vault,
        "turn_late_dup_b",
        NodeKind::TurnUser,
        &root,
        None,
        "  Testing   helical rope state gating convergence across long horizons. ",
        Visibility::Public,
        Some(json!({"session_id": "sess-old-3"})),
        now - 1_999_000,
    );
    add_node_with_meta(
        &vault,
        "turn_echo_session",
        NodeKind::TurnUser,
        &root,
        None,
        "Earlier turn in current session about helical rope state gating.",
        Visibility::Public,
        Some(json!({"session_id": "sess-current"})),
        now - 500_000,
    );
    add_node_with_meta(
        &vault,
        "turn_echo_recent_query",
        NodeKind::TurnUser,
        &root,
        None,
        "  Helical   Rope State Gating ",
        Visibility::Public,
        None,
        now - 3_000,
    );

    // 4. `vault_only` traps across block, bot synthesis, turn_user, and proposed supersedes arrow.
    add_node_with_meta(
        &vault,
        "vo_secret_block",
        NodeKind::Block,
        &root,
        None,
        "VaultOnly secret helical rope state gating benchmark key.",
        Visibility::VaultOnly,
        None,
        now - 3_000_000,
    );
    add_node_with_meta(
        &vault,
        "vo_secret_bot",
        NodeKind::Block,
        &bot,
        None,
        "VaultOnly bot roadmap on helical rope state gating.",
        Visibility::VaultOnly,
        Some(json!({"source_ref": "obsidian:Secret-Roadmap.md"})),
        now - 2_500_000,
    );
    add_node_with_meta(
        &vault,
        "vo_secret_turn",
        NodeKind::TurnUser,
        &root,
        None,
        "VaultOnly private prompt on helical rope state gating.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret"})),
        now - 2_200_000,
    );
    add_arrow(
        &vault,
        "arr_vo_sup",
        "vo_secret_block",
        "canon_v2",
        ArrowRole::Associative,
        ArrowType::Supersedes,
        &root,
        ArrowStatus::Proposed,
        Some("secret proposed pivot"),
        now - 2_100_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Lineage),
            as_of: Some(now),
            max_canon: Some(10),
            exclude_session_id: Some("sess-current".into()),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief lineage");

    assert!(!brief.abstained);
    assert_eq!(brief.lens, "lineage");

    // Self-echo suppression in BOTH `live_canon` and `prompt_quotes`.
    for echo_id in ["turn_echo_session", "turn_echo_recent_query"] {
        assert!(
            brief.live_canon.iter().all(|c| c.node_id != echo_id),
            "self-echo `{echo_id}` must not enter live_canon: {:?}",
            brief.live_canon
        );
        assert!(
            brief.prompt_quotes.iter().all(|p| p.node_id != echo_id),
            "self-echo `{echo_id}` must not enter prompt_quotes: {:?}",
            brief.prompt_quotes
        );
    }

    // Deduplication of duplicate `TurnUser` captures in `live_canon` and `prompt_quotes`.
    let dup_canon_cnt = brief
        .live_canon
        .iter()
        .filter(|c| c.node_id == "turn_late_dup_a" || c.node_id == "turn_late_dup_b")
        .count();
    assert!(
        dup_canon_cnt <= 1,
        "duplicate TurnUser captures must be deduplicated in live_canon (got {dup_canon_cnt})"
    );
    let dup_prompt_cnt = brief
        .prompt_quotes
        .iter()
        .filter(|p| p.node_id == "turn_late_dup_a" || p.node_id == "turn_late_dup_b")
        .count();
    assert_eq!(
        dup_prompt_cnt, 1,
        "duplicate TurnUser captures must collapse to exactly 1 entry in prompt_quotes: {:?}",
        brief.prompt_quotes
    );

    // Hybrid semantic/vector + lexical recall AND chronological ordering under `lens = "lineage"`.
    let pq_ids: Vec<&str> = brief
        .prompt_quotes
        .iter()
        .map(|p| p.node_id.as_str())
        .collect();
    assert!(
        pq_ids.contains(&"turn_early_lex"),
        "expected lexical prompt `turn_early_lex` in prompt_quotes: {pq_ids:?}"
    );
    assert!(
        pq_ids.contains(&"turn_mid_vec_only"),
        "expected vector-only prompt `turn_mid_vec_only` in prompt_quotes: {pq_ids:?}"
    );
    assert!(
        brief
            .prompt_quotes
            .windows(2)
            .all(|w| w[0].created_at <= w[1].created_at),
        "lineage lens must order prompt_quotes chronologically: {:?}",
        brief.prompt_quotes
    );
    let early_pos = pq_ids
        .iter()
        .position(|&id| id == "turn_early_lex")
        .unwrap();
    let mid_pos = pq_ids
        .iter()
        .position(|&id| id == "turn_mid_vec_only")
        .unwrap();
    let late_pos = pq_ids
        .iter()
        .position(|&id| id == "turn_late_dup_a" || id == "turn_late_dup_b")
        .unwrap();
    assert!(
        early_pos < mid_pos && mid_pos < late_pos,
        "expected chronological order early < mid < late, got: {pq_ids:?}"
    );

    // `working_syntheses`: surfaces deduplicated bot roadmap with `source_ref` without leaking
    // into human `live_canon` and without including `compilation.distills` cache nodes.
    assert!(
        brief.live_canon.iter().all(|c| c.node_id != "bot_roadmap"
            && c.node_id != "bot_roadmap_dup"
            && c.node_id != "distill_cache"),
        "bot roadmap and distill cache must never enter human live_canon"
    );
    let roadmap_hits: Vec<_> = brief
        .working_syntheses
        .iter()
        .filter(|s| s.node_id == "bot_roadmap" || s.node_id == "bot_roadmap_dup")
        .collect();
    assert_eq!(
        roadmap_hits.len(),
        1,
        "duplicate bot roadmaps must deduplicate to 1 working_syntheses entry: {:?}",
        brief.working_syntheses
    );
    assert_eq!(roadmap_hits[0].author_role, AuthorRole::Bot);
    assert_eq!(roadmap_hits[0].provenance_role, "bot");
    assert!(
        roadmap_hits[0]
            .source_ref
            .as_deref()
            .is_some_and(|s| s.starts_with("obsidian:Inverted-Frontier-Stack")),
        "expected source_ref on working_syntheses item: {:?}",
        roadmap_hits[0]
    );
    assert!(
        brief
            .working_syntheses
            .iter()
            .all(|s| s.node_id != "distill_cache"),
        "compilation.distills cache must never appear in working_syntheses"
    );

    // `pivot_trail` stays canon-only while `tentative_pivots` surfaces active proposed supersedes.
    assert!(
        brief.live_canon.iter().any(|c| c.node_id == "canon_v2"),
        "proposed supersedes must never erase human canon_v2 from live_canon"
    );
    assert!(
        brief.live_canon.iter().all(|c| c.node_id != "canon_v1"),
        "canon-superseded canon_v1 must fold out of live_canon"
    );
    assert_eq!(
        brief
            .pivot_trail
            .iter()
            .map(|p| p.arrow_id.as_str())
            .collect::<Vec<_>>(),
        vec!["arr_canon_sup"],
        "pivot_trail must remain strictly canon-only: {:?}",
        brief.pivot_trail
    );
    let tent = brief
        .tentative_pivots
        .iter()
        .find(|p| p.arrow_id == "arr_tentative_sup")
        .expect("tentative_pivots must surface active proposed supersedes arrow");
    assert_eq!(tent.newer_node_id, "canon_alt");
    assert_eq!(tent.superseded_node_id, "canon_v2");
    assert!(
        tent.gloss_summary
            .as_deref()
            .is_some_and(|s| s.contains("coupled oscillators")),
        "tentative_pivots should fall back to arrow rationale when no trace_gloss exists: {tent:?}"
    );
    assert!(
        brief
            .tentative_pivots
            .iter()
            .all(|p| p.arrow_id != "arr_vo_sup"),
        "proposed supersedes touching vault_only node must never leak into tentative_pivots"
    );

    // Strict fail-closed `vault_only` check across the entire serialized brief payload.
    let serialized = serde_json::to_string(&brief).expect("serialize TopicBrief");
    for forbidden in [
        "vo_secret_block",
        "vo_secret_bot",
        "vo_secret_turn",
        "arr_vo_sup",
        "VaultOnly",
        "Secret-Roadmap",
        "secret proposed pivot",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "TopicBrief leaked vault_only token `{forbidden}` in JSON: {serialized}"
        );
    }
}

#[test]
fn autowire_refuses_stopword_memes_and_wires_domain_memes_onto_turn_user() {
    // 1. Direct unit check of the deterministic stopword / generic / opaque-filename guard.
    for junk in [
        "how",
        "#note",
        "notes",
        "if",
        "is",
        "todo",
        "status",
        "question",
        "how to",
        "how-to",
        "#how-to",
        "to-do",
        "#to-do",
        "in-the",
        "#in-the",
        "chat turn",
        "chat-turn",
        "user prompt",
        "user_prompt",
        "2026-12-20-state-gated-rope",
    ] {
        assert!(
            is_stopword_meme_label(junk),
            "expected `{junk}` to be rejected as stopword/generic/filename meme"
        );
    }
    for valid in ["helical rope", "state-gated rope", "epistemic-friction"] {
        assert!(
            !is_stopword_meme_label(valid),
            "expected domain meme `{valid}` to pass stopword guard"
        );
    }

    // 2. End-to-end `autowire_node` check against pre-existing canon `#meme` hubs (`canon_count >= 2`).
    let vault = open_mem(ENTROPY_B);
    let root = vault.root_actor().unwrap().pubkey;
    let base_ts = 1_760_100_000_000_i64;

    add_node_with_meta(
        &vault,
        "m_how",
        NodeKind::Meme,
        &root,
        None,
        "how",
        Visibility::Public,
        None,
        base_ts,
    );
    add_node_with_meta(
        &vault,
        "m_note",
        NodeKind::Meme,
        &root,
        None,
        "note",
        Visibility::Public,
        None,
        base_ts + 1,
    );
    add_node_with_meta(
        &vault,
        "m_filename",
        NodeKind::Meme,
        &root,
        None,
        "2026-12-20-state-gated-rope",
        Visibility::Public,
        None,
        base_ts + 2,
    );
    add_node_with_meta(
        &vault,
        "m_helical",
        NodeKind::Meme,
        &root,
        None,
        "helical rope",
        Visibility::Public,
        None,
        base_ts + 3,
    );

    for (idx, bid) in ["b1", "b2"].iter().enumerate() {
        let ts = base_ts + 100 + idx as i64;
        add_node_with_meta(
            &vault,
            bid,
            NodeKind::Block,
            &root,
            None,
            &format!("Reference note {idx} establishing canon memes."),
            Visibility::Public,
            None,
            ts,
        );
        for (m_idx, mid) in ["m_how", "m_note", "m_filename", "m_helical"]
            .iter()
            .enumerate()
        {
            add_arrow(
                &vault,
                &format!("a_{bid}_{m_idx}"),
                bid,
                mid,
                ArrowRole::Associative,
                ArrowType::TaggedWith,
                &root,
                ArrowStatus::Canon,
                None,
                ts + m_idx as i64,
            );
        }
    }

    add_node_with_meta(
        &vault,
        "u_prompt",
        NodeKind::TurnUser,
        &root,
        None,
        "Note how helical rope coupling behaves in 2026-12-20-state-gated-rope runs.",
        Visibility::Public,
        Some(json!({"session_id": "sess-autowire"})),
        base_ts + 500,
    );

    let report = vault.autowire_node("u_prompt").expect("autowire turn_user");
    assert_eq!(
        report.created_arrows, 1,
        "only the real domain meme `helical rope` should auto-wire onto u_prompt: {report:?}"
    );

    let wired_targets: Vec<String> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.source_id == "u_prompt" && a.arrow_type == ArrowType::TaggedWith)
        .map(|a| a.target_id)
        .collect();
    assert_eq!(wired_targets, vec!["m_helical".to_owned()]);

    // 3. Batch `compile_ontology` live-cache promotion must also refuse newly promoted `#how`
    //    while promoting a fresh domain `#phase_coupling` tag onto a subsequent `turn_user`.
    add_node_with_meta(
        &vault,
        "batch_b1",
        NodeKind::Block,
        &root,
        None,
        "Exploring #how and #phase_coupling dynamics.",
        Visibility::Public,
        None,
        base_ts + 600,
    );
    add_node_with_meta(
        &vault,
        "batch_b2",
        NodeKind::Block,
        &root,
        None,
        "Re-examining #how and #phase_coupling stability.",
        Visibility::Public,
        None,
        base_ts + 601,
    );
    add_node_with_meta(
        &vault,
        "batch_u3",
        NodeKind::TurnUser,
        &root,
        None,
        "How does phase coupling interact with helical rope?",
        Visibility::Public,
        None,
        base_ts + 602,
    );

    vault
        .compile_ontology(CompileOntologyRequest::default())
        .expect("compile_ontology batch");

    let batch_u3_targets: Vec<String> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.source_id == "batch_u3" && a.arrow_type == ArrowType::TaggedWith)
        .map(|a| a.target_id)
        .collect();
    assert!(
        !batch_u3_targets.contains(&"m_how".to_owned()),
        "batch autowire must never stem-tag `batch_u3` with stopword `#how`: {batch_u3_targets:?}"
    );
    assert!(
        batch_u3_targets.contains(&"m_helical".to_owned()),
        "batch autowire must stem-tag `batch_u3` with `helical rope`: {batch_u3_targets:?}"
    );
    let phase_meme_id = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.kind == NodeKind::Meme && n.content == "phase coupling")
        .map(|n| n.id)
        .expect("phase coupling meme minted");
    assert!(
        batch_u3_targets.contains(&phase_meme_id),
        "batch autowire must stem-tag `batch_u3` with newly promoted `phase coupling`: {batch_u3_targets:?}"
    );
}

#[test]
fn logician_detects_ten_hour_cross_session_overlap_and_skips_exact_duplicates() {
    let one_hour_ms: i64 = 60 * 60 * 1_000;
    let now = now_ms();

    // Part A: 10-hour cross-session semantic overlap across two 0-degree dark-matter `TurnUser`
    // nodes in distinct sessions triggers Logician (zero-LLM, deterministic `rng_seed`), while a
    // `vault_only` node with overlapping text is never surfaced.
    let vault = open_mem(ENTROPY_C);
    let root = vault.root_actor().unwrap().pubkey;
    add_node_with_meta(
        &vault,
        "u_sess_a",
        NodeKind::TurnUser,
        &root,
        None,
        "Helical rope phase coupling across attention heads stabilizes recurrent state gating under long context horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-alpha"})),
        now - 12 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "u_sess_b",
        NodeKind::TurnUser,
        &root,
        None,
        "Helical rope phase coupling across attention heads destabilizes recurrent state gating unless decay gates clamp norm.",
        Visibility::Public,
        Some(json!({"session_id": "sess-beta"})),
        now - 2 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "u_vault_only",
        NodeKind::TurnUser,
        &root,
        None,
        "Helical rope phase coupling across attention heads secret vault_only experiment notes.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret"})),
        now - one_hour_ms,
    );

    let report = vault
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(4),
            max_findings: Some(4),
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .expect("run logician crawler");

    assert!(
        report.total_findings_emitted >= 1,
        "Logician must detect 10-hour cross-session overlap on recent TurnUser nodes: {report:?}"
    );
    let logician_rep = &report.species_reports[0];
    let shift_finding = logician_rep
        .findings
        .iter()
        .find(|f| {
            f.finding_kind == FindingKind::LogicIssue
                && f.anchor_ids.iter().any(|id| id == "u_sess_a")
                && f.anchor_ids.iter().any(|id| id == "u_sess_b")
        })
        .unwrap_or_else(|| {
            panic!(
                "expected LogicIssue anchored to both u_sess_a and u_sess_b, got: {:?}",
                logician_rep.findings
            )
        });
    assert!(
        shift_finding.summary.contains("Cross-session"),
        "expected cross-session summary label, got: {}",
        shift_finding.summary
    );

    let inbox = vault
        .list_subconscious_inbox(ListSubconsciousInboxRequest::default())
        .unwrap();
    assert!(
        inbox
            .items
            .iter()
            .all(|i| i.anchor_id != "u_vault_only" && !i.summary.contains("vault_only")),
        "vault_only node must never leak into subconscious inbox: {:?}",
        inbox.items
    );

    // Part B: Identical-content duplicate across two distinct sessions (10 hours apart) must be
    // skipped by Logician so duplicate captures never emit false-positive shift findings.
    let vault_dup = open_mem(ENTROPY_D);
    let root_dup = vault_dup.root_actor().unwrap().pubkey;
    add_node_with_meta(
        &vault_dup,
        "dup_a",
        NodeKind::TurnUser,
        &root_dup,
        None,
        "Helical rope phase coupling across attention heads stabilizes recurrent state gating under long context horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-dup-1"})),
        now - 12 * one_hour_ms,
    );
    add_node_with_meta(
        &vault_dup,
        "dup_b",
        NodeKind::TurnUser,
        &root_dup,
        None,
        "  Helical   rope phase coupling across attention heads stabilizes recurrent state gating under long context horizons. ",
        Visibility::Public,
        Some(json!({"session_id": "sess-dup-2"})),
        now - 2 * one_hour_ms,
    );

    let report_dup = vault_dup
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(4),
            max_findings: Some(4),
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .expect("run logician on duplicate captures");
    assert!(
        report_dup.species_reports[0].steps_executed >= 1,
        "Logician must still inspect recent dark-matter TurnUser nodes: {report_dup:?}"
    );
    assert_eq!(
        report_dup.total_findings_emitted, 0,
        "identical-content duplicate captures across sessions must NOT trigger shift findings: {report_dup:?}"
    );

    // Part C: Non-identical prompts 10 hours apart in the SAME session must NOT trigger the
    // 1-hour cross-session rule (they remain below the 7-day cross-epoch threshold).
    let vault_same = open_mem(ENTROPY_E);
    let root_same = vault_same.root_actor().unwrap().pubkey;
    add_node_with_meta(
        &vault_same,
        "same_a",
        NodeKind::TurnUser,
        &root_same,
        None,
        "Helical rope phase coupling across attention heads stabilizes recurrent state gating under long context horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-shared"})),
        now - 12 * one_hour_ms,
    );
    add_node_with_meta(
        &vault_same,
        "same_b",
        NodeKind::TurnUser,
        &root_same,
        None,
        "Helical rope phase coupling across attention heads destabilizes recurrent state gating unless decay gates clamp norm.",
        Visibility::Public,
        Some(json!({"session_id": "sess-shared"})),
        now - 2 * one_hour_ms,
    );

    let report_same = vault_same
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(4),
            max_findings: Some(4),
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .expect("run logician on same-session pair");
    assert!(
        report_same.species_reports[0].steps_executed >= 1,
        "Logician must inspect recent same-session TurnUser nodes: {report_same:?}"
    );
    assert_eq!(
        report_same.total_findings_emitted, 0,
        "same-session pair < 7d apart must NOT trigger cross-session shift finding: {report_same:?}"
    );
}

#[test]
fn topic_brief_exclude_session_prevents_crowding_and_rejects_negative_as_of() {
    let vault = open_mem(ENTROPY_F);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:roadmap-bot")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_200_000_000;
    let query = "bifurcated phase gating architecture";

    assert!(
        vault
            .get_topic_brief(TopicBriefRequest {
                query: query.into(),
                as_of: Some(-1),
                ..TopicBriefRequest::default()
            })
            .is_err(),
        "negative as_of must be rejected by get_topic_brief"
    );

    add_node_with_meta(
        &vault,
        "turn_hist_1",
        NodeKind::TurnUser,
        &root,
        None,
        "Older note exploring bifurcated phase gating architecture for recurrent state blocks.",
        Visibility::Public,
        Some(json!({"session_id": "sess-history-1"})),
        now - 20_000_000,
    );
    add_node_with_meta(
        &vault,
        "turn_hist_2",
        NodeKind::TurnUser,
        &root,
        None,
        "Follow-up exploring bifurcated phase gating architecture under long rollouts.",
        Visibility::Public,
        Some(json!({"session_id": "sess-history-2"})),
        now - 10_000_000,
    );
    add_node_with_meta(
        &vault,
        "bot_hist_roadmap",
        NodeKind::Block,
        &bot,
        None,
        "Roadmap for bifurcated phase gating architecture ablations and benchmark milestones.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Phase-Gating-Roadmap.md"})),
        now - 15_000_000,
    );

    // Insert 20 recent distinct turns in the excluded active session on the exact same query.
    for i in 0..20 {
        add_node_with_meta(
            &vault,
            &format!("active_turn_{i:02}"),
            NodeKind::TurnUser,
            &root,
            None,
            &format!(
                "Active session turn {i} discussing bifurcated phase gating architecture details."
            ),
            Visibility::Public,
            Some(json!({"session_id": "sess-active"})),
            now - 500_000 + (i as i64) * 1_000,
        );
    }

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Lineage),
            as_of: Some(now),
            exclude_session_id: Some("sess-active".into()),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with 20 excluded active-session turns");

    assert!(!brief.abstained);
    assert!(
        brief
            .prompt_quotes
            .iter()
            .any(|p| p.node_id == "turn_hist_1")
            && brief
                .prompt_quotes
                .iter()
                .any(|p| p.node_id == "turn_hist_2"),
        "20 excluded active-session turns must not crowd out historical TurnUser quotes: {:?}",
        brief.prompt_quotes
    );
    assert!(
        brief
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_hist_roadmap"),
        "20 excluded active-session turns must not crowd out historical working_syntheses: {:?}",
        brief.working_syntheses
    );
    assert!(
        brief
            .prompt_quotes
            .iter()
            .all(|p| !p.node_id.starts_with("active_turn_"))
            && brief
                .live_canon
                .iter()
                .all(|c| !c.node_id.starts_with("active_turn_")),
        "excluded active-session turns must never appear in prompt_quotes or live_canon"
    );
}

#[test]
fn topic_brief_working_syntheses_survives_26_human_blocks_and_zero_arrow_rank_13_to_16() {
    let vault = open_mem(ENTROPY_G);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:roadmap-bot")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_300_000_000;
    let query = "helical phase resonance";

    // 13 high-scoring human blocks occupy search ranks #1..#13 (top 12 become seed_ids).
    for i in 0..13 {
        add_node_with_meta(
            &vault,
            &format!("human_{i:02}"),
            NodeKind::Block,
            &root,
            None,
            &format!("Helical phase resonance theorem {i:02}: helical phase resonance proof."),
            Visibility::Public,
            None,
            now - 10_000_000 + (i as i64) * 1_000,
        );
    }
    add_arrow(
        &vault,
        "arr_h12_h00",
        "human_12",
        "human_00",
        ArrowRole::Associative,
        ArrowType::Supports,
        &root,
        ArrowStatus::Canon,
        None,
        now - 9_500_000,
    );

    // 13 additional human blocks (total 26 > 24!) linked into the topic graph via `Supports`
    // arrows so `raw_ranked` holds all 26 human blocks above `bot_linked_low`.
    for i in 13..26 {
        add_node_with_meta(
            &vault,
            &format!("human_{i:02}"),
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Secondary commentary {i:02} examining helical resonance in extended coupled state-space experiments with long horizon calibration diagnostics and archival benchmark footnotes."
            ),
            Visibility::Public,
            None,
            now - 8_000_000 + (i as i64) * 1_000,
        );
        let target = if i == 25 {
            "human_01".to_owned()
        } else {
            format!("human_{:02}", i - 13)
        };
        add_arrow(
            &vault,
            &format!("arr_h{i:02}"),
            &format!("human_{i:02}"),
            &target,
            ArrowRole::Associative,
            ArrowType::Supports,
            &root,
            ArrowStatus::Canon,
            None,
            now - 7_500_000 + (i as i64) * 1_000,
        );
    }

    // 0-arrow bot roadmap block matching all 3 query terms once -> ranks #14 in `search.items`
    // (outside top-12 `seed_ids` and absent from `topic_core_ids`).
    add_node_with_meta(
        &vault,
        "bot_zero_arrow",
        NodeKind::Block,
        &bot,
        None,
        "Roadmap notes on helical phase resonance experiments, benchmarks, ablation tables, and milestone tracking.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Helical-Roadmap.md"})),
        now - 5_000_000,
    );

    // 2-hop bot synthesis block with lower PPR mass than all 26 human blocks (tests non-starvation
    // past the old 24-item cap across human blocks).
    add_node_with_meta(
        &vault,
        "bot_linked_low",
        NodeKind::Block,
        &bot,
        None,
        "Working synthesis appendix on coupled resonator experiments.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Resonator-Appendix.md"})),
        now - 4_000_000,
    );
    add_arrow(
        &vault,
        "arr_bot_linked",
        "bot_linked_low",
        "human_24",
        ArrowRole::Associative,
        ArrowType::Supports,
        &bot,
        ArrowStatus::Proposed,
        None,
        now - 4_000_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            as_of: Some(now),
            max_canon: Some(10),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with 26 human blocks + 0-arrow bot roadmap");

    assert!(!brief.abstained);
    assert!(
        brief
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_zero_arrow"),
        "0-arrow bot roadmap at search rank #13..#16 must surface in working_syntheses: {:?}",
        brief.working_syntheses
    );
    assert!(
        brief
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_linked_low"),
        "bot synthesis ranked below 26 human blocks must not be starved from working_syntheses: {:?}",
        brief.working_syntheses
    );
    assert!(
        brief
            .live_canon
            .iter()
            .all(|c| c.node_id != "bot_zero_arrow" && c.node_id != "bot_linked_low"),
        "bot syntheses must never leak into human live_canon"
    );
}

#[test]
fn topic_brief_subconscious_inbox_surfaces_turn_user_logician_finding_and_tracks_watermark() {
    let one_hour_ms: i64 = 60 * 60 * 1_000;
    let now = now_ms();
    let vault = open_mem(ENTROPY_H);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:distiller")
        .unwrap()
        .pubkey;

    add_node_with_meta(
        &vault,
        "u_shift_a",
        NodeKind::TurnUser,
        &root,
        None,
        "Helical rope phase coupling across attention heads stabilizes recurrent state gating under long context horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-wm-a"})),
        now - 12 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "u_shift_b",
        NodeKind::TurnUser,
        &root,
        None,
        "Helical rope phase coupling across attention heads destabilizes recurrent state gating unless decay gates clamp norm.",
        Visibility::Public,
        Some(json!({"session_id": "sess-wm-b"})),
        now - 2 * one_hour_ms,
    );

    let crawl = vault
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(4),
            max_findings: Some(4),
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .expect("run logician on TurnUser pair");
    let finding_node_id = crawl.species_reports[0]
        .findings
        .iter()
        .find(|f| {
            f.finding_kind == FindingKind::LogicIssue
                && f.anchor_ids.iter().any(|id| id == "u_shift_a")
                && f.anchor_ids.iter().any(|id| id == "u_shift_b")
        })
        .and_then(|f| f.finding_node_id.clone())
        .expect("logician finding anchored to TurnUser pair");

    // Add a higher-scoring human canon block so `max_canon: Some(1)` keeps `u_shift_a`/`u_shift_b`
    // out of `live_canon` and strictly in `prompt_quotes`.
    add_node_with_meta(
        &vault,
        "canon_block_1",
        NodeKind::Block,
        &root,
        None,
        "Helical rope phase coupling canonical thesis: helical rope phase coupling.",
        Visibility::Public,
        None,
        now - 1_000_000,
    );

    let as_of = now + 60_000;
    let brief1 = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical rope phase coupling".into(),
            max_canon: Some(1),
            as_of: Some(as_of),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with TurnUser finding");

    assert_eq!(
        brief1
            .live_canon
            .iter()
            .map(|c| c.node_id.as_str())
            .collect::<Vec<_>>(),
        vec!["canon_block_1"],
        "live_canon should contain only canon_block_1 under max_canon=1"
    );
    assert!(
        brief1
            .prompt_quotes
            .iter()
            .any(|p| p.node_id == "u_shift_a" || p.node_id == "u_shift_b"),
        "TurnUser nodes must appear in prompt_quotes: {:?}",
        brief1.prompt_quotes
    );
    assert!(
        brief1
            .subconscious_inbox
            .iter()
            .any(|item| item.finding_node_id == finding_node_id),
        "Logician finding anchored to a TurnUser in prompt_quotes must surface in TopicBrief.subconscious_inbox: {:?}",
        brief1.subconscious_inbox
    );

    // Attaching a `compilation.distills` cached distillation must NOT mutate `subgraph_watermark`.
    add_node_with_meta(
        &vault,
        "distill_wm",
        NodeKind::Block,
        &bot,
        None,
        "Cached distillation matching exact brief watermark.",
        Visibility::Staged,
        Some(json!({"subgraph_watermark": brief1.subgraph_watermark})),
        now + 5_000,
    );
    add_arrow(
        &vault,
        "arr_distill_wm",
        "distill_wm",
        "canon_block_1",
        ArrowRole::Compilation,
        ArrowType::Distills,
        &bot,
        ArrowStatus::Proposed,
        Some("watermarked summary"),
        now + 5_000,
    );

    let brief2 = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical rope phase coupling".into(),
            max_canon: Some(1),
            as_of: Some(as_of),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with cached distillation");
    assert_eq!(brief2.subgraph_watermark, brief1.subgraph_watermark);
    assert_eq!(
        brief2
            .cached_distillation
            .as_ref()
            .map(|d| d.node_id.as_str()),
        Some("distill_wm")
    );

    // Adding a new `working_syntheses` block must mutate `subgraph_watermark` and invalidate cache.
    add_node_with_meta(
        &vault,
        "bot_synth_new",
        NodeKind::Block,
        &bot,
        None,
        "Helical rope phase coupling benchmark synthesis roadmap.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian:Helical-Bench.md"})),
        now + 10_000,
    );
    let brief3 = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical rope phase coupling".into(),
            max_canon: Some(1),
            as_of: Some(as_of),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief after new working synthesis");
    assert!(
        brief3
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_synth_new"),
        "expected bot_synth_new in working_syntheses"
    );
    assert_ne!(brief3.subgraph_watermark, brief1.subgraph_watermark);
    assert!(brief3.cached_distillation.is_none());

    // Adding a new `tentative_pivots` proposed supersedes arrow must also mutate `subgraph_watermark`.
    add_node_with_meta(
        &vault,
        "canon_tent",
        NodeKind::Block,
        &root,
        None,
        "Tentative helical rope phase coupling formulation.",
        Visibility::Public,
        None,
        now + 15_000,
    );
    add_arrow(
        &vault,
        "arr_tent_wm",
        "canon_tent",
        "canon_block_1",
        ArrowRole::Associative,
        ArrowType::Supersedes,
        &bot,
        ArrowStatus::Proposed,
        Some("tentative update"),
        now + 15_000,
    );
    let brief4 = vault
        .get_topic_brief(TopicBriefRequest {
            query: "helical rope phase coupling".into(),
            max_canon: Some(1),
            as_of: Some(as_of),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief after new tentative pivot");
    assert!(
        brief4
            .tentative_pivots
            .iter()
            .any(|p| p.arrow_id == "arr_tent_wm"),
        "expected arr_tent_wm in tentative_pivots"
    );
    assert_ne!(brief4.subgraph_watermark, brief3.subgraph_watermark);
}

#[test]
fn logician_labels_distinct_doc_overlap_as_cross_document_and_compares_full_excerpts() {
    let one_hour_ms: i64 = 60 * 60 * 1_000;
    let now = now_ms();
    let vault = open_mem(ENTROPY_I);
    let root = vault.root_actor().unwrap().pubkey;

    let preamble = "Helical rope phase coupling across attention heads governs recurrent state gating stability across extended sequence horizons.";
    let doc_a_text =
        format!("{preamble} Empirical runs confirm bounded norms without adaptive clamping.");
    let doc_b_text =
        format!("{preamble} Recent experiments reveal norm divergence unless decay gates clamp.");
    assert_eq!(
        &doc_a_text[..120],
        &doc_b_text[..120],
        "test fixture requires an identical >120-char shared preamble"
    );

    add_node_with_meta(
        &vault,
        "doc_a",
        NodeKind::Block,
        &root,
        None,
        &doc_a_text,
        Visibility::Public,
        None,
        now - 10 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "doc_b",
        NodeKind::Block,
        &root,
        None,
        &doc_b_text,
        Visibility::Public,
        None,
        now - 2 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "m_doc_a",
        NodeKind::Meme,
        &root,
        None,
        "alpha ledger",
        Visibility::Public,
        None,
        now - 10 * one_hour_ms,
    );
    add_node_with_meta(
        &vault,
        "m_doc_b",
        NodeKind::Meme,
        &root,
        None,
        "beta ledger",
        Visibility::Public,
        None,
        now - 2 * one_hour_ms,
    );
    add_arrow(
        &vault,
        "arr_doc_a_meme",
        "doc_a",
        "m_doc_a",
        ArrowRole::Associative,
        ArrowType::TaggedWith,
        &root,
        ArrowStatus::Canon,
        None,
        now - 10 * one_hour_ms,
    );
    add_arrow(
        &vault,
        "arr_doc_b_meme",
        "doc_b",
        "m_doc_b",
        ArrowRole::Associative,
        ArrowType::TaggedWith,
        &root,
        ArrowStatus::Canon,
        None,
        now - 2 * one_hour_ms,
    );

    let report = vault
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(6),
            max_findings: Some(4),
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .expect("run logician on distinct documents");

    let logician_rep = &report.species_reports[0];
    let doc_finding = logician_rep
        .findings
        .iter()
        .find(|f| {
            f.finding_kind == FindingKind::LogicIssue
                && f.anchor_ids.iter().any(|id| id == "doc_a")
                && f.anchor_ids.iter().any(|id| id == "doc_b")
        })
        .unwrap_or_else(|| {
            panic!(
                "expected LogicIssue for distinct documents sharing >120-char preamble, got: {:?}",
                logician_rep.findings
            )
        });
    assert!(
        doc_finding.summary.contains("Cross-document"),
        "expected Cross-document summary label, got: {}",
        doc_finding.summary
    );
    assert!(
        !doc_finding.summary.contains("Cross-session"),
        "distinct-doc finding without session_id must not be labeled Cross-session: {}",
        doc_finding.summary
    );

    let inbox = vault
        .list_subconscious_inbox(ListSubconsciousInboxRequest::default())
        .unwrap();
    let inbox_item = inbox
        .items
        .iter()
        .find(|i| Some(i.finding_node_id.as_str()) == doc_finding.finding_node_id.as_deref())
        .expect("cross-document finding present in subconscious inbox");
    assert_eq!(
        inbox_item
            .suggested_edge
            .as_ref()
            .map(|e| e.rationale.as_str()),
        Some("link cross-document semantic evolution")
    );
}

#[test]
fn topic_brief_working_syntheses_per_document_diversity_and_rocchio_bot_block() {
    let vault = open_mem(ENTROPY_J);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:roadmap-bot")
        .unwrap()
        .pubkey;
    let unverified = vault
        .ensure_derived_actor(AuthorRole::ProxySim, "import:unverified")
        .unwrap()
        .pubkey;
    let model = "test-synth-rocchio-384";
    let now: i64 = 1_760_400_000_000;
    let query = "helical phase gating roadmap";

    // Geometry:
    //   query_vec      = [1.0,  0.0]
    //   seed_vec       = [0.6,  0.8]  -> query_cos = 0.60
    //   rocchio_vec    = normalize(0.5 * query_vec + 0.5 * seed_vec) = [0.8944, 0.4472]
    //   roadmap_vec    = [0.42, 0.907524] -> query_cos = 0.42 (>= 0.40), rocchio_cos = 0.7815 (>= 0.60)
    //   distractor_vec = [0.65, -0.759934] -> query_cos = 0.65 (outranks roadmap_vec in raw KNN),
    //                                         rocchio_cos = 0.2415 (< 0.55, rejected by Rocchio)
    //   vo_vec         = [0.95, 0.31225] -> query_cos = 0.95, rocchio_cos = 0.9893 (must never leak)
    let query_vec = unit_vec_2d(1.0, 0.0);
    let seed_vec = unit_vec_2d(0.6, 0.8);
    let roadmap_vec = unit_vec_2d(0.42, 0.907_524);
    let distractor_vec = unit_vec_2d(0.65, -0.759_934);
    let vo_vec = unit_vec_2d(0.95, 0.312_25);

    let embed_calls = Arc::new(AtomicUsize::new(0));
    vault.set_query_embedder(
        Some(Arc::new(FixedQueryEmbedder {
            model_name: model.to_owned(),
            query_vec,
            calls: Arc::clone(&embed_calls),
        })),
        false,
    );

    // 4 high-BM25 unverified blocks from `obsidian/a.md`.
    for i in 0..4 {
        let id = format!("a_block_{i}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &unverified,
            None,
            &format!(
                "Helical phase gating roadmap section {i}: helical phase gating benchmark note {i}."
            ),
            Visibility::Public,
            Some(json!({
                "source_ref": "obsidian/a.md",
                "provenance_role": "unverified",
                "provenance_label": "unverified import",
            })),
            now - 10_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &seed_vec, model)
            .expect("embed a.md block");
    }

    // 3 high-BM25 unverified blocks from `obsidian/b.md`.
    for i in 0..3 {
        let id = format!("b_block_{i}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &unverified,
            None,
            &format!(
                "Helical phase gating roadmap appendix {i}: helical phase gating ablation log {i}."
            ),
            Visibility::Public,
            Some(json!({
                "source_ref": "obsidian/b.md",
                "provenance_role": "unverified",
                "provenance_label": "unverified import",
            })),
            now - 9_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &seed_vec, model)
            .expect("embed b.md block");
    }

    // 20 human distractor blocks with higher raw query cosine (0.65 > 0.42) fill `block_search`
    // (limit 24) behind the 7 BM25 seeds so `bot_roadmap` is recalled exclusively via Rocchio.
    for i in 0..20 {
        let id = format!("distractor_{i:02}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Archival telemetry calibration record {i:02} measuring optical interferometer thermal drift."
            ),
            Visibility::Public,
            None,
            now - 8_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &distractor_vec, model)
            .expect("embed distractor block");
    }

    // Standalone `bot` roadmap block (zero lexical overlap, aligned with seed centroid via Rocchio).
    add_node_with_meta(
        &vault,
        "bot_roadmap",
        NodeKind::Block,
        &bot,
        None,
        "Standalone milestone synthesis covering bivector oscillator stability and long-context memory kernels.",
        Visibility::Public,
        None,
        now - 5_000_000,
    );
    vault
        .upsert_semantic_embedding("bot_roadmap", &roadmap_vec, model)
        .expect("embed standalone bot roadmap");

    // `vault_only` `bot` block with even higher cosine (0.95 query, 0.99 Rocchio) stored in
    // `nodes_semantic_vec` before tightening visibility to `vault_only`: must never leak.
    add_node_with_meta(
        &vault,
        "vo_bot_secret",
        NodeKind::Block,
        &bot,
        None,
        "VaultOnly confidential helical phase gating roadmap cipher token.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian/secret.md"})),
        now - 4_000_000,
    );
    vault
        .upsert_semantic_embedding("vo_bot_secret", &vo_vec, model)
        .expect("embed secret bot block before vault_only downgrade");
    vault
        .set_visibility("vo_bot_secret", Visibility::VaultOnly)
        .expect("mark vo_bot_secret vault_only");

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            as_of: Some(now),
            max_canon: Some(10),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with per-doc diversity cap and Rocchio bot block");

    assert!(!brief.abstained);
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        1,
        "EmbedderGate LRU cache must avoid extra embedder calls across search/block_search/Rocchio"
    );
    assert_eq!(
        brief.working_syntheses.len(),
        5,
        "expected 5 working_syntheses entries (2 a.md + 2 b.md + 1 bot_roadmap): {:?}",
        brief.working_syntheses
    );

    let a_count = brief
        .working_syntheses
        .iter()
        .filter(|s| s.source_ref.as_deref() == Some("obsidian/a.md"))
        .count();
    let b_count = brief
        .working_syntheses
        .iter()
        .filter(|s| s.source_ref.as_deref() == Some("obsidian/b.md"))
        .count();
    assert_eq!(
        a_count, 2,
        "obsidian/a.md must be capped at 2 working_syntheses slots: {:?}",
        brief.working_syntheses
    );
    assert_eq!(
        b_count, 2,
        "obsidian/b.md must be capped at 2 working_syntheses slots: {:?}",
        brief.working_syntheses
    );

    // Pass 1 must place top-1 from each distinct document (`a.md`, `b.md`, `bot_roadmap`) first.
    let first_three_docs: BTreeSet<String> = brief
        .working_syntheses
        .iter()
        .take(3)
        .map(|s| {
            s.source_ref
                .as_deref()
                .map(str::to_lowercase)
                .unwrap_or_else(|| s.node_id.clone())
        })
        .collect();
    assert_eq!(
        first_three_docs,
        BTreeSet::from([
            "obsidian/a.md".to_owned(),
            "obsidian/b.md".to_owned(),
            "bot_roadmap".to_owned(),
        ]),
        "Pass 1 must surface top-1 per distinct doc before Pass 2 backfills 2nd chunks: {:?}",
        brief.working_syntheses
    );

    let bot_item = brief
        .working_syntheses
        .iter()
        .find(|s| s.node_id == "bot_roadmap")
        .expect("standalone Rocchio-expanded bot_roadmap must surface in working_syntheses");
    assert_eq!(bot_item.author_role, AuthorRole::Bot);
    assert_eq!(bot_item.provenance_role, "bot");

    assert!(
        brief.live_canon.iter().all(|c| c.node_id != "bot_roadmap"
            && !c.node_id.starts_with("a_block_")
            && !c.node_id.starts_with("b_block_")),
        "bot and unverified blocks must never leak into human live_canon: {:?}",
        brief.live_canon
    );

    let serialized = serde_json::to_string(&brief).expect("serialize TopicBrief");
    for forbidden in [
        "vo_bot_secret",
        "VaultOnly",
        "cipher token",
        "obsidian/secret.md",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "TopicBrief leaked vault_only token `{forbidden}`: {serialized}"
        );
    }
}

#[test]
fn topic_brief_lineage_collapses_cross_session_broadcasts_and_includes_rocchio_turns() {
    let vault = open_mem(ENTROPY_K);
    let root = vault.root_actor().unwrap().pubkey;
    let model = "test-lineage-rocchio-384";
    let now: i64 = 1_760_500_000_000;
    let t_bcast = now - 5_000_000;
    let query = "symplectic phase gating drift";

    let query_vec = unit_vec_2d(1.0, 0.0);
    let seed_vec = unit_vec_2d(0.6, 0.8);
    let shift_vec = unit_vec_2d(0.42, 0.907_524);
    let distractor_vec = unit_vec_2d(0.65, -0.759_934);
    let vo_vec = unit_vec_2d(0.95, 0.312_25);

    let embed_calls = Arc::new(AtomicUsize::new(0));
    vault.set_query_embedder(
        Some(Arc::new(FixedQueryEmbedder {
            model_name: model.to_owned(),
            query_vec,
            calls: Arc::clone(&embed_calls),
        })),
        false,
    );

    // 3 human canon anchor blocks sharing `seed_vec` so top-5 distinct-scope Rocchio seeds are
    // strictly aligned with `seed_vec` (3 doc scopes + 2 turn sessions).
    for i in 0..3 {
        let id = format!("seed_doc_{i}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Symplectic phase gating drift thesis {i}: symplectic phase gating drift stability proof {i}."
            ),
            Visibility::Public,
            None,
            now - 8_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &seed_vec, model)
            .expect("embed seed_doc");
    }

    // Identical `TurnUser` prompt broadcast simultaneously across 3 sessions within 2 seconds;
    // `bcast_s2_traced` carries the richest trace & turn_index metadata.
    add_node_with_meta(
        &vault,
        "bcast_s1",
        NodeKind::TurnUser,
        &root,
        None,
        "Testing symplectic phase gating drift under long recurrent rollouts.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-fork-1",
            "turn_index": 0,
            "host": "antigravity",
            "source_ref": "antigravity",
        })),
        t_bcast,
    );
    add_node_with_meta(
        &vault,
        "bcast_s2_traced",
        NodeKind::TurnUser,
        &root,
        None,
        "  Testing   symplectic phase gating drift under long recurrent rollouts. ",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-fork-2",
            "turn_index": 14,
            "host": "antigravity",
            "source_ref": "antigravity:/brain/s2",
            "trace_root_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        })),
        t_bcast + 1_000,
    );
    add_node_with_meta(
        &vault,
        "bcast_s3",
        NodeKind::TurnUser,
        &root,
        None,
        "TESTING SYMPLECTIC PHASE GATING DRIFT UNDER LONG RECURRENT ROLLOUTS.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-fork-3",
            "turn_index": 0,
            "host": "antigravity",
            "source_ref": "antigravity",
        })),
        t_bcast + 2_000,
    );
    for id in ["bcast_s1", "bcast_s2_traced", "bcast_s3"] {
        vault
            .upsert_semantic_embedding(id, &seed_vec, model)
            .expect("embed broadcast turn");
    }
    // Link `bcast_s1` and `bcast_s3` via `Causal::RepliesTo` so `walk_arrows(lens: Lineage)` pulls
    // them into `live_canon`'s candidate pool, exercising `live_canon`'s `BroadcastDedupTracker`.
    add_arrow(
        &vault,
        "arr_bcast_1",
        "bcast_s1",
        "bcast_s2_traced",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        t_bcast + 2_500,
    );
    add_arrow(
        &vault,
        "arr_bcast_3",
        "bcast_s3",
        "bcast_s2_traced",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        t_bcast + 2_600,
    );

    // Distinct cross-session repeat 300s (> 120s) later: must be preserved!
    add_node_with_meta(
        &vault,
        "repeat_later",
        NodeKind::TurnUser,
        &root,
        None,
        "Testing symplectic phase gating drift under long recurrent rollouts.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-later-4",
            "turn_index": 5,
            "host": "antigravity",
        })),
        t_bcast + 300_000,
    );
    vault
        .upsert_semantic_embedding("repeat_later", &seed_vec, model)
        .expect("embed later repeat turn");

    // 24 distractor turns in distinct sessions with higher raw query cosine (0.65 > 0.42) fill
    // `turn_search` (limit 24) behind the 2 BM25 turns so the earlier/later shift turns are
    // recalled strictly via `Lineage` Rocchio expansion.
    for i in 0..24 {
        let id = format!("dist_turn_{i:02}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::TurnUser,
            &root,
            None,
            &format!("Calibration checklist item {i:02} inspecting optical bench thermal balance."),
            Visibility::Public,
            Some(json!({
                "session_id": format!("sess-dist-{i:02}"),
                "turn_index": 1,
                "host": "antigravity",
            })),
            now - 6_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &distractor_vec, model)
            .expect("embed distractor turn");
    }

    // Earlier and later `TurnUser` shift nodes with zero lexical overlap, aligned with the
    // Rocchio centroid (`rocchio_cos = 0.7815`, `query_cos = 0.42`).
    add_node_with_meta(
        &vault,
        "turn_shift_early",
        NodeKind::TurnUser,
        &root,
        None,
        "Early hypothesis: rigid bivector norm clamping might tame deep recurrence.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-shift-early",
            "turn_index": 2,
            "host": "antigravity",
        })),
        now - 10_000_000,
    );
    vault
        .upsert_semantic_embedding("turn_shift_early", &shift_vec, model)
        .expect("embed early shift turn");

    add_node_with_meta(
        &vault,
        "turn_shift_late",
        NodeKind::TurnUser,
        &root,
        None,
        "Revised conclusion: adaptive decay schedules outperform rigid bivector clamping.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-shift-late",
            "turn_index": 9,
            "host": "antigravity",
        })),
        now - 1_000_000,
    );
    vault
        .upsert_semantic_embedding("turn_shift_late", &shift_vec, model)
        .expect("embed late shift turn");

    // `vault_only` `TurnUser` with cosine 0.95/0.99: must never leak.
    add_node_with_meta(
        &vault,
        "vo_turn_secret",
        NodeKind::TurnUser,
        &root,
        None,
        "VaultOnly confidential symplectic phase gating drift private key.",
        Visibility::Public,
        Some(json!({
            "session_id": "sess-vault-only",
            "turn_index": 1,
            "host": "antigravity",
        })),
        now - 3_000_000,
    );
    vault
        .upsert_semantic_embedding("vo_turn_secret", &vo_vec, model)
        .expect("embed secret turn before vault_only downgrade");
    vault
        .set_visibility("vo_turn_secret", Visibility::VaultOnly)
        .expect("mark vo_turn_secret vault_only");

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Lineage),
            as_of: Some(now),
            max_canon: Some(10),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief lineage with broadcasts and Rocchio turns");

    assert!(!brief.abstained);
    assert_eq!(brief.lens, "lineage");

    // 3 simultaneous cross-session broadcasts collapse to 1 entry in BOTH `live_canon` and `prompt_quotes`.
    let bcast_ids = ["bcast_s1", "bcast_s2_traced", "bcast_s3"];
    let canon_bcast: Vec<&str> = brief
        .live_canon
        .iter()
        .filter(|c| bcast_ids.contains(&c.node_id.as_str()))
        .map(|c| c.node_id.as_str())
        .collect();
    assert_eq!(
        canon_bcast,
        vec!["bcast_s2_traced"],
        "3 simultaneous cross-session broadcasts must collapse to 1 entry in live_canon: {:?}",
        brief.live_canon
    );
    assert!(
        brief.live_canon.iter().any(|c| c.node_id == "repeat_later"),
        "distinct >120s-later cross-session repeat must be preserved in live_canon: {:?}",
        brief.live_canon
    );

    let pq_bcast: Vec<_> = brief
        .prompt_quotes
        .iter()
        .filter(|p| bcast_ids.contains(&p.node_id.as_str()))
        .collect();
    assert_eq!(
        pq_bcast.len(),
        1,
        "3 simultaneous cross-session broadcasts must collapse to 1 entry in prompt_quotes: {:?}",
        brief.prompt_quotes
    );
    assert_eq!(pq_bcast[0].node_id, "bcast_s2_traced");
    assert!(
        pq_bcast[0].traced,
        "collapsed broadcast winner should retain traced metadata"
    );

    // `> 120s`-later repeat + earlier/later Rocchio shift turns are all present and chronological.
    let pq_ids: Vec<&str> = brief
        .prompt_quotes
        .iter()
        .map(|p| p.node_id.as_str())
        .collect();
    for expected in [
        "turn_shift_early",
        "bcast_s2_traced",
        "repeat_later",
        "turn_shift_late",
    ] {
        assert!(
            pq_ids.contains(&expected),
            "expected `{expected}` in lineage prompt_quotes: {pq_ids:?}"
        );
    }
    assert!(
        brief
            .prompt_quotes
            .windows(2)
            .all(|w| w[0].created_at <= w[1].created_at),
        "lineage lens must sort prompt_quotes chronologically: {:?}",
        brief.prompt_quotes
    );
    let pos_early = pq_ids
        .iter()
        .position(|&id| id == "turn_shift_early")
        .unwrap();
    let pos_bcast = pq_ids
        .iter()
        .position(|&id| id == "bcast_s2_traced")
        .unwrap();
    let pos_repeat = pq_ids.iter().position(|&id| id == "repeat_later").unwrap();
    let pos_late = pq_ids
        .iter()
        .position(|&id| id == "turn_shift_late")
        .unwrap();
    assert!(
        pos_early < pos_bcast && pos_bcast < pos_repeat && pos_repeat < pos_late,
        "expected chronological order early < bcast < repeat_later < late, got: {pq_ids:?}"
    );

    // Under `Default` lens, Rocchio `TurnUser` expansion does not run (proving the shift turns
    // came from `Lineage` Rocchio recall), while broadcast dedup and `repeat_later` still hold.
    let default_brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Default),
            as_of: Some(now),
            max_canon: Some(10),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief default lens");
    assert!(
        default_brief
            .prompt_quotes
            .iter()
            .all(|p| p.node_id != "turn_shift_early" && p.node_id != "turn_shift_late"),
        "shift turns must come from Lineage Rocchio expansion, not raw turn_search: {:?}",
        default_brief.prompt_quotes
    );
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        1,
        "EmbedderGate LRU cache must serve both calls with 1 embedder invocation"
    );

    for payload in [
        serde_json::to_string(&brief).expect("serialize lineage brief"),
        serde_json::to_string(&default_brief).expect("serialize default brief"),
    ] {
        for forbidden in [
            "vo_turn_secret",
            "VaultOnly",
            "private key",
            "sess-vault-only",
        ] {
            assert!(
                !payload.contains(forbidden),
                "TopicBrief leaked vault_only token `{forbidden}`: {payload}"
            );
        }
    }
}

#[test]
fn topic_brief_cached_distillation_matching_query_keeps_watermark_invariant() {
    let vault = open_mem(ENTROPY_L);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:distill-bot")
        .unwrap()
        .pubkey;
    let model = "test-distill-wm-384";
    let now: i64 = 1_760_600_000_000;
    let as_of: i64 = now + 60_000;
    let query = "helical phase coupling ledger";

    let query_vec = unit_vec_2d(1.0, 0.0);
    let claim_vec = unit_vec_2d(0.75, 0.661_438);
    let edge_claim_vec = unit_vec_2d(0.70, 0.714_143);
    let synth_vec = unit_vec_2d(0.55, 0.835_165);

    let embed_calls = Arc::new(AtomicUsize::new(0));
    vault.set_query_embedder(
        Some(Arc::new(FixedQueryEmbedder {
            model_name: model.to_owned(),
            query_vec,
            calls: Arc::clone(&embed_calls),
        })),
        false,
    );

    // Seed a topic with a matching `#meme`, 10 core human claims, an 11th human claim occupying
    // slot #12 of `seed_ids` (wired to `meme_edge_12`, reachable only if slot #12 is NOT evicted),
    // and a Rocchio-expanded bot working synthesis block.
    add_node_with_meta(
        &vault,
        "meme_topic",
        NodeKind::Meme,
        &root,
        None,
        "helical phase coupling",
        Visibility::Public,
        None,
        now - 12_000_000,
    );
    vault
        .upsert_semantic_embedding("meme_topic", &claim_vec, model)
        .expect("embed meme_topic");

    add_node_with_meta(
        &vault,
        "meme_edge_12",
        NodeKind::Meme,
        &root,
        None,
        "bivector stability horizon",
        Visibility::Public,
        None,
        now - 11_500_000,
    );

    for i in 0..10 {
        let id = format!("claim_{i:02}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Helical phase coupling ledger thesis {i:02}: helical phase coupling ledger verification {i:02}."
            ),
            Visibility::Public,
            None,
            now - 10_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &claim_vec, model)
            .expect("embed core claim");
    }
    for (idx, cid) in ["claim_00", "claim_01"].iter().enumerate() {
        add_arrow(
            &vault,
            &format!("arr_topic_tag_{idx}"),
            cid,
            "meme_topic",
            ArrowRole::Associative,
            ArrowType::TaggedWith,
            &root,
            ArrowStatus::Canon,
            None,
            now - 9_500_000 + (idx as i64) * 1_000,
        );
    }

    add_node_with_meta(
        &vault,
        "claim_10",
        NodeKind::Block,
        &root,
        None,
        "Helical phase coupling boundary ledger observation.",
        Visibility::Public,
        None,
        now - 9_000_000,
    );
    vault
        .upsert_semantic_embedding("claim_10", &edge_claim_vec, model)
        .expect("embed 12th-slot claim");
    add_arrow(
        &vault,
        "arr_edge_12_tag",
        "claim_10",
        "meme_edge_12",
        ArrowRole::Associative,
        ArrowType::TaggedWith,
        &root,
        ArrowStatus::Canon,
        None,
        now - 8_900_000,
    );

    add_node_with_meta(
        &vault,
        "bot_synth_topic",
        NodeKind::Block,
        &bot,
        None,
        "Working synthesis notes on coupled bivector stability horizons and memory kernels.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian/bivector-roadmap.md"})),
        now - 8_000_000,
    );
    vault
        .upsert_semantic_embedding("bot_synth_topic", &synth_vec, model)
        .expect("embed bot_synth_topic");

    let brief1 = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            as_of: Some(as_of),
            max_canon: Some(12),
            ..TopicBriefRequest::default()
        })
        .expect("initial get_topic_brief");

    assert!(!brief1.abstained);
    assert!(brief1.cached_distillation.is_none());
    assert!(
        brief1.live_canon.iter().any(|c| c.node_id == "claim_10"),
        "12th-slot claim_10 must be in brief1.live_canon: {:?}",
        brief1.live_canon
    );
    assert!(
        brief1
            .active_memes
            .iter()
            .any(|m| m.meme_id == "meme_edge_12"),
        "meme_edge_12 reached from 12th seed must appear in brief1.active_memes: {:?}",
        brief1.active_memes
    );
    assert!(
        brief1
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_synth_topic"),
        "bot_synth_topic must appear in brief1.working_syntheses: {:?}",
        brief1.working_syntheses
    );

    // Attach a `compilation.distills` node that literally repeats every query term AND carries an
    // exact 1.0 cosine vector in `nodes_semantic_vec`, stamped with `brief1.subgraph_watermark`.
    add_node_with_meta(
        &vault,
        "distill_topic_match",
        NodeKind::Block,
        &bot,
        None,
        "Helical phase coupling ledger summary: helical phase coupling ledger distilled brief.",
        Visibility::Staged,
        Some(json!({"subgraph_watermark": brief1.subgraph_watermark})),
        now + 5_000,
    );
    vault
        .upsert_semantic_embedding("distill_topic_match", &query_vec, model)
        .expect("embed distill_topic_match with 1.0 query cosine");
    add_arrow(
        &vault,
        "arr_distill_topic_match",
        "distill_topic_match",
        "claim_00",
        ArrowRole::Compilation,
        ArrowType::Distills,
        &bot,
        ArrowStatus::Proposed,
        Some("watermarked topic brief cache"),
        now + 5_000,
    );

    let brief2 = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            as_of: Some(as_of),
            max_canon: Some(12),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief after attaching query-matching distillation");

    assert_eq!(
        brief2.subgraph_watermark, brief1.subgraph_watermark,
        "attaching a query-matching 1.0-cosine compilation.distills node must keep subgraph_watermark invariant"
    );
    assert_eq!(
        brief2
            .cached_distillation
            .as_ref()
            .map(|d| d.node_id.as_str()),
        Some("distill_topic_match"),
        "watermarked distillation must be returned in cached_distillation: {:?}",
        brief2.cached_distillation
    );
    assert!(
        brief2
            .live_canon
            .iter()
            .all(|c| c.node_id != "distill_topic_match"),
        "distill_topic_match must never enter live_canon: {:?}",
        brief2.live_canon
    );
    assert!(
        brief2
            .working_syntheses
            .iter()
            .all(|s| s.node_id != "distill_topic_match"),
        "distill_topic_match must never enter working_syntheses: {:?}",
        brief2.working_syntheses
    );
    assert!(
        brief2
            .active_memes
            .iter()
            .any(|m| m.meme_id == "meme_edge_12"),
        "12th seed's meme_edge_12 must not be evicted by distill_topic_match: {:?}",
        brief2.active_memes
    );
    assert!(
        brief2
            .working_syntheses
            .iter()
            .any(|s| s.node_id == "bot_synth_topic"),
        "bot_synth_topic must remain in working_syntheses after attaching distill_topic_match: {:?}",
        brief2.working_syntheses
    );
}

#[test]
fn topic_brief_working_syntheses_ranks_strong_rocchio_ahead_of_weak_direct_stubs() {
    let vault = open_mem(ENTROPY_M);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:roadmap-bot")
        .unwrap()
        .pubkey;
    let model = "test-synth-rank-384";
    let now: i64 = 1_760_700_000_000;
    let query = "helical phase gating architecture";

    // Geometry:
    //   query_vec          = [1.0,  0.0]
    //   seed_vec           = [0.50, 0.866025] -> rocchio_vec = [0.866025, 0.50]
    //   strong_rocchio_vec = [0.38, 0.924986] -> query_cos = 0.38 (>= 0.35), rocchio_cos = 0.7916
    //                        -> rocchio_score = 0.7916 * 0.45 = 0.3562
    //   distractor_vec     = [0.60, -0.80]    -> query_cos = 0.60 (fills block_search ahead of
    //                        strong_rocchio_vec), rocchio_cos = 0.12 (< 0.55, rejected by Rocchio)
    //   stub_vec           = [0.0,  -1.0]     -> query_cos = 0.0 (BM25-only weak stubs <= 0.25)
    let query_vec = unit_vec_2d(1.0, 0.0);
    let seed_vec = unit_vec_2d(0.50, 0.866_025);
    let strong_rocchio_vec = unit_vec_2d(0.38, 0.924_986);
    let distractor_vec = unit_vec_2d(0.60, -0.80);
    let stub_vec = unit_vec_2d(0.0, -1.0);

    let embed_calls = Arc::new(AtomicUsize::new(0));
    vault.set_query_embedder(
        Some(Arc::new(FixedQueryEmbedder {
            model_name: model.to_owned(),
            query_vec,
            calls: Arc::clone(&embed_calls),
        })),
        false,
    );

    for i in 0..4 {
        let id = format!("human_anchor_{i}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Helical phase gating architecture canon {i}: helical phase gating architecture proof {i}."
            ),
            Visibility::Public,
            None,
            now - 10_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &seed_vec, model)
            .expect("embed human anchor");
    }

    add_node_with_meta(
        &vault,
        "bot_direct_top",
        NodeKind::Block,
        &bot,
        None,
        "Helical phase gating architecture roadmap: helical phase gating architecture evaluation plan.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian/top-direct.md"})),
        now - 9_000_000,
    );
    vault
        .upsert_semantic_embedding("bot_direct_top", &seed_vec, model)
        .expect("embed top direct bot synthesis");

    // 5 weak 1-term BM25-only stub docs that previously starved Rocchio blocks out of all 5 slots.
    for i in 0..5 {
        let id = format!("bot_stub_{i}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &bot,
            None,
            &format!("See also: architecture index link {i}."),
            Visibility::Public,
            Some(json!({"source_ref": format!("obsidian/stub-{i}.md")})),
            now - 8_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &stub_vec, model)
            .expect("embed weak stub");
    }

    // 20 human distractors with query_cos 0.60 > 0.38 fill `block_search` (limit 24) so
    // `bot_rocchio_strong` is recalled exclusively via Rocchio expansion.
    for i in 0..20 {
        let id = format!("human_dist_{i:02}");
        add_node_with_meta(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!("Optical bench thermal telemetry record {i:02} for baseline calibration."),
            Visibility::Public,
            None,
            now - 7_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &distractor_vec, model)
            .expect("embed distractor");
    }

    add_node_with_meta(
        &vault,
        "bot_rocchio_strong",
        NodeKind::Block,
        &bot,
        None,
        "Comprehensive milestone synthesis of bivector oscillator recurrence and long-horizon memory kernels.",
        Visibility::Public,
        Some(json!({"source_ref": "obsidian/strong-rocchio.md"})),
        now - 5_000_000,
    );
    vault
        .upsert_semantic_embedding("bot_rocchio_strong", &strong_rocchio_vec, model)
        .expect("embed strong Rocchio synthesis");

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            as_of: Some(now),
            max_canon: Some(5),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief working_syntheses ranking");

    assert!(!brief.abstained);
    assert_eq!(
        brief.working_syntheses.len(),
        5,
        "expected 5 working_syntheses items: {:?}",
        brief.working_syntheses
    );

    let ids: Vec<&str> = brief
        .working_syntheses
        .iter()
        .map(|s| s.node_id.as_str())
        .collect();
    assert!(
        ids.contains(&"bot_direct_top"),
        "expected top direct synthesis `bot_direct_top` in working_syntheses: {ids:?}"
    );
    let rocchio_pos = ids
        .iter()
        .position(|&id| id == "bot_rocchio_strong")
        .unwrap_or_else(|| {
            panic!("strong Rocchio synthesis must not be starved behind weak direct stubs: {ids:?}")
        });
    let first_stub_pos = ids
        .iter()
        .position(|id| id.starts_with("bot_stub_"))
        .expect("remaining slots filled by weak stubs");
    assert!(
        rocchio_pos < first_stub_pos,
        "strong Rocchio synthesis (pos {rocchio_pos}) must outrank 1-line direct stubs (first pos {first_stub_pos}): {:?}",
        brief.working_syntheses
    );
}

#[test]
fn query_timeline_pairs_endorsed_and_rejected_turns_bidirectionally_and_fails_closed() {
    let vault = open_mem(ENTROPY_N);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_800_000_000;

    // 1. Matched `TurnAssistant` proposal paired with rejecting `TurnUser` micro-turn ("drop it").
    add_node_with_meta(
        &vault,
        "asst_paper2_reject",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit: keep frozen attention weights and bolt on a phase head.",
        Visibility::Public,
        Some(json!({"session_id": "sess-paper2", "turn_index": 2})),
        now - 60_000,
    );
    add_node_with_meta(
        &vault,
        "u_drop_it",
        NodeKind::TurnUser,
        &root,
        None,
        "drop it",
        Visibility::Public,
        Some(json!({"session_id": "sess-paper2", "turn_index": 3})),
        now - 59_000,
    );
    add_arrow(
        &vault,
        "arr_reject_paper2",
        "u_drop_it",
        "asst_paper2_reject",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        Some("human rejected pretrained retrofit"),
        now - 59_000,
    );

    // 2. Matched `TurnUser` paired with endorsed `TurnAssistant` proposal (zero lexical overlap
    //    between the query and the assistant body).
    add_node_with_meta(
        &vault,
        "asst_kalman_proposal",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Proposal: deploy split-band diagonal covariance updates across the acoustic subbands.",
        Visibility::Public,
        Some(json!({"session_id": "sess-kalman", "turn_index": 4})),
        now - 40_000,
    );
    add_node_with_meta(
        &vault,
        "u_lock_in",
        NodeKind::TurnUser,
        &root,
        None,
        "yes lock in the ultrasonic dereverb schedule",
        Visibility::Public,
        Some(json!({"session_id": "sess-kalman", "turn_index": 5})),
        now - 39_000,
    );
    add_arrow(
        &vault,
        "arr_endorse_kalman",
        "u_lock_in",
        "asst_kalman_proposal",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("human endorsed split-band diagonal covariance"),
        now - 39_000,
    );

    // 3. Fail-closed traps:
    //    (a) `vault_only` `TurnAssistant` endorsed by a public `TurnUser`
    add_node_with_meta(
        &vault,
        "vo_asst_secret",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "VaultOnly secret blueprint for ultrasonic dereverb schedule.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret-a"})),
        now - 30_000,
    );
    add_node_with_meta(
        &vault,
        "u_pub_to_vo_asst",
        NodeKind::TurnUser,
        &root,
        None,
        "approve ultrasonic dereverb schedule note",
        Visibility::Public,
        Some(json!({"session_id": "sess-pub-a"})),
        now - 29_000,
    );
    add_arrow(
        &vault,
        "arr_pub_to_vo_asst",
        "u_pub_to_vo_asst",
        "vo_asst_secret",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 29_000,
    );

    //    (b) `vault_only` `TurnUser` rejecting a public `TurnAssistant`
    add_node_with_meta(
        &vault,
        "asst_pub_vo_user",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit alternate draft with private veto.",
        Visibility::Public,
        Some(json!({"session_id": "sess-paper2"})),
        now - 28_000,
    );
    add_node_with_meta(
        &vault,
        "vo_user_veto",
        NodeKind::TurnUser,
        &root,
        None,
        "VaultOnly private veto on Paper 2-Prime.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret-u"})),
        now - 27_000,
    );
    add_arrow(
        &vault,
        "arr_vo_user_veto",
        "vo_user_veto",
        "asst_pub_vo_user",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 27_000,
    );

    //    (c) `exclude_session_id` on same-session AND cross-session endpoints
    add_node_with_meta(
        &vault,
        "asst_excluded_sess",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit excluded session proposal.",
        Visibility::Public,
        Some(json!({"session_id": "sess-excluded"})),
        now - 26_000,
    );
    add_node_with_meta(
        &vault,
        "u_excluded_sess",
        NodeKind::TurnUser,
        &root,
        None,
        "drop excluded session draft",
        Visibility::Public,
        Some(json!({"session_id": "sess-excluded"})),
        now - 25_000,
    );
    add_arrow(
        &vault,
        "arr_excluded_sess",
        "u_excluded_sess",
        "asst_excluded_sess",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 25_000,
    );
    add_node_with_meta(
        &vault,
        "asst_cross_pub",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit cross-session exclusion guard.",
        Visibility::Public,
        Some(json!({"session_id": "sess-paper2"})),
        now - 24_000,
    );
    add_node_with_meta(
        &vault,
        "u_cross_excluded",
        NodeKind::TurnUser,
        &root,
        None,
        "drop cross-session excluded turn",
        Visibility::Public,
        Some(json!({"session_id": "sess-excluded"})),
        now - 23_000,
    );
    add_arrow(
        &vault,
        "arr_cross_excluded",
        "u_cross_excluded",
        "asst_cross_pub",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 23_000,
    );

    //    (d) Future `created_at > until` preference arrow (even with backdated `valid_from <= until`)
    add_node_with_meta(
        &vault,
        "asst_future_arrow",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit future arrow check.",
        Visibility::Public,
        Some(json!({"session_id": "sess-future"})),
        now - 22_000,
    );
    add_node_with_meta(
        &vault,
        "u_future_arrow",
        NodeKind::TurnUser,
        &root,
        None,
        "future preference trigger",
        Visibility::Public,
        Some(json!({"session_id": "sess-future"})),
        now - 21_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_future_created".into(),
            source_id: "u_future_arrow".into(),
            target_id: "asst_future_arrow".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: now - 21_000,
            valid_until: None,
            created_at: now + 10_000,
        })
        .expect("insert future created_at preference arrow");

    //    (e) Non-canon (`ArrowStatus::Proposed`) preference arrow must not surface as human stance
    add_node_with_meta(
        &vault,
        "asst_proposed_pref",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit proposed-only preference guard.",
        Visibility::Public,
        Some(json!({"session_id": "sess-proposed"})),
        now - 20_000,
    );
    add_node_with_meta(
        &vault,
        "u_proposed_pref",
        NodeKind::TurnUser,
        &root,
        None,
        "proposed-only trigger",
        Visibility::Public,
        Some(json!({"session_id": "sess-proposed"})),
        now - 19_000,
    );
    add_arrow(
        &vault,
        "arr_proposed_pref",
        "u_proposed_pref",
        "asst_proposed_pref",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Proposed,
        None,
        now - 19_000,
    );

    // Check Direction 1 (`TurnAssistant` -> `TurnUser` "drop it") + fail-closed traps.
    let tl_reject = vault
        .query_timeline(TimelineQueryRequest {
            query: "Paper 2-Prime pretrained retrofit".into(),
            until: Some(now),
            exclude_session_id: Some("sess-excluded".into()),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline rejected proposal");
    assert!(!tl_reject.abstained);
    assert!(
        tl_reject
            .items
            .windows(2)
            .all(|w| (w[0].created_at, &w[0].id) <= (w[1].created_at, &w[1].id)),
        "query_timeline items must be chronologically sorted: {:?}",
        tl_reject.items
    );
    let reject_unique_ids: BTreeSet<&str> = tl_reject.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        reject_unique_ids.len(),
        tl_reject.items.len(),
        "query_timeline must deduplicate by node ID"
    );

    let asst_pos = tl_reject
        .items
        .iter()
        .position(|i| i.id == "asst_paper2_reject")
        .expect("asst_paper2_reject must appear in timeline");
    let drop_pos = tl_reject
        .items
        .iter()
        .position(|i| i.id == "u_drop_it")
        .expect("u_drop_it must be paired into timeline as neighbor");
    assert!(
        asst_pos < drop_pos,
        "assistant proposal must precede human rejection chronologically"
    );
    let asst_item = &tl_reject.items[asst_pos];
    let drop_item = &tl_reject.items[drop_pos];
    assert!(!asst_item.is_neighbor);
    assert_eq!(asst_item.human_stance.as_deref(), Some("rejected"));
    assert_eq!(asst_item.stance_peer_id.as_deref(), Some("u_drop_it"));
    assert!(drop_item.is_neighbor);
    assert_eq!(drop_item.human_stance.as_deref(), Some("rejected"));
    assert_eq!(
        drop_item.stance_peer_id.as_deref(),
        Some("asst_paper2_reject")
    );

    // None of the guarded peers or stances may leak.
    for blocked_id in [
        "asst_pub_vo_user",
        "asst_cross_pub",
        "asst_future_arrow",
        "asst_proposed_pref",
    ] {
        if let Some(item) = tl_reject.items.iter().find(|i| i.id == blocked_id) {
            assert_eq!(
                item.human_stance, None,
                "{blocked_id} must not expose stance from hidden/excluded/future/proposed arrow"
            );
            assert_eq!(
                item.stance_peer_id, None,
                "{blocked_id} must not expose stance_peer_id from hidden/excluded/future/proposed arrow"
            );
        }
    }
    let reject_json = serde_json::to_string(&tl_reject).expect("serialize tl_reject");
    for forbidden in [
        "vo_user_veto",
        "VaultOnly",
        "asst_excluded_sess",
        "u_excluded_sess",
        "u_cross_excluded",
        "sess-excluded",
        "u_future_arrow",
        "future preference trigger",
        "u_proposed_pref",
        "proposed-only trigger",
    ] {
        assert!(
            !reject_json.contains(forbidden),
            "query_timeline leaked forbidden token `{forbidden}`: {reject_json}"
        );
    }

    // Check Direction 2 (`TurnUser` -> `TurnAssistant` endorsed) + `vault_only` assistant guard.
    let tl_endorse = vault
        .query_timeline(TimelineQueryRequest {
            query: "ultrasonic dereverb schedule".into(),
            until: Some(now),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline endorsed proposal");
    assert!(!tl_endorse.abstained);
    let kalman_asst_pos = tl_endorse
        .items
        .iter()
        .position(|i| i.id == "asst_kalman_proposal")
        .expect("endorsed TurnAssistant must be paired into timeline as neighbor");
    let lock_in_pos = tl_endorse
        .items
        .iter()
        .position(|i| i.id == "u_lock_in")
        .expect("matched TurnUser u_lock_in must appear in timeline");
    assert!(
        kalman_asst_pos < lock_in_pos,
        "endorsed assistant proposal must precede human endorsement chronologically"
    );
    let kalman_asst_item = &tl_endorse.items[kalman_asst_pos];
    let lock_in_item = &tl_endorse.items[lock_in_pos];
    assert!(kalman_asst_item.is_neighbor);
    assert_eq!(kalman_asst_item.human_stance.as_deref(), Some("endorsed"));
    assert_eq!(
        kalman_asst_item.stance_peer_id.as_deref(),
        Some("u_lock_in")
    );
    assert!(!lock_in_item.is_neighbor);
    assert_eq!(lock_in_item.human_stance.as_deref(), Some("endorsed"));
    assert_eq!(
        lock_in_item.stance_peer_id.as_deref(),
        Some("asst_kalman_proposal")
    );
    if let Some(pub_to_vo) = tl_endorse.items.iter().find(|i| i.id == "u_pub_to_vo_asst") {
        assert_eq!(pub_to_vo.human_stance, None);
        assert_eq!(pub_to_vo.stance_peer_id, None);
    }
    let endorse_json = serde_json::to_string(&tl_endorse).expect("serialize tl_endorse");
    assert!(
        !endorse_json.contains("vo_asst_secret") && !endorse_json.contains("VaultOnly"),
        "query_timeline leaked vault_only TurnAssistant: {endorse_json}"
    );

    // Explicit `kinds` excluding `TurnAssistant` must skip injecting `asst_kalman_proposal`.
    let tl_user_only = vault
        .query_timeline(TimelineQueryRequest {
            query: "ultrasonic dereverb schedule".into(),
            kinds: Some(vec![NodeKind::TurnUser]),
            until: Some(now),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline turn_user only");
    assert!(
        tl_user_only
            .items
            .iter()
            .all(|i| i.kind == NodeKind::TurnUser),
        "explicit kinds=[TurnUser] must not inject TurnAssistant peers: {:?}",
        tl_user_only.items
    );
}

#[test]
fn topic_brief_surfaces_human_decisions_lineage_and_fails_closed() {
    let vault = open_mem(ENTROPY_O);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_900_000_000;
    let query = "Paper 2-Prime pretrained retrofit";

    // Earlier endorsed proposal.
    add_node_with_meta(
        &vault,
        "asst_endorsed",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit: adopt coupled state-gated phase decay across long horizons.",
        Visibility::Public,
        Some(json!({"session_id": "sess-arch"})),
        now - 80_000,
    );
    add_node_with_meta(
        &vault,
        "u_endorsed",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, lock in the coupled decay path",
        Visibility::Public,
        Some(json!({"session_id": "sess-arch"})),
        now - 79_000,
    );
    add_arrow(
        &vault,
        "arr_endorsed",
        "u_endorsed",
        "asst_endorsed",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 79_000,
    );

    // Later rejected proposal.
    add_node_with_meta(
        &vault,
        "asst_rejected",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit: keep frozen attention weights and bolt on a shallow LoRA.",
        Visibility::Public,
        Some(json!({"session_id": "sess-arch"})),
        now - 40_000,
    );
    add_node_with_meta(
        &vault,
        "u_rejected",
        NodeKind::TurnUser,
        &root,
        None,
        "drop it",
        Visibility::Public,
        Some(json!({"session_id": "sess-arch"})),
        now - 39_000,
    );
    add_arrow(
        &vault,
        "arr_rejected",
        "u_rejected",
        "asst_rejected",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 39_000,
    );

    // Fail-closed traps: vault_only assistant, vault_only user, excluded session, future arrow, proposed arrow.
    add_node_with_meta(
        &vault,
        "vo_asst_trap",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "VaultOnly CLASSIFIED_VO_ASST Paper 2-Prime pretrained retrofit classified draft.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-vo-a"})),
        now - 35_000,
    );
    add_node_with_meta(
        &vault,
        "u_pub_ref_to_private",
        NodeKind::TurnUser,
        &root,
        None,
        "Paper 2-Prime pretrained retrofit approval for classified draft",
        Visibility::Public,
        Some(json!({"session_id": "sess-pub-trap"})),
        now - 34_000,
    );
    add_arrow(
        &vault,
        "arr_vo_asst_trap",
        "u_pub_ref_to_private",
        "vo_asst_trap",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 34_000,
    );

    add_node_with_meta(
        &vault,
        "asst_pub_vo_user_trap",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit proposal with vault-only user veto.",
        Visibility::Public,
        Some(json!({"session_id": "sess-arch"})),
        now - 33_000,
    );
    add_node_with_meta(
        &vault,
        "vo_user_trap",
        NodeKind::TurnUser,
        &root,
        None,
        "VaultOnly secret rejection of Paper 2-Prime",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-vo-u"})),
        now - 32_000,
    );
    add_arrow(
        &vault,
        "arr_vo_user_trap",
        "vo_user_trap",
        "asst_pub_vo_user_trap",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 32_000,
    );

    add_node_with_meta(
        &vault,
        "asst_excluded_session",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit current-session draft.",
        Visibility::Public,
        Some(json!({"session_id": "sess-current"})),
        now - 30_000,
    );
    add_node_with_meta(
        &vault,
        "u_excluded_session",
        NodeKind::TurnUser,
        &root,
        None,
        "yes in excluded current session",
        Visibility::Public,
        Some(json!({"session_id": "sess-current"})),
        now - 29_000,
    );
    add_arrow(
        &vault,
        "arr_excluded_session",
        "u_excluded_session",
        "asst_excluded_session",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 29_000,
    );

    add_node_with_meta(
        &vault,
        "asst_future_trap",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit future arrow trap.",
        Visibility::Public,
        Some(json!({"session_id": "sess-future"})),
        now - 25_000,
    );
    add_node_with_meta(
        &vault,
        "u_future_trap",
        NodeKind::TurnUser,
        &root,
        None,
        "future rejection trigger",
        Visibility::Public,
        Some(json!({"session_id": "sess-future"})),
        now - 24_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_future_trap".into(),
            source_id: "u_future_trap".into(),
            target_id: "asst_future_trap".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: now - 24_000,
            valid_until: None,
            created_at: now + 30_000,
        })
        .expect("insert future created_at trap arrow");

    add_node_with_meta(
        &vault,
        "asst_proposed_trap",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Paper 2-Prime pretrained retrofit proposed arrow trap.",
        Visibility::Public,
        Some(json!({"session_id": "sess-prop"})),
        now - 22_000,
    );
    add_node_with_meta(
        &vault,
        "u_proposed_trap",
        NodeKind::TurnUser,
        &root,
        None,
        "proposed decision trigger",
        Visibility::Public,
        Some(json!({"session_id": "sess-prop"})),
        now - 21_000,
    );
    add_arrow(
        &vault,
        "arr_proposed_trap",
        "u_proposed_trap",
        "asst_proposed_trap",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Proposed,
        None,
        now - 21_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Lineage),
            as_of: Some(now),
            exclude_session_id: Some("sess-current".into()),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief lineage with human_decisions");

    assert!(!brief.abstained);
    assert!(
        brief
            .live_canon
            .iter()
            .all(|c| c.kind != NodeKind::TurnAssistant),
        "TurnAssistant must stay strictly out of live_canon: {:?}",
        brief.live_canon
    );
    assert!(
        brief
            .working_syntheses
            .iter()
            .all(|s| s.kind != NodeKind::TurnAssistant),
        "TurnAssistant must stay strictly out of working_syntheses: {:?}",
        brief.working_syntheses
    );

    assert_eq!(
        brief.human_decisions.len(),
        2,
        "expected exactly 2 valid human_decisions (endorsed + rejected): {:?}",
        brief.human_decisions
    );
    // Chronological order under `TopologyLens::Lineage`.
    assert_eq!(brief.human_decisions[0].stance, "endorsed");
    assert_eq!(brief.human_decisions[0].user_node_id, "u_endorsed");
    assert_eq!(brief.human_decisions[0].assistant_node_id, "asst_endorsed");
    assert_eq!(
        brief.human_decisions[0].user_trigger,
        "yes, lock in the coupled decay path"
    );
    assert!(brief.human_decisions[0]
        .assistant_excerpt
        .contains("coupled state-gated phase decay"));
    assert_eq!(brief.human_decisions[0].created_at, now - 79_000);
    assert_eq!(
        brief.human_decisions[0].session_id.as_deref(),
        Some("sess-arch")
    );
    assert!(brief.human_decisions[0].score > 0.0);

    assert_eq!(brief.human_decisions[1].stance, "rejected");
    assert_eq!(brief.human_decisions[1].user_node_id, "u_rejected");
    assert_eq!(brief.human_decisions[1].assistant_node_id, "asst_rejected");
    assert_eq!(brief.human_decisions[1].user_trigger, "drop it");
    assert!(brief.human_decisions[1]
        .assistant_excerpt
        .contains("shallow LoRA"));
    assert_eq!(brief.human_decisions[1].created_at, now - 39_000);
    assert!(brief.human_decisions[0].created_at < brief.human_decisions[1].created_at);

    let serialized = serde_json::to_string(&brief).expect("serialize TopicBrief");
    for forbidden in [
        "vo_asst_trap",
        "CLASSIFIED_VO_ASST",
        "vo_user_trap",
        "VaultOnly",
        "asst_excluded_session",
        "u_excluded_session",
        "sess-current",
        "u_future_trap",
        "future rejection trigger",
        "u_proposed_trap",
        "proposed decision trigger",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "TopicBrief leaked forbidden token `{forbidden}`: {serialized}"
        );
    }
}

#[test]
fn topic_brief_does_not_abstain_when_only_human_decision_matches_and_truncates_utf8() {
    let vault = open_mem(ENTROPY_P);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_760_950_000_000;

    let long_asst = format!(
        "  Paper 2-Prime pretrained retrofit Ω-gate proposal — {}  ",
        "frozen adapter layer coupling across recurrence depth — ".repeat(12)
    );
    let long_user = format!(
        "  drop it completely — {}  ",
        "do not pursue that direction λ ".repeat(8)
    );
    assert!(long_asst.trim().chars().count() > 480);
    assert!(long_user.trim().chars().count() > 160);

    add_node_with_meta(
        &vault,
        "asst_only_rejected",
        NodeKind::TurnAssistant,
        &bot,
        None,
        &long_asst,
        Visibility::Public,
        Some(json!({"session_id": "sess-only-decision"})),
        now - 10_000,
    );
    add_node_with_meta(
        &vault,
        "u_only_rejected",
        NodeKind::TurnUser,
        &root,
        None,
        &long_user,
        Visibility::Public,
        Some(json!({"session_id": "sess-only-decision"})),
        now - 9_000,
    );
    add_arrow(
        &vault,
        "arr_only_rejected",
        "u_only_rejected",
        "asst_only_rejected",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 9_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "Paper 2-Prime pretrained retrofit".into(),
            lens: Some(TopologyLens::Default),
            as_of: Some(now),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with only a rejected human_decision");

    assert!(
        !brief.abstained,
        "get_topic_brief must NOT abstain when human_decisions is non-empty"
    );
    assert!(
        brief.live_canon.is_empty(),
        "TurnAssistant and contested TurnUser must stay out of live_canon: {:?}",
        brief.live_canon
    );
    assert!(brief.prompt_quotes.is_empty());
    assert!(brief.active_memes.is_empty());
    assert!(brief.working_syntheses.is_empty());
    assert_eq!(brief.human_decisions.len(), 1);

    let decision = &brief.human_decisions[0];
    assert_eq!(decision.stance, "rejected");
    assert_eq!(decision.user_node_id, "u_only_rejected");
    assert_eq!(decision.assistant_node_id, "asst_only_rejected");
    assert_eq!(decision.session_id.as_deref(), Some("sess-only-decision"));
    assert!(
        decision.user_trigger.chars().count() <= 160,
        "user_trigger must be <= 160 chars (got {})",
        decision.user_trigger.chars().count()
    );
    assert!(
        decision.assistant_excerpt.chars().count() <= 480,
        "assistant_excerpt must be <= 480 chars (got {})",
        decision.assistant_excerpt.chars().count()
    );
    assert!(decision.user_trigger.starts_with("drop it completely"));
    assert!(decision
        .assistant_excerpt
        .starts_with("Paper 2-Prime pretrained retrofit"));
}

#[test]
fn context_only_turn_assistant_quarantine_and_human_preference_unquarantine() {
    let vault = open_mem(ENTROPY_Q);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_761_000_000_000;

    // Seed an existing canon `#meme` hub (`existing anchor`) so stem-matching is also tested.
    add_node_with_meta(
        &vault,
        "blk_seed_anchor",
        NodeKind::Block,
        &root,
        None,
        "Defining #existing-anchor as a baseline concept for calibration.",
        Visibility::Public,
        None,
        now - 200_000,
    );
    let seed_rep = vault
        .autowire_node("blk_seed_anchor")
        .expect("autowire seed anchor block");
    assert!(
        seed_rep.minted_memes >= 1,
        "expected seed anchor meme to mint: {seed_rep:?}"
    );

    // Control readable `TurnUser` sharing the rare query term `raretermx`.
    add_node_with_meta(
        &vault,
        "u_control_hit",
        NodeKind::TurnUser,
        &root,
        None,
        "Evaluating raretermx relational event cloud baseline notes.",
        Visibility::Public,
        Some(json!({"session_id": "sess-ctrl"})),
        now - 150_000,
    );

    // Control normal non-`context_only` `TurnAssistant` (`local_meta_json = '{}'`, no preference
    // arrow) — must NEVER be dropped by SQL 3-valued `NOT (NULL)` when quarantined assistants
    // coexist in the same vault.
    add_node_with_meta(
        &vault,
        "asst_normal_control",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Normal assistant synthesis for #normal-asst-tag discussing raretermx calibration.",
        Visibility::Public,
        Some(json!({"session_id": "sess-ctrl-asst"})),
        now - 140_000,
    );

    // Quarantined `TurnAssistant` marked with boolean `context_only: true` and containing both
    // an explicit `#relational-event-cloud` hashtag and the existing canon meme stem.
    add_node_with_meta(
        &vault,
        "asst_quarantined",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Exploring #relational-event-cloud and existing anchor for raretermx geometry.",
        Visibility::Public,
        Some(json!({"session_id": "sess-q1"})),
        now - 120_000,
    );
    vault
        .update_local_meta("asst_quarantined", json!({"context_only": true}))
        .expect("set context_only=true");

    // Second quarantined `TurnAssistant` marked with integer `context_only: 1`, plus a
    // non-qualifying `Proposed` preference arrow (must NOT lift quarantine).
    add_node_with_meta(
        &vault,
        "asst_quarantined_int",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Secondary #proposed-only-tag note mentioning raretermx relational event cloud.",
        Visibility::Public,
        Some(json!({"session_id": "sess-q2"})),
        now - 110_000,
    );
    vault
        .update_local_meta("asst_quarantined_int", json!({"context_only": 1}))
        .expect("set context_only=1");

    add_node_with_meta(
        &vault,
        "u_endorse_later",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, lock in that relational direction",
        Visibility::Public,
        Some(json!({"session_id": "sess-q1"})),
        now - 105_000,
    );
    add_arrow(
        &vault,
        "arr_proposed_pref_only",
        "u_endorse_later",
        "asst_quarantined_int",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Proposed,
        Some("proposed preference must not unquarantine"),
        now - 105_000,
    );

    // 1. Default `search_field` (`kinds: None`) must exclude quarantined `TurnAssistant` nodes.
    let default_search = vault
        .search_field(SearchFieldRequest {
            query: "raretermx relational event cloud".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("default search_field");
    let default_ids: Vec<&str> = default_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(
        default_ids.contains(&"u_control_hit"),
        "expected readable control hit in default search: {default_ids:?}"
    );
    assert!(
        default_ids.contains(&"asst_normal_control"),
        "normal non-context_only TurnAssistant must stay visible in default search: {default_ids:?}"
    );
    assert!(
        !default_ids.contains(&"asst_quarantined")
            && !default_ids.contains(&"asst_quarantined_int"),
        "quarantined context_only TurnAssistant must be excluded from default search_field: {default_ids:?}"
    );

    // 2. Explicit `kinds: Some(vec![NodeKind::TurnAssistant])` MUST surface them cleanly.
    let explicit_search = vault
        .search_field(SearchFieldRequest {
            query: "raretermx relational event cloud".into(),
            kinds: Some(vec![NodeKind::TurnAssistant]),
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("explicit TurnAssistant search_field");
    let explicit_ids: Vec<&str> = explicit_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(
        explicit_ids.contains(&"asst_quarantined")
            && explicit_ids.contains(&"asst_quarantined_int"),
        "explicit kinds=[TurnAssistant] must return quarantined context_only assistants: {explicit_ids:?}"
    );

    // 3. `list_unembedded_nodes` must skip quarantined `context_only` `TurnAssistant` nodes.
    let unembedded = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "nomic-embed-text".into(),
            limit: Some(128),
        })
        .expect("list_unembedded_nodes");
    let unembedded_ids: BTreeSet<&str> = unembedded
        .items
        .iter()
        .map(|item| item.node_id.as_str())
        .collect();
    assert!(unembedded_ids.contains("u_control_hit"));
    assert!(
        unembedded_ids.contains("asst_normal_control"),
        "normal non-context_only TurnAssistant must stay visible in list_unembedded_nodes: {unembedded_ids:?}"
    );
    assert!(
        !unembedded_ids.contains("asst_quarantined")
            && !unembedded_ids.contains("asst_quarantined_int"),
        "quarantined context_only TurnAssistant must be excluded from list_unembedded_nodes: {unembedded_ids:?}"
    );

    // 4. `autowire_node` and `compile_ontology` must mint zero memes / zero `tagged_with` arrows
    //    for quarantined `context_only` `TurnAssistant` nodes.
    let aw_rep = vault
        .autowire_node("asst_quarantined")
        .expect("autowire quarantined assistant");
    assert_eq!(aw_rep.minted_memes, 0);
    assert_eq!(aw_rep.reused_memes, 0);
    assert_eq!(aw_rep.created_arrows, 0);

    let compile_out = vault
        .compile_ontology(CompileOntologyRequest::default())
        .expect("compile_ontology with quarantined assistants");
    let norm_sub = vault
        .get_node_subgraph("asst_normal_control")
        .expect("get_node_subgraph normal control")
        .expect("asst_normal_control exists");
    assert!(
        norm_sub
            .arrows
            .iter()
            .any(|sa| sa.arrow.arrow_type == ArrowType::TaggedWith),
        "compile_ontology must still wire tagged_with arrows onto normal non-context_only TurnAssistant (outcome={compile_out:?}): {:?}",
        norm_sub.arrows
    );
    let q_sub = vault
        .get_node_subgraph("asst_quarantined")
        .expect("get_node_subgraph")
        .expect("asst_quarantined exists");
    assert!(
        q_sub
            .arrows
            .iter()
            .all(|sa| sa.arrow.arrow_type != ArrowType::TaggedWith),
        "compile_ontology must not wire tagged_with arrows onto quarantined TurnAssistant (outcome={compile_out:?}): {:?}",
        q_sub.arrows
    );
    let meme_check = vault
        .search_field(SearchFieldRequest {
            query: "relational event cloud".into(),
            kinds: Some(vec![NodeKind::Meme]),
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .expect("meme lookup before unquarantine");
    assert!(
        meme_check.items.is_empty(),
        "quarantined TurnAssistant must not mint #relational-event-cloud meme: {:?}",
        meme_check.items
    );

    // 5. 2-tier IDF `n_docs` and per-term `df` isolation:
    //    Build a sub-threshold readable corpus (N_readable < 64) plus 30 quarantined
    //    `TurnAssistant` turns carrying the rare term `rareanchorq`. Total nodes > 64, yet
    //    `n_docs` must stay < 64 (no Tier-2 boost). Then push `n_docs >= 64` with neutral
    //    readable blocks: `df(rareanchorq)` must remain 1 (ignoring the 30 quarantined copies),
    //    so Tier-2 AND boost fires and lifts `doc_rare_anchor` BM25 similarity >= 0.78 at rank #1.
    let idf_vault = open_mem(ENTROPY_Q);
    let idf_root = idf_vault.root_actor().unwrap().pubkey;
    let idf_bot = idf_vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:idf-assistant")
        .unwrap()
        .pubkey;
    for i in 0..35_i64 {
        add_node_with_meta(
            &idf_vault,
            &format!("idf_common_{i:02}"),
            NodeKind::Block,
            &idf_root,
            None,
            &format!("commonword telemetry log entry {i:02}"),
            Visibility::Public,
            None,
            now - 500_000 + i,
        );
    }
    for i in 0..14_i64 {
        add_node_with_meta(
            &idf_vault,
            &format!("idf_neutral_a_{i:02}"),
            NodeKind::Block,
            &idf_root,
            None,
            &format!("archival shipping manifest record {i:02}"),
            Visibility::Public,
            None,
            now - 450_000 + i,
        );
    }
    let long_rare_doc = "\
        Detailed architectural synthesis introducing rareanchorq alongside commonword calibration \
        schedules across extended reasoning horizons. Because the surrounding technical prose \
        discusses memory hierarchies, rotary precession damping, spectral conditioning, and \
        deterministic checkpoint validation over many independent paragraphs, raw length-normalized \
        BM25 stays modest unless the 2-tier IDF rare-term conjunction boost activates cleanly.";
    add_node_with_meta(
        &idf_vault,
        "doc_rare_anchor",
        NodeKind::Block,
        &idf_root,
        None,
        long_rare_doc,
        Visibility::Public,
        None,
        now - 400_000,
    );
    // Insert 30 quarantined `context_only` `TurnAssistant` nodes all containing `rareanchorq`.
    for i in 0..30_i64 {
        let aid = format!("idf_quarantined_rare_{i:02}");
        add_node_with_meta(
            &idf_vault,
            &aid,
            NodeKind::TurnAssistant,
            &idf_bot,
            None,
            &format!("Draft assistant context mentioning rareanchorq option {i:02}."),
            Visibility::Public,
            Some(json!({"session_id": format!("sess-idf-q-{i:02}")})),
            now - 350_000 + i,
        );
        idf_vault
            .update_local_meta(&aid, json!({"context_only": true}))
            .expect("mark idf assistant context_only");
    }

    // With 50 readable nodes + 30 quarantined assistants (= 80 total rows), `n_docs` must remain
    // 50 (< 64), so 2-tier IDF does NOT fire yet. Because SQLite FTS5's internal `bm25(nodes_fts)`
    // indexes all 80 rows (diluting `rareanchorq`'s internal FTS5 IDF across the 30 quarantined
    // rows), the 47-word `doc_rare_anchor` naturally ranks behind the 35 short `commonword` blocks
    // until Tier-2 IDF activates at `n_docs >= 64`; request `limit: Some(50)` here to verify both
    // that zero quarantined assistants appear and that `doc_rare_anchor` stays unboosted (`< 0.75`).
    let pre_threshold = idf_vault
        .search_field(SearchFieldRequest {
            query: "rareanchorq commonword".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(50),
            query_embedding: None,
        })
        .expect("pre-threshold 2-tier IDF search");
    assert!(
        pre_threshold
            .items
            .iter()
            .all(|h| !h.node.id.starts_with("idf_quarantined_rare_")),
        "quarantined assistants must never appear in default search"
    );
    let pre_doc = pre_threshold
        .items
        .iter()
        .find(|h| h.node.id == "doc_rare_anchor")
        .expect("doc_rare_anchor must appear before threshold");
    let pre_bm25_sim = pre_doc
        .routes
        .iter()
        .find(|r| r.route == "bm25")
        .map(|r| r.similarity)
        .unwrap_or(0.0);
    assert!(
        pre_bm25_sim < 0.75,
        "quarantined assistants must not push n_docs >= 64 to prematurely trigger Tier-2 boost (got bm25_sim={pre_bm25_sim})"
    );

    // Add 20 neutral readable blocks so `n_docs` reaches 70 (>= 64). Even with 30 quarantined
    // `rareanchorq` assistants present, `df(rareanchorq)` must stay 1 (vs `df(commonword) = 36`),
    // triggering Tier-2 AND boost (`bm25_sim >= 0.78`) and placing `doc_rare_anchor` at rank #1.
    for i in 0..20_i64 {
        add_node_with_meta(
            &idf_vault,
            &format!("idf_neutral_b_{i:02}"),
            NodeKind::Block,
            &idf_root,
            None,
            &format!("coastal warehouse inventory ledger {i:02}"),
            Visibility::Public,
            None,
            now - 300_000 + i,
        );
    }
    let post_threshold = idf_vault
        .search_field(SearchFieldRequest {
            query: "rareanchorq commonword".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .expect("post-threshold 2-tier IDF search");
    assert_eq!(
        post_threshold.items[0].node.id, "doc_rare_anchor",
        "Tier-2 IDF boost must place doc_rare_anchor at rank #1 despite 30 quarantined rareanchorq assistants: {:?}",
        post_threshold
            .items
            .iter()
            .map(|h| (&h.node.id, h.score))
            .collect::<Vec<_>>()
    );
    let post_bm25_sim = post_threshold.items[0]
        .routes
        .iter()
        .find(|r| r.route == "bm25")
        .map(|r| r.similarity)
        .unwrap_or(0.0);
    assert!(
        post_bm25_sim >= 0.78,
        "df(rareanchorq) must exclude quarantined assistants so Tier-2 AND boost lifts bm25_sim >= 0.78 (got {post_bm25_sim})"
    );

    // 6. Human `canon` `preference.prefers` arrow targeting `asst_quarantined` automatically
    //    lifts quarantine across default `search_field`, `list_unembedded_nodes`, and `autowire_node`.
    add_arrow(
        &vault,
        "arr_human_endorse_q1",
        "u_endorse_later",
        "asst_quarantined",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("human endorsed geometry proposal"),
        now - 100_000,
    );

    let after_search = vault
        .search_field(SearchFieldRequest {
            query: "raretermx relational event cloud".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("default search after human canon prefers");
    let after_ids: Vec<&str> = after_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(
        after_ids.contains(&"asst_quarantined"),
        "human canon preference.prefers must un-quarantine asst_quarantined in default search: {after_ids:?}"
    );
    assert!(
        !after_ids.contains(&"asst_quarantined_int"),
        "proposed-only preference must keep asst_quarantined_int quarantined: {after_ids:?}"
    );

    let after_unembedded = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "nomic-embed-text".into(),
            limit: Some(128),
        })
        .expect("list_unembedded_nodes after unquarantine");
    let after_unembedded_ids: BTreeSet<&str> = after_unembedded
        .items
        .iter()
        .map(|item| item.node_id.as_str())
        .collect();
    assert!(
        after_unembedded_ids.contains("asst_quarantined"),
        "un-quarantined TurnAssistant must enter list_unembedded_nodes"
    );
    assert!(
        !after_unembedded_ids.contains("asst_quarantined_int"),
        "still-quarantined TurnAssistant must remain excluded from list_unembedded_nodes"
    );

    let after_aw = vault
        .autowire_node("asst_quarantined")
        .expect("autowire un-quarantined assistant");
    assert!(
        after_aw.minted_memes >= 1 && after_aw.created_arrows >= 1,
        "un-quarantined TurnAssistant must mint memes and tag arrows on autowire: {after_aw:?}"
    );
}

#[test]
fn query_timeline_auto_expands_quarantined_context_assistant_and_fails_closed() {
    let vault = open_mem(ENTROPY_R);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_761_100_000_000;

    // 1. Primary `TurnUser` replying via explicit `causal.replies_to` to a quarantined
    //    `context_only` `TurnAssistant` (zero lexical overlap between query and assistant).
    add_node_with_meta(
        &vault,
        "asst_geom_b",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Does Geometry B (Relational Event Cloud) click?",
        Visibility::Public,
        Some(json!({"session_id": "sess-geom-reply", "turn_index": 1})),
        now - 40_000,
    );
    vault
        .update_local_meta("asst_geom_b", json!({"context_only": true}))
        .expect("mark asst_geom_b context_only");
    add_node_with_meta(
        &vault,
        "u_clicks",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler",
        Visibility::Public,
        Some(json!({"session_id": "sess-geom-reply", "turn_index": 2})),
        now - 39_000,
    );
    add_arrow(
        &vault,
        "arr_reply_geom_b",
        "u_clicks",
        "asst_geom_b",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        now - 39_000,
    );

    // 2. Same-session fallback (no `causal.replies_to` arrow, matching default text modality,
    //    within 30 minutes).
    add_node_with_meta(
        &vault,
        "asst_fallback_ctx",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Should we parameterize the spectral event manifold with quaternion gauge fields?",
        Visibility::Public,
        Some(json!({"session_id": "sess-geom-fallback", "turn_index": 1})),
        now - 30_000,
    );
    vault
        .update_local_meta("asst_fallback_ctx", json!({"context_only": true}))
        .expect("mark asst_fallback_ctx context_only");
    add_node_with_meta(
        &vault,
        "u_fallback_clicks",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler — push that manifold variant",
        Visibility::Public,
        Some(json!({"session_id": "sess-geom-fallback", "turn_index": 2})),
        now - 29_000,
    );

    // 3. Fail-closed traps:
    //    (a) `vault_only` `TurnAssistant` (both `replies_to` and same-session)
    add_node_with_meta(
        &vault,
        "asst_vo_trap",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "VaultOnly SECRET_GEOMETRY_DRAFT classified private assistant turn.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-vo-ctx"})),
        now - 25_000,
    );
    vault
        .update_local_meta("asst_vo_trap", json!({"context_only": true}))
        .expect("mark asst_vo_trap context_only");
    add_node_with_meta(
        &vault,
        "u_vo_trap",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler for private check",
        Visibility::Public,
        Some(json!({"session_id": "sess-vo-ctx"})),
        now - 24_000,
    );
    add_arrow(
        &vault,
        "arr_reply_vo_trap",
        "u_vo_trap",
        "asst_vo_trap",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        now - 24_000,
    );

    //    (b) `exclude_session_id` cross-session `replies_to` trap
    add_node_with_meta(
        &vault,
        "asst_excluded_ctx",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "EXCLUDED_SESSION_PROPOSAL active session context must stay hidden.",
        Visibility::Public,
        Some(json!({"session_id": "sess-excluded-ctx"})),
        now - 20_000,
    );
    vault
        .update_local_meta("asst_excluded_ctx", json!({"context_only": true}))
        .expect("mark asst_excluded_ctx context_only");
    add_node_with_meta(
        &vault,
        "u_cross_excluded_ctx",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler cross session boundary",
        Visibility::Public,
        Some(json!({"session_id": "sess-keep-cross"})),
        now - 19_000,
    );
    add_arrow(
        &vault,
        "arr_reply_excl_ctx",
        "u_cross_excluded_ctx",
        "asst_excluded_ctx",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        now - 19_000,
    );

    //    (c) Stale fallback (> 30 min gap) and modality-mismatch fallback
    add_node_with_meta(
        &vault,
        "asst_stale_ctx",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "STALE_OVER_30M_PROPOSAL ancient turn outside 30-minute window.",
        Visibility::Public,
        Some(json!({"session_id": "sess-stale-ctx"})),
        now - 3_000_000,
    );
    vault
        .update_local_meta("asst_stale_ctx", json!({"context_only": true}))
        .expect("mark asst_stale_ctx context_only");
    add_node_with_meta(
        &vault,
        "u_stale_ctx",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler stale window check",
        Visibility::Public,
        Some(json!({"session_id": "sess-stale-ctx"})),
        now - 15_000,
    );

    add_node_with_meta(
        &vault,
        "asst_voice_ctx",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "VOICE_MODALITY_MISMATCH_PROPOSAL spoken turn in voice partition.",
        Visibility::Public,
        Some(json!({"session_id": "sess-modality-ctx", "modality": "voice"})),
        now - 12_000,
    );
    vault
        .update_local_meta("asst_voice_ctx", json!({"context_only": true}))
        .expect("mark asst_voice_ctx context_only");
    add_node_with_meta(
        &vault,
        "u_text_modality_ctx",
        NodeKind::TurnUser,
        &root,
        None,
        "it clicks; hmm harder and cooler text modality check",
        Visibility::Public,
        Some(json!({"session_id": "sess-modality-ctx", "modality": "text"})),
        now - 11_000,
    );

    // Confirm `asst_geom_b` remains quarantined in default `search_field`.
    let default_search = vault
        .search_field(SearchFieldRequest {
            query: "Geometry B Relational Event Cloud".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .expect("default search for Geometry B");
    assert!(
        default_search
            .items
            .iter()
            .all(|h| h.node.id != "asst_geom_b"),
        "asst_geom_b must remain quarantined in default search_field"
    );

    // Default `query_timeline` expands both `asst_geom_b` (`replies_to`) and `asst_fallback_ctx`
    // (same-session fallback) as `is_neighbor: true, score: 0.0, human_stance: None` right before
    // their respective primary `TurnUser` hits, while failing closed on every trap.
    let tl = vault
        .query_timeline(TimelineQueryRequest {
            query: "it clicks hmm harder cooler".into(),
            until: Some(now),
            exclude_session_id: Some("sess-excluded-ctx".into()),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline with dialogue context expansion");
    assert!(!tl.abstained);
    assert!(
        tl.items
            .windows(2)
            .all(|w| (w[0].created_at, &w[0].id) <= (w[1].created_at, &w[1].id)),
        "timeline must stay sorted (created_at ASC, id ASC): {:?}",
        tl.items
    );
    let unique_ids: BTreeSet<&str> = tl.items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        unique_ids.len(),
        tl.items.len(),
        "timeline must deduplicate node IDs"
    );

    let geom_pos = tl
        .items
        .iter()
        .position(|i| i.id == "asst_geom_b")
        .expect("asst_geom_b must be expanded as dialogue context neighbor");
    let clicks_pos = tl
        .items
        .iter()
        .position(|i| i.id == "u_clicks")
        .expect("u_clicks primary hit must appear");
    assert!(
        geom_pos < clicks_pos,
        "preceding TurnAssistant must sort before u_clicks"
    );
    assert!(tl.items[geom_pos].is_neighbor);
    assert_eq!(tl.items[geom_pos].score, 0.0);
    assert_eq!(tl.items[geom_pos].human_stance, None);
    assert_eq!(tl.items[geom_pos].stance_peer_id, None);
    assert!(!tl.items[clicks_pos].is_neighbor);

    let fb_asst_pos = tl
        .items
        .iter()
        .position(|i| i.id == "asst_fallback_ctx")
        .expect("same-session fallback TurnAssistant must be expanded");
    let fb_user_pos = tl
        .items
        .iter()
        .position(|i| i.id == "u_fallback_clicks")
        .expect("u_fallback_clicks primary hit must appear");
    assert!(fb_asst_pos < fb_user_pos);
    assert!(tl.items[fb_asst_pos].is_neighbor);
    assert_eq!(tl.items[fb_asst_pos].score, 0.0);
    assert_eq!(tl.items[fb_asst_pos].human_stance, None);

    let serialized = serde_json::to_string(&tl).expect("serialize timeline");
    for forbidden in [
        "asst_vo_trap",
        "SECRET_GEOMETRY_DRAFT",
        "VaultOnly",
        "asst_excluded_ctx",
        "EXCLUDED_SESSION_PROPOSAL",
        "sess-excluded-ctx",
        "asst_stale_ctx",
        "STALE_OVER_30M_PROPOSAL",
        "asst_voice_ctx",
        "VOICE_MODALITY_MISMATCH_PROPOSAL",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "query_timeline leaked forbidden context token `{forbidden}`: {serialized}"
        );
    }

    // Explicit `kinds: [TurnUser]` must NOT inject any `TurnAssistant` context.
    let tl_user_only = vault
        .query_timeline(TimelineQueryRequest {
            query: "it clicks hmm harder cooler".into(),
            kinds: Some(vec![NodeKind::TurnUser]),
            until: Some(now),
            exclude_session_id: Some("sess-excluded-ctx".into()),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline kinds=[TurnUser]");
    assert!(!tl_user_only.abstained);
    assert!(
        tl_user_only
            .items
            .iter()
            .all(|i| i.kind == NodeKind::TurnUser),
        "kinds=[TurnUser] must not inject TurnAssistant context: {:?}",
        tl_user_only.items
    );

    // Explicit `provenance_role: "human"` must NOT inject bot `TurnAssistant` context.
    let tl_human_only = vault
        .query_timeline(TimelineQueryRequest {
            query: "it clicks hmm harder cooler".into(),
            provenance_role: Some("human".into()),
            until: Some(now),
            exclude_session_id: Some("sess-excluded-ctx".into()),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline provenance_role=human");
    assert!(!tl_human_only.abstained);
    assert!(
        tl_human_only
            .items
            .iter()
            .all(|i| i.provenance_role == "human" && i.kind == NodeKind::TurnUser),
        "provenance_role=human must not inject bot TurnAssistant context: {:?}",
        tl_human_only.items
    );

    // `expand_session_neighbors: 0` disables context expansion cleanly.
    let tl_no_expand = vault
        .query_timeline(TimelineQueryRequest {
            query: "it clicks hmm harder cooler".into(),
            until: Some(now),
            exclude_session_id: Some("sess-excluded-ctx".into()),
            expand_session_neighbors: Some(0),
            ..TimelineQueryRequest::default()
        })
        .expect("query_timeline expand_session_neighbors=0");
    assert_eq!(tl_no_expand.neighbor_count, 0);
    assert!(
        tl_no_expand
            .items
            .iter()
            .all(|i| i.kind != NodeKind::TurnAssistant),
        "expand_session_neighbors=0 must not inject TurnAssistant context"
    );
}

#[test]
fn topic_brief_human_decisions_deduplicates_simultaneous_cross_session_broadcasts() {
    let vault = open_mem(ENTROPY_S);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:assistant-capture")
        .unwrap()
        .pubkey;
    let now: i64 = 1_761_200_000_000;
    let query = "Geometry B Relational Event Cloud";

    // Neutral background blocks so FTS5 BM25 IDF stays positive.
    for i in 0..10_i64 {
        add_node_with_meta(
            &vault,
            &format!("bg_dec_{i:02}"),
            NodeKind::Block,
            &root,
            None,
            &format!("routine archival logistics ledger entry {i:02}"),
            Visibility::Public,
            None,
            now - 900_000 + i,
        );
    }

    // Simultaneous cross-session broadcast copies across forked AGY sessions `33a977f1` and
    // `eee5a8fd` within ±120s (45s apart) carrying identical normalized proposal text & stance.
    add_node_with_meta(
        &vault,
        "asst_fork_33a977f1",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Geometry B Relational Event Cloud: represent causal history as a sparse event cloud with bi-temporal anchors.",
        Visibility::Public,
        Some(json!({"session_id": "33a977f1"})),
        now - 80_000,
    );
    add_node_with_meta(
        &vault,
        "u_fork_33a977f1",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, lock in Geometry B Relational Event Cloud",
        Visibility::Public,
        Some(json!({"session_id": "33a977f1"})),
        now - 79_000,
    );
    add_arrow(
        &vault,
        "arr_fork_33a977f1",
        "u_fork_33a977f1",
        "asst_fork_33a977f1",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 79_000,
    );

    add_node_with_meta(
        &vault,
        "asst_fork_eee5a8fd",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "  Geometry B  Relational Event Cloud: represent causal history as a sparse event cloud with bi-temporal anchors. ",
        Visibility::Public,
        Some(json!({"session_id": "eee5a8fd"})),
        now - 35_000,
    );
    add_node_with_meta(
        &vault,
        "u_fork_eee5a8fd",
        NodeKind::TurnUser,
        &root,
        None,
        "yes lock it in",
        Visibility::Public,
        Some(json!({"session_id": "eee5a8fd"})),
        now - 34_000,
    );
    add_arrow(
        &vault,
        "arr_fork_eee5a8fd",
        "u_fork_eee5a8fd",
        "asst_fork_eee5a8fd",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 34_000,
    );

    // Distinct decision #2 (different proposal text, `rejected` stance, within ±120s).
    add_node_with_meta(
        &vault,
        "asst_distinct_reject",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Geometry B Relational Event Cloud alternative: flatten all events into a dense static matrix.",
        Visibility::Public,
        Some(json!({"session_id": "33a977f1"})),
        now - 50_000,
    );
    add_node_with_meta(
        &vault,
        "u_distinct_reject",
        NodeKind::TurnUser,
        &root,
        None,
        "drop that dense matrix approach",
        Visibility::Public,
        Some(json!({"session_id": "33a977f1"})),
        now - 49_000,
    );
    add_arrow(
        &vault,
        "arr_distinct_reject",
        "u_distinct_reject",
        "asst_distinct_reject",
        ArrowRole::Preference,
        ArrowType::Rejects,
        &root,
        ArrowStatus::Canon,
        None,
        now - 49_000,
    );

    // Distinct decision #3 (same proposal text & stance, > 120s apart in an earlier session:
    // must be preserved as a separate chronological decision).
    add_node_with_meta(
        &vault,
        "asst_earlier_revisit",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Geometry B Relational Event Cloud: represent causal history as a sparse event cloud with bi-temporal anchors.",
        Visibility::Public,
        Some(json!({"session_id": "sess-earlier-day"})),
        now - 400_000,
    );
    add_node_with_meta(
        &vault,
        "u_earlier_revisit",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, adopt Geometry B Relational Event Cloud for prototype",
        Visibility::Public,
        Some(json!({"session_id": "sess-earlier-day"})),
        now - 399_000,
    );
    add_arrow(
        &vault,
        "arr_earlier_revisit",
        "u_earlier_revisit",
        "asst_earlier_revisit",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        None,
        now - 399_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: query.into(),
            lens: Some(TopologyLens::Lineage),
            as_of: Some(now),
            ..TopicBriefRequest::default()
        })
        .expect("get_topic_brief with broadcast human_decisions");

    assert!(!brief.abstained);
    assert_eq!(
        brief.human_decisions.len(),
        3,
        "expected simultaneous cross-session broadcast copies (33a977f1 & eee5a8fd) to collapse to 1 while preserving distinct decisions: {:?}",
        brief.human_decisions
    );

    let fork_copies = brief
        .human_decisions
        .iter()
        .filter(|d| {
            d.assistant_node_id == "asst_fork_33a977f1"
                || d.assistant_node_id == "asst_fork_eee5a8fd"
        })
        .count();
    assert_eq!(
        fork_copies, 1,
        "forked sessions 33a977f1 and eee5a8fd within ±120s must collapse to 1 decision entry: {:?}",
        brief.human_decisions
    );
    assert!(
        brief
            .human_decisions
            .iter()
            .any(|d| d.assistant_node_id == "asst_distinct_reject" && d.stance == "rejected"),
        "distinct rejected decision must be preserved: {:?}",
        brief.human_decisions
    );
    assert!(
        brief
            .human_decisions
            .iter()
            .any(|d| d.assistant_node_id == "asst_earlier_revisit" && d.stance == "endorsed"),
        "distinct earlier decision (> 120s apart) must be preserved: {:?}",
        brief.human_decisions
    );
    assert!(
        brief
            .human_decisions
            .windows(2)
            .all(|w| w[0].created_at <= w[1].created_at),
        "lineage lens must keep deduplicated human_decisions in chronological order: {:?}",
        brief.human_decisions
    );
}

#[test]
fn bitemporal_as_of_quarantine_blocks_future_preference_unquarantine() {
    let vault = open_mem(ENTROPY_T);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:bitemp-assistant")
        .unwrap()
        .pubkey;
    let t0: i64 = 1_761_100_000_000;
    let t1: i64 = t0 + 10_000;
    let t2: i64 = t0 + 20_000;
    let t3: i64 = t0 + 30_000;

    add_node_with_meta(
        &vault,
        "u_bitemp_ctrl",
        NodeKind::TurnUser,
        &root,
        None,
        "Evaluating bitempq spectral manifold calibration baseline notes.",
        Visibility::Public,
        Some(json!({"session_id": "sess-bitemp-ctrl"})),
        t0,
    );

    // Assistant exists at `t0 + 1_000`, marked `context_only: true`, and is only endorsed later
    // at `t2`. Historical queries at `as_of = t1 < t2` must still quarantine it even though it is
    // currently endorsed at `t3`.
    add_node_with_meta(
        &vault,
        "asst_future_endorsed",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Draft bitempq spectral manifold geometry awaiting future endorsement.",
        Visibility::Public,
        Some(json!({"session_id": "sess-bitemp-future"})),
        t0 + 1_000,
    );
    vault
        .update_local_meta("asst_future_endorsed", json!({"context_only": true}))
        .expect("mark asst_future_endorsed context_only");

    add_node_with_meta(
        &vault,
        "u_endorse_t2",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, adopt that bitempq spectral manifold geometry",
        Visibility::Public,
        Some(json!({"session_id": "sess-bitemp-future"})),
        t2,
    );
    add_arrow(
        &vault,
        "arr_future_pref_t2",
        "u_endorse_t2",
        "asst_future_endorsed",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("future human endorsement at t2"),
        t2,
    );

    // Second assistant with a bounded `[t1, t2)` endorsement window: active at `t1 + 5_000`,
    // re-quarantined at `t3 >= t2`.
    add_node_with_meta(
        &vault,
        "asst_retired_endorsed",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Draft bitempq spectral manifold proposal with bounded validity window.",
        Visibility::Public,
        Some(json!({"session_id": "sess-bitemp-retired"})),
        t0 + 2_000,
    );
    vault
        .update_local_meta("asst_retired_endorsed", json!({"context_only": true}))
        .expect("mark asst_retired_endorsed context_only");

    add_node_with_meta(
        &vault,
        "u_endorse_bounded",
        NodeKind::TurnUser,
        &root,
        None,
        "temporarily adopt bitempq bounded proposal",
        Visibility::Public,
        Some(json!({"session_id": "sess-bitemp-retired"})),
        t1,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_bounded_pref_t1_t2".into(),
            source_id: "u_endorse_bounded".into(),
            target_id: "asst_retired_endorsed".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("bounded human endorsement [t1, t2)".into()),
            meta_json: None,
            valid_from: t1,
            valid_until: Some(t2),
            created_at: t1,
        })
        .expect("insert bounded preference arrow");

    // At `as_of = t1 + 5_000` (before `t2`), future endorsement at `t2` must NOT leak backward
    // to un-quarantine `asst_future_endorsed`, whereas `asst_retired_endorsed` IS active.
    let at_t1 = vault
        .search_field(SearchFieldRequest {
            query: "bitempq spectral manifold".into(),
            kinds: None,
            as_of: Some(t1 + 5_000),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("historical search at t1 + 5_000");
    let at_t1_ids: Vec<&str> = at_t1.items.iter().map(|h| h.node.id.as_str()).collect();
    assert!(
        at_t1_ids.contains(&"u_bitemp_ctrl"),
        "control hit must appear at t1: {at_t1_ids:?}"
    );
    assert!(
        !at_t1_ids.contains(&"asst_future_endorsed"),
        "future preference.prefers at t2 must NOT un-quarantine asst_future_endorsed at as_of < t2: {at_t1_ids:?}"
    );
    assert!(
        at_t1_ids.contains(&"asst_retired_endorsed"),
        "active bounded preference [t1, t2) must un-quarantine asst_retired_endorsed at t1 + 5_000: {at_t1_ids:?}"
    );

    // Explicit `kinds: Some([TurnAssistant])` at `t1 + 5_000` still surfaces `asst_future_endorsed`.
    let explicit_t1 = vault
        .search_field(SearchFieldRequest {
            query: "bitempq spectral manifold".into(),
            kinds: Some(vec![NodeKind::TurnAssistant]),
            as_of: Some(t1 + 5_000),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("explicit TurnAssistant search at t1 + 5_000");
    assert!(
        explicit_t1
            .items
            .iter()
            .any(|h| h.node.id == "asst_future_endorsed"),
        "explicit TurnAssistant filter must still surface asst_future_endorsed at t1"
    );

    // At `as_of = t3` (after `t2`), `asst_future_endorsed` IS un-quarantined while
    // `asst_retired_endorsed` (retired at `t2`) is quarantined again.
    let at_t3 = vault
        .search_field(SearchFieldRequest {
            query: "bitempq spectral manifold".into(),
            kinds: None,
            as_of: Some(t3),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("search at t3");
    let at_t3_ids: Vec<&str> = at_t3.items.iter().map(|h| h.node.id.as_str()).collect();
    assert!(
        at_t3_ids.contains(&"asst_future_endorsed"),
        "asst_future_endorsed must be un-quarantined at as_of = t3 > t2: {at_t3_ids:?}"
    );
    assert!(
        !at_t3_ids.contains(&"asst_retired_endorsed"),
        "retired preference (valid_until = t2) must re-quarantine asst_retired_endorsed at as_of = t3: {at_t3_ids:?}"
    );
}

#[test]
fn pruned_or_vault_only_turn_user_source_requarantines_context_only_assistant() {
    let vault = open_mem(ENTROPY_U);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:requar-assistant")
        .unwrap()
        .pubkey;
    let now: i64 = 1_761_200_000_000;

    add_node_with_meta(
        &vault,
        "u_requar_ctrl",
        NodeKind::TurnUser,
        &root,
        None,
        "Control requarq lattice calibration prompt.",
        Visibility::Public,
        Some(json!({"session_id": "sess-requar-ctrl"})),
        now - 100_000,
    );

    // Case A: Endorsing `TurnUser` will be flipped to `vault_only`.
    add_node_with_meta(
        &vault,
        "asst_vo_src",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Exploring requarq #vo-src-tag lattice draft A.",
        Visibility::Public,
        Some(json!({"session_id": "sess-requar-vo"})),
        now - 80_000,
    );
    vault
        .update_local_meta("asst_vo_src", json!({"context_only": true}))
        .expect("mark asst_vo_src context_only");
    add_node_with_meta(
        &vault,
        "u_vo_src",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, adopt requarq lattice draft A",
        Visibility::Public,
        Some(json!({"session_id": "sess-requar-vo"})),
        now - 79_000,
    );
    add_arrow(
        &vault,
        "arr_pref_vo_src",
        "u_vo_src",
        "asst_vo_src",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("human endorsed draft A"),
        now - 79_000,
    );

    // Case B: Endorsing `TurnUser` will be soft-pruned (`local_meta_json.ui_state = "pruned"`).
    add_node_with_meta(
        &vault,
        "asst_pruned_src",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Exploring requarq #pruned-src-tag lattice draft B.",
        Visibility::Public,
        Some(json!({"session_id": "sess-requar-pruned"})),
        now - 70_000,
    );
    vault
        .update_local_meta("asst_pruned_src", json!({"context_only": true}))
        .expect("mark asst_pruned_src context_only");
    add_node_with_meta(
        &vault,
        "u_pruned_src",
        NodeKind::TurnUser,
        &root,
        None,
        "yes, adopt requarq lattice draft B",
        Visibility::Public,
        Some(json!({"session_id": "sess-requar-pruned"})),
        now - 69_000,
    );
    add_arrow(
        &vault,
        "arr_pref_pruned_src",
        "u_pruned_src",
        "asst_pruned_src",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("human endorsed draft B"),
        now - 69_000,
    );

    // Baseline: while both endorsing `TurnUser` sources are readable, both assistants are
    // un-quarantined in default `search_field` and `list_unembedded_nodes`.
    let before_search = vault
        .search_field(SearchFieldRequest {
            query: "requarq lattice".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("baseline search before source hide/prune");
    let before_ids: Vec<&str> = before_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(
        before_ids.contains(&"asst_vo_src") && before_ids.contains(&"asst_pruned_src"),
        "readable human TurnUser sources must initially un-quarantine both assistants: {before_ids:?}"
    );
    let before_unembedded: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "nomic-embed-text".into(),
            limit: Some(128),
        })
        .expect("baseline list_unembedded_nodes")
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(before_unembedded.contains("asst_vo_src"));
    assert!(before_unembedded.contains("asst_pruned_src"));

    // Mark `u_vo_src` as `vault_only` and `u_pruned_src` as `ui_state = "pruned"`.
    vault
        .set_visibility("u_vo_src", Visibility::VaultOnly)
        .expect("mark u_vo_src vault_only");
    vault
        .update_local_meta("u_pruned_src", json!({"ui_state": "pruned"}))
        .expect("mark u_pruned_src pruned");

    // 1. Default `search_field` must re-quarantine both assistants (while explicit
    //    `kinds: Some([TurnAssistant])` still returns them because the assistants themselves remain
    //    readable).
    let after_search = vault
        .search_field(SearchFieldRequest {
            query: "requarq lattice".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("default search after source hide/prune");
    let after_ids: Vec<&str> = after_search
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(after_ids.contains(&"u_requar_ctrl"));
    assert!(
        !after_ids.contains(&"asst_vo_src") && !after_ids.contains(&"asst_pruned_src"),
        "vault_only/pruned endorsing TurnUser must re-quarantine context_only assistants in default search: {after_ids:?}"
    );

    let explicit_after = vault
        .search_field(SearchFieldRequest {
            query: "requarq lattice".into(),
            kinds: Some(vec![NodeKind::TurnAssistant]),
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("explicit TurnAssistant search after source hide/prune");
    let explicit_ids: Vec<&str> = explicit_after
        .items
        .iter()
        .map(|h| h.node.id.as_str())
        .collect();
    assert!(
        explicit_ids.contains(&"asst_vo_src") && explicit_ids.contains(&"asst_pruned_src"),
        "explicit TurnAssistant search should still see the readable assistants: {explicit_ids:?}"
    );

    // 2. `list_unembedded_nodes` must re-quarantine both assistants.
    let after_unembedded: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "nomic-embed-text".into(),
            limit: Some(128),
        })
        .expect("list_unembedded_nodes after source hide/prune")
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(
        !after_unembedded.contains("asst_vo_src") && !after_unembedded.contains("asst_pruned_src"),
        "vault_only/pruned endorsing TurnUser must re-quarantine assistants in list_unembedded_nodes: {after_unembedded:?}"
    );

    // 3. `autowire_node` and `compile_ontology` must refuse to mint memes / wire `tagged_with`
    //    arrows for either re-quarantined assistant.
    for aid in ["asst_vo_src", "asst_pruned_src"] {
        let rep = vault.autowire_node(aid).expect("autowire requarantined");
        assert_eq!(rep.minted_memes, 0, "{aid} must mint 0 memes: {rep:?}");
        assert_eq!(rep.reused_memes, 0, "{aid} must reuse 0 memes: {rep:?}");
        assert_eq!(rep.created_arrows, 0, "{aid} must create 0 arrows: {rep:?}");
    }
    let _ = vault
        .compile_ontology(CompileOntologyRequest::default())
        .expect("compile_ontology after source hide/prune");
    for aid in ["asst_vo_src", "asst_pruned_src"] {
        let sub = vault
            .get_node_subgraph(aid)
            .expect("get_node_subgraph")
            .expect("assistant exists");
        assert!(
            sub.arrows
                .iter()
                .all(|sa| sa.arrow.arrow_type != ArrowType::TaggedWith),
            "compile_ontology must not wire tagged_with onto re-quarantined {aid}: {:?}",
            sub.arrows
        );
    }
}

#[test]
fn human_attested_bot_preference_unquarantines_and_surfaces_across_brief_timeline_densify() {
    let vault = open_mem(ENTROPY_V);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:attested-stance-asst")
        .unwrap()
        .pubkey;
    let now = now_ms();

    add_node_with_meta(
        &vault,
        "blk_attested_ctrl",
        NodeKind::Block,
        &root,
        None,
        "Background calibration note on attestedstanceq spectral geometry invariants.",
        Visibility::Public,
        None,
        now - 80_000,
    );
    add_node_with_meta(
        &vault,
        "meme_attested_geom",
        NodeKind::Meme,
        &root,
        None,
        "attested geometry",
        Visibility::Public,
        None,
        now - 70_000,
    );
    add_node_with_meta(
        &vault,
        "asst_bot_stance",
        NodeKind::TurnAssistant,
        &bot,
        None,
        "Adopting the attestedstanceq spectral geometry proposal aligns #attested-geometry-hub with bi-temporal causal invariance across vault reads.",
        Visibility::Public,
        Some(json!({"session_id": "sess-attested-stance"})),
        now - 60_000,
    );
    vault
        .update_local_meta("asst_bot_stance", json!({"context_only": true}))
        .expect("mark asst_bot_stance context_only");

    // Human `TurnUser` with zero lexical overlap against `attestedstanceq` so surfacing it in
    // `TopicBrief.human_decisions` and `query_timeline` proves un-quarantine + preference pairing.
    add_node_with_meta(
        &vault,
        "u_human_stance",
        NodeKind::TurnUser,
        &root,
        None,
        "Yes, adopt that architectural direction cleanly.",
        Visibility::Public,
        Some(json!({"session_id": "sess-attested-stance"})),
        now - 50_000,
    );

    // Embed ONLY `meme_attested_geom` and `asst_bot_stance` under `"nomic-embed-text"` so
    // `densify_graph` semantic `#meme` linking isolates admission of `asst_bot_stance`.
    let shared_vec = unit_vec_2d(1.0, 0.0);
    vault
        .upsert_semantic_embedding("meme_attested_geom", &shared_vec, "nomic-embed-text")
        .expect("embed meme_attested_geom");
    vault
        .upsert_semantic_embedding("asst_bot_stance", &shared_vec, "nomic-embed-text")
        .expect("embed asst_bot_stance");

    // Bot proposes `preference.prefers` (`status = 'proposed'`, `author_role = 'bot'`).
    let proposed = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: "u_human_stance".into(),
            target_id: "asst_bot_stance".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            rationale: "bot detected human endorsement of spectral geometry proposal".into(),
        })
        .expect("bot propose preference.prefers arrow");
    assert_eq!(proposed.status, ArrowStatus::Proposed);

    // Before `attest_arrow(Canon)`: bot-proposed preference must NOT un-quarantine or admit into
    // `search_field`, `list_unembedded_nodes`, `TopicBrief.human_decisions`, `autowire`, or `densify`.
    let pre_search = vault
        .search_field(SearchFieldRequest {
            query: "attestedstanceq spectral geometry".into(),
            kinds: None,
            as_of: Some(proposed.created_at + 1_000),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("pre-attest search_field");
    assert!(
        pre_search
            .items
            .iter()
            .all(|h| h.node.id != "asst_bot_stance"),
        "unattested bot-proposed preference must keep asst_bot_stance quarantined: {:?}",
        pre_search
            .items
            .iter()
            .map(|h| &h.node.id)
            .collect::<Vec<_>>()
    );
    let pre_unembedded: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "bge-m3".into(),
            limit: Some(128),
        })
        .expect("pre-attest list_unembedded_nodes")
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(!pre_unembedded.contains("asst_bot_stance"));

    let pre_aw = vault
        .autowire_node("asst_bot_stance")
        .expect("pre-attest autowire");
    assert_eq!(pre_aw.minted_memes, 0);
    assert_eq!(pre_aw.created_arrows, 0);

    let pre_densify = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            dry_run: true,
            ..DensifyGraphRequest::default()
        })
        .expect("pre-attest densify_graph dry_run");
    assert_eq!(
        pre_densify.semantic_meme_arrows, 0,
        "unattested bot-proposed preference must not admit TurnAssistant into densify_graph: {pre_densify:?}"
    );

    let pre_brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "attestedstanceq spectral geometry".into(),
            as_of: Some(proposed.created_at + 1_000),
            ..TopicBriefRequest::default()
        })
        .expect("pre-attest get_topic_brief");
    assert!(
        pre_brief
            .human_decisions
            .iter()
            .all(|d| d.assistant_node_id != "asst_bot_stance"),
        "unattested bot preference must not appear in TopicBrief.human_decisions: {:?}",
        pre_brief.human_decisions
    );

    // Human canonizes the bot-proposed preference arrow via `attest_arrow(Canon)`.
    let attested = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: proposed.id.clone(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .expect("human attest bot preference arrow");
    assert_eq!(attested.arrow.status, ArrowStatus::Canon);
    let t_before_attest = attested.attestation.created_at - 1;
    let t_after_attest = attested.attestation.created_at + 1_000;

    // Strictly before `attestation.created_at`, the assistant must remain quarantined.
    let before_att_ts = vault
        .search_field(SearchFieldRequest {
            query: "attestedstanceq spectral geometry".into(),
            kinds: None,
            as_of: Some(t_before_attest),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("search strictly before attestation.created_at");
    assert!(
        before_att_ts
            .items
            .iter()
            .all(|h| h.node.id != "asst_bot_stance"),
        "bi-temporal search before attestation.created_at must keep asst_bot_stance quarantined"
    );

    // 1. Default `search_field` after attestation must un-quarantine `asst_bot_stance`.
    let post_search = vault
        .search_field(SearchFieldRequest {
            query: "attestedstanceq spectral geometry".into(),
            kinds: None,
            as_of: Some(t_after_attest),
            min_score: Some(0.01),
            limit: Some(20),
            query_embedding: None,
        })
        .expect("post-attest search_field");
    assert!(
        post_search
            .items
            .iter()
            .any(|h| h.node.id == "asst_bot_stance"),
        "human-attested bot preference must un-quarantine asst_bot_stance in default search: {:?}",
        post_search
            .items
            .iter()
            .map(|h| &h.node.id)
            .collect::<Vec<_>>()
    );

    // 2. `list_unembedded_nodes` must now include `asst_bot_stance`.
    let post_unembedded: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "bge-m3".into(),
            limit: Some(128),
        })
        .expect("post-attest list_unembedded_nodes")
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(
        post_unembedded.contains("asst_bot_stance"),
        "human-attested bot preference must un-quarantine asst_bot_stance in list_unembedded_nodes"
    );

    // 3. `TopicBrief.human_decisions` must surface the human-attested bot decision.
    let post_brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "attestedstanceq spectral geometry".into(),
            as_of: Some(t_after_attest),
            ..TopicBriefRequest::default()
        })
        .expect("post-attest get_topic_brief");
    assert!(
        post_brief.human_decisions.iter().any(|d| {
            d.assistant_node_id == "asst_bot_stance"
                && d.user_node_id == "u_human_stance"
                && d.stance == "endorsed"
        }),
        "human-attested bot preference must surface in TopicBrief.human_decisions: {:?}",
        post_brief.human_decisions
    );

    // 4. `query_timeline` must pair `asst_bot_stance` and `u_human_stance` with `endorsed`.
    let post_tl = vault
        .query_timeline(TimelineQueryRequest {
            query: "attestedstanceq spectral geometry".into(),
            until: Some(t_after_attest),
            min_score: Some(0.01),
            ..TimelineQueryRequest::default()
        })
        .expect("post-attest query_timeline");
    let asst_tl = post_tl
        .items
        .iter()
        .find(|i| i.id == "asst_bot_stance")
        .expect("asst_bot_stance must appear in query_timeline");
    let user_tl = post_tl
        .items
        .iter()
        .find(|i| i.id == "u_human_stance")
        .expect("u_human_stance must be paired into query_timeline");
    assert_eq!(asst_tl.human_stance.as_deref(), Some("endorsed"));
    assert_eq!(asst_tl.stance_peer_id.as_deref(), Some("u_human_stance"));
    assert_eq!(user_tl.human_stance.as_deref(), Some("endorsed"));
    assert_eq!(user_tl.stance_peer_id.as_deref(), Some("asst_bot_stance"));

    // 5. `densify_graph` must admit `asst_bot_stance` and wire `tagged_with` -> `meme_attested_geom`.
    let post_densify = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            dry_run: false,
            ..DensifyGraphRequest::default()
        })
        .expect("post-attest densify_graph");
    assert!(
        post_densify.semantic_meme_arrows >= 1,
        "human-attested bot preference must admit TurnAssistant into densify_graph: {post_densify:?}"
    );
    let densify_sub = vault
        .get_node_subgraph("asst_bot_stance")
        .expect("get_node_subgraph after densify")
        .expect("asst_bot_stance exists");
    assert!(
        densify_sub.arrows.iter().any(|sa| {
            sa.arrow.arrow_type == ArrowType::TaggedWith
                && sa.arrow.source_id == "asst_bot_stance"
                && sa.arrow.target_id == "meme_attested_geom"
        }),
        "densify_graph must wire tagged_with arrow from asst_bot_stance to meme_attested_geom: {:?}",
        densify_sub.arrows
    );

    // 6. `autowire_node` must un-quarantine `asst_bot_stance` and mint `#attested-geometry-hub`.
    let post_aw = vault
        .autowire_node("asst_bot_stance")
        .expect("post-attest autowire_node");
    assert!(
        post_aw.minted_memes >= 1 && post_aw.created_arrows >= 1,
        "human-attested bot preference must allow autowire_node to mint memes/arrows: {post_aw:?}"
    );
}

#[test]
fn topic_brief_separates_canon_human_decisions_from_tentative_decisions_and_surfaces_chat_dpo() {
    let vault = open_mem([0x88; 32]);
    let root = vault.root_actor().unwrap().pubkey;
    let neon = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
        .unwrap()
        .pubkey;
    let clf = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:deepseek-chat")
        .unwrap()
        .pubkey;
    let now = 1_798_650_000_000i64;

    // Pair 1: canon human `prefers` on Songlin outreach.
    add_node_with_meta(
        &vault,
        "asst_songlin_ok",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "Songlin RoPE outreach plan: send the X DM first and hold the Gmail draft as backup.",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin", "model": "gemini-4-neon-xhigh"})),
        now - 10_000,
    );
    add_node_with_meta(
        &vault,
        "u_songlin_ok",
        NodeKind::TurnUser,
        &root,
        None,
        "ok proceed with Songlin DM plan",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin"})),
        now - 9_000,
    );
    add_arrow(
        &vault,
        "arr_canon_pref_songlin",
        "u_songlin_ok",
        "asst_songlin_ok",
        ArrowRole::Preference,
        ArrowType::Prefers,
        &root,
        ArrowStatus::Canon,
        Some("human endorsement"),
        now - 9_000,
    );

    // Pair 2: high-confidence (>= 0.80) bot `proposed` `stet:refines` on Songlin DM voice.
    add_node_with_meta(
        &vault,
        "asst_songlin_draft",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "Hey Songlin — as an independent researcher working with LLM assistance, I built State-Gated RoPE.",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin", "model": "gemini-4-neon-xhigh"})),
        now - 6_000,
    );
    add_node_with_meta(
        &vault,
        "u_songlin_refine",
        NodeKind::TurnUser,
        &root,
        None,
        "drop the independent researcher label and LLM assistance for Songlin, start straight with the RoPE story",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin"})),
        now - 5_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_prop_refine_songlin".into(),
            source_id: "u_songlin_refine".into(),
            target_id: "asst_songlin_draft".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:refines".into()),
            author_pubkey: clf.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("User strips self-labels and opens with the technical story.".into()),
            meta_json: Some(
                json!({
                    "stance_classifier": "llm",
                    "stance": "refine",
                    "confidence": 0.93,
                    "model": "deepseek-chat",
                })
                .to_string(),
            ),
            valid_from: now - 5_000,
            valid_until: None,
            created_at: now - 5_000,
        })
        .unwrap();

    // Pair 3: sub-threshold (0.74 < 0.80) bot `proposed` `rejects` -> must NOT appear!
    add_node_with_meta(
        &vault,
        "asst_songlin_low",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "Songlin RoPE low-confidence candidate draft.",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin"})),
        now - 4_000,
    );
    add_node_with_meta(
        &vault,
        "u_songlin_low",
        NodeKind::TurnUser,
        &root,
        None,
        "hmm maybe revisit Songlin RoPE draft later",
        Visibility::Public,
        Some(json!({"session_id": "sess-songlin"})),
        now - 3_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_prop_low_songlin".into(),
            source_id: "u_songlin_low".into(),
            target_id: "asst_songlin_low".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: clf.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("Low confidence".into()),
            meta_json: Some(
                json!({
                    "stance_classifier": "llm",
                    "stance": "reject",
                    "confidence": 0.74,
                    "model": "deepseek-chat",
                })
                .to_string(),
            ),
            valid_from: now - 3_000,
            valid_until: None,
            created_at: now - 3_000,
        })
        .unwrap();

    // Pair 4: `vault_only` proposed rejection -> must NEVER leak!
    add_node_with_meta(
        &vault,
        "asst_songlin_secret",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "SECRET_VAULT_ONLY_SONGLIN_DRAFT never leak",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret"})),
        now - 2_000,
    );
    add_node_with_meta(
        &vault,
        "u_songlin_secret",
        NodeKind::TurnUser,
        &root,
        None,
        "drop SECRET_VAULT_ONLY_SONGLIN_DRAFT completely",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-secret"})),
        now - 1_000,
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "Songlin RoPE".into(),
            as_of: Some(now),
            ..Default::default()
        })
        .expect("get_topic_brief Songlin RoPE");

    // `human_decisions` remains strictly canon-only!
    assert_eq!(brief.human_decisions.len(), 1);
    assert_eq!(brief.human_decisions[0].stance, "endorsed");
    assert_eq!(brief.human_decisions[0].user_node_id, "u_songlin_ok");

    // `tentative_decisions` surfaces ONLY high-conf (>= 0.80) proposed pushback with rationale & provenance!
    assert_eq!(
        brief.tentative_decisions.len(),
        1,
        "tentative_decisions={:?}",
        brief.tentative_decisions
    );
    let td = &brief.tentative_decisions[0];
    assert_eq!(td.stance, "refined");
    assert_eq!(td.status, "proposed");
    assert_eq!(td.arrow_id, "arr_prop_refine_songlin");
    assert_eq!(td.confidence, 0.93);
    assert_eq!(td.classifier_model.as_deref(), Some("deepseek-chat"));
    assert!(td
        .rationale
        .as_deref()
        .is_some_and(|r| r.contains("strips self-labels")));
    assert_eq!(td.user_node_id, "u_songlin_refine");

    // `as_of` before `arr_prop_refine_songlin` hides it cleanly.
    let earlier = vault
        .get_topic_brief(TopicBriefRequest {
            query: "Songlin RoPE".into(),
            as_of: Some(now - 8_000),
            ..Default::default()
        })
        .unwrap();
    assert!(earlier.tentative_decisions.is_empty());

    // Zero vault_only leakage.
    let wire = serde_json::to_string(&brief).unwrap();
    assert!(!wire.contains("SECRET_VAULT_ONLY_SONGLIN_DRAFT"));
}

#[test]
fn assistant_refines_unquarantine_context_search_embedding_timeline_brief_and_doctor_dedup() {
    let vault = open_mem([0x89; 32]);
    let root = vault.root_actor().unwrap().pubkey;
    let generic_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .unwrap()
        .pubkey;
    let neon = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
        .unwrap()
        .pubkey;
    let clf = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:deepseek-chat")
        .unwrap()
        .pubkey;
    let now = 1_798_700_000_000i64;

    // 1. Canon `associative.stet:refines` must un-quarantine a `context_only` `TurnAssistant`
    //    across default `search_field` and default `list_unembedded_nodes` (bi-temporally).
    add_node_with_meta(
        &vault,
        "asst_canon_refines",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "ZephyrSplitKProposal recommends a two-pass reduction kernel for FP8 attention.",
        Visibility::Public,
        Some(json!({"session_id": "sess-refines", "model": "gemini-4-neon-xhigh"})),
        now - 50_000,
    );
    vault
        .update_local_meta("asst_canon_refines", json!({"context_only": true}))
        .unwrap();
    add_node_with_meta(
        &vault,
        "u_canon_refines",
        NodeKind::TurnUser,
        &root,
        None,
        "Keep the reduction kernel but switch the accumulator to FP32.",
        Visibility::Public,
        Some(json!({"session_id": "sess-refines"})),
        now - 45_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "arr_canon_refines".into(),
            source_id: "u_canon_refines".into(),
            target_id: "asst_canon_refines".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:refines".into()),
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("human refined accumulator precision".into()),
            meta_json: None,
            valid_from: now - 45_000,
            valid_until: None,
            created_at: now - 45_000,
        })
        .unwrap();

    // Before canon `stet:refines`, `asst_canon_refines` stays quarantined.
    let before_refines = vault
        .search_field(SearchFieldRequest {
            query: "ZephyrSplitKProposal FP8 attention".into(),
            kinds: None,
            as_of: Some(now - 48_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(before_refines
        .items
        .iter()
        .all(|h| h.node.id != "asst_canon_refines"));

    // After canon `stet:refines`, `asst_canon_refines` is un-quarantined in default `search_field`
    // and default `list_unembedded_nodes`.
    let after_refines = vault
        .search_field(SearchFieldRequest {
            query: "ZephyrSplitKProposal FP8 attention".into(),
            kinds: None,
            as_of: Some(now),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        after_refines
            .items
            .iter()
            .any(|h| h.node.id == "asst_canon_refines"),
        "canon stet:refines must un-quarantine TurnAssistant in default search_field"
    );
    let default_unemb: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "bge-m3".into(),
            limit: Some(128),
        })
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(default_unemb.contains("asst_canon_refines"));

    // 2. Un-stanced `context_only` `TurnAssistant` with LLM-only term (`TritonSplitKDecode`):
    //    - quarantined in default `search_field` AND default `list_unembedded_nodes`
    //    - retrieved by `search_field_with_options(include_assistant_context: Some(true))`
    //    - embedded by `list_unembedded_nodes_with_context(..., true)` (while `vault_only` stays excluded)
    //    - surfaced in `query_timeline` WITH its reacting `TurnUser` and `tentative_stance`!
    add_node_with_meta(
        &vault,
        "u_ask_triton",
        NodeKind::TurnUser,
        &root,
        None,
        "How should we accelerate single-batch inference latency?",
        Visibility::Public,
        Some(json!({"session_id": "sess-triton", "turn_index": 0})),
        now - 30_000,
    );
    add_node_with_meta(
        &vault,
        "asst_triton_ctx",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "Use a custom TritonSplitKDecode kernel to parallelize across KV blocks at batch=1.",
        Visibility::Public,
        Some(json!({"session_id": "sess-triton", "turn_index": 0, "model": "gemini-4-neon-xhigh"})),
        now - 29_000,
    );
    vault
        .update_local_meta("asst_triton_ctx", json!({"context_only": true}))
        .unwrap();
    add_node_with_meta(
        &vault,
        "u_react_triton",
        NodeKind::TurnUser,
        &root,
        None,
        "ok lets proceed with that kernel implementation",
        Visibility::Public,
        Some(json!({"session_id": "sess-triton", "turn_index": 1})),
        now - 28_000,
    );
    add_arrow(
        &vault,
        "arr_reply_a_triton",
        "asst_triton_ctx",
        "u_ask_triton",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        now - 29_000,
    );
    add_arrow(
        &vault,
        "arr_reply_u_triton",
        "u_react_triton",
        "asst_triton_ctx",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        &root,
        ArrowStatus::Canon,
        None,
        now - 28_000,
    );
    // High-conf proposed `prefers` (`endorsed`) + `vault_only` trap + unscored proposed trap.
    vault
        .insert_arrow(NewArrow {
            id: "arr_prop_endorse_triton".into(),
            source_id: "u_react_triton".into(),
            target_id: "asst_triton_ctx".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: clf.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("User approved the TritonSplitKDecode kernel plan.".into()),
            meta_json: Some(
                json!({
                    "stance_classifier": "llm",
                    "stance": "endorse",
                    "confidence": 0.91,
                    "model": "deepseek-chat",
                })
                .to_string(),
            ),
            valid_from: now - 28_000,
            valid_until: None,
            created_at: now - 28_000,
        })
        .unwrap();

    // Pure un-stanced `context_only` assistant + `vault_only` `context_only` assistant.
    add_node_with_meta(
        &vault,
        "asst_pure_ctx",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "PureContextOnlyNote discussing QK-Norm stability across 100k tokens.",
        Visibility::Public,
        Some(json!({"session_id": "sess-pure-ctx", "model": "gemini-4-neon-xhigh"})),
        now - 25_000,
    );
    vault
        .update_local_meta("asst_pure_ctx", json!({"context_only": true}))
        .unwrap();
    add_node_with_meta(
        &vault,
        "asst_vo_ctx",
        NodeKind::TurnAssistant,
        &neon,
        None,
        "SECRET_TRITON_VAULT_ONLY TritonSplitKDecode PureContextOnlyNote",
        Visibility::VaultOnly,
        Some(json!({"session_id": "sess-vo"})),
        now - 24_000,
    );
    vault
        .update_local_meta("asst_vo_ctx", json!({"context_only": true}))
        .unwrap();

    // Default `search_field` quarantines `asst_pure_ctx`; `include_assistant_context: true` finds it.
    let q_default = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "PureContextOnlyNote QK-Norm".into(),
            as_of: Some(now),
            min_score: Some(0.01),
            ..Default::default()
        })
        .unwrap();
    assert!(q_default.items.iter().all(|h| h.node.id != "asst_pure_ctx"));

    let q_with_ctx = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "PureContextOnlyNote QK-Norm".into(),
            as_of: Some(now),
            include_assistant_context: Some(true),
            min_score: Some(0.01),
            ..Default::default()
        })
        .unwrap();
    assert!(q_with_ctx
        .items
        .iter()
        .any(|h| h.node.id == "asst_pure_ctx"));
    assert!(q_with_ctx.items.iter().all(|h| h.node.id != "asst_vo_ctx"));

    // `annotate_compact_search_result` attaches `model` and `tentative_stance` on `asst_triton_ctx`.
    let q_triton_raw = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "TritonSplitKDecode".into(),
            as_of: Some(now),
            include_assistant_context: Some(true),
            min_score: Some(0.01),
            ..Default::default()
        })
        .unwrap();
    let q_triton_compact = vault
        .annotate_compact_search_result(CompactSearchFieldResult::from_result(q_triton_raw, None))
        .unwrap();
    let triton_hit = q_triton_compact
        .items
        .iter()
        .find(|i| i.id == "asst_triton_ctx")
        .expect("asst_triton_ctx hit");
    assert_eq!(triton_hit.model.as_deref(), Some("gemini-4-neon-xhigh"));
    assert_eq!(triton_hit.human_stance, None);
    assert_eq!(triton_hit.tentative_stance.as_deref(), Some("endorsed"));
    assert_eq!(
        triton_hit.tentative_stance_peer_id.as_deref(),
        Some("u_react_triton")
    );
    assert_eq!(triton_hit.tentative_stance_confidence, Some(0.91));

    // Embedding eligibility: default excludes `asst_pure_ctx`, `include_context_only=true` includes
    // it while excluding `asst_vo_ctx`.
    let unemb_default: BTreeSet<String> = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "bge-m3".into(),
            limit: Some(128),
        })
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(!unemb_default.contains("asst_pure_ctx"));
    assert!(
        unemb_default.contains("asst_triton_ctx"),
        "high-conf proposed stanced assistant should be eligible in default unembedded list"
    );
    assert!(!unemb_default.contains("asst_vo_ctx"));

    let unemb_with_ctx: BTreeSet<String> = vault
        .list_unembedded_nodes_with_context(
            ListUnembeddedNodesRequest {
                model: "bge-m3".into(),
                limit: Some(128),
            },
            true,
        )
        .unwrap()
        .items
        .into_iter()
        .map(|i| i.node_id)
        .collect();
    assert!(unemb_with_ctx.contains("asst_pure_ctx"));
    assert!(!unemb_with_ctx.contains("asst_vo_ctx"));

    // 3. `query_timeline` on LLM-only term (`"TritonSplitKDecode"`) retrieves `asst_triton_ctx`
    //    AND expands reacting `u_react_triton` with `tentative_stance: "endorsed"` and `model`.
    let tl_triton = vault
        .query_timeline(TimelineQueryRequest {
            query: "TritonSplitKDecode".into(),
            until: Some(now),
            min_score: Some(0.01),
            ..Default::default()
        })
        .unwrap();
    let tl_asst = tl_triton
        .items
        .iter()
        .find(|i| i.id == "asst_triton_ctx")
        .expect("LLM-only query must retrieve asst_triton_ctx");
    let tl_react = tl_triton
        .items
        .iter()
        .find(|i| i.id == "u_react_triton")
        .expect("reacting TurnUser must be paired/expanded");
    assert_eq!(tl_asst.model.as_deref(), Some("gemini-4-neon-xhigh"));
    assert_eq!(tl_asst.human_stance, None);
    assert_eq!(tl_asst.tentative_stance.as_deref(), Some("endorsed"));
    assert_eq!(
        tl_asst.tentative_stance_peer_id.as_deref(),
        Some("u_react_triton")
    );
    assert_eq!(tl_react.tentative_stance.as_deref(), Some("endorsed"));
    assert_eq!(
        tl_react.tentative_stance_peer_id.as_deref(),
        Some("asst_triton_ctx")
    );
    assert!(!serde_json::to_string(&tl_triton)
        .unwrap()
        .contains("SECRET_TRITON_VAULT_ONLY"));

    // Bidirectional following-assistant expansion: searching the user's opening prompt expands
    // the following `TurnAssistant` reply (`asst_triton_ctx`).
    let tl_open = vault
        .query_timeline(TimelineQueryRequest {
            query: "accelerate single-batch inference latency".into(),
            until: Some(now),
            min_score: Some(0.01),
            ..Default::default()
        })
        .unwrap();
    assert!(tl_open.items.iter().any(|i| i.id == "u_ask_triton"));
    assert!(
        tl_open.items.iter().any(|i| i.id == "asst_triton_ctx"),
        "query_timeline must expand following TurnAssistant reply after matched user prompt: {:?}",
        tl_open.items
    );

    // 4. `get_topic_brief` includes high-conf proposed `prefers` ("endorsed") with `model`, AND
    //    deduplicates duplicate assistant copies on the same `user_node_id`.
    let dup_prefix =
        "OutreachProposal: send a 10-tweet thread plus cold Gmail note to Tri and Keller.";
    add_node_with_meta(
        &vault,
        "asst_dup_unmodeled",
        NodeKind::TurnAssistant,
        &generic_bot,
        None,
        dup_prefix,
        Visibility::Public,
        Some(json!({"session_id": "sess-dup-doc", "turn_index": 1})),
        now - 15_000,
    );
    add_node_with_meta(
        &vault,
        "asst_dup_modeled",
        NodeKind::TurnAssistant,
        &neon,
        None,
        &format!("{dup_prefix} Plus expanded rationale."),
        Visibility::Public,
        Some(
            json!({"session_id": "sess-dup-doc", "turn_index": 1, "model": "gemini-4-neon-xhigh"}),
        ),
        now - 15_000,
    );
    add_node_with_meta(
        &vault,
        "u_dup_reject",
        NodeKind::TurnUser,
        &root,
        None,
        "forget the OutreachProposal tweet thread; patch the Tri Keller Gmail note only",
        Visibility::Public,
        Some(json!({"session_id": "sess-dup-doc", "turn_index": 2})),
        now - 14_000,
    );
    // Two conflicting proposed stances from the same user turn onto the duplicate assistant copies!
    vault
        .insert_arrow(NewArrow {
            id: "arr_dup_prop_reject".into(),
            source_id: "u_dup_reject".into(),
            target_id: "asst_dup_modeled".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: clf.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("Rejected tweet thread.".into()),
            meta_json: Some(
                json!({"stance_classifier": "llm", "stance": "reject", "confidence": 0.95, "model": "deepseek-chat"}).to_string(),
            ),
            valid_from: now - 14_000,
            valid_until: None,
            created_at: now - 14_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_dup_prop_refine".into(),
            source_id: "u_dup_reject".into(),
            target_id: "asst_dup_unmodeled".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:refines".into()),
            author_pubkey: clf,
            status: ArrowStatus::Proposed,
            rationale: Some("Refined email only.".into()),
            meta_json: Some(
                json!({"stance_classifier": "llm", "stance": "refine", "confidence": 0.80, "model": "deepseek-chat"}).to_string(),
            ),
            valid_from: now - 14_000,
            valid_until: None,
            created_at: now - 14_000,
        })
        .unwrap();

    let brief_triton = vault
        .get_topic_brief(TopicBriefRequest {
            query: "TritonSplitKDecode kernel implementation".into(),
            as_of: Some(now),
            ..Default::default()
        })
        .unwrap();
    assert!(
        brief_triton.tentative_decisions.iter().any(|td| {
            td.user_node_id == "u_react_triton"
                && td.stance == "endorsed"
                && td.model.as_deref() == Some("gemini-4-neon-xhigh")
        }),
        "get_topic_brief must include high-conf proposed endorsement with model: {:?}",
        brief_triton.tentative_decisions
    );

    let brief_dup = vault
        .get_topic_brief(TopicBriefRequest {
            query: "OutreachProposal Tri Keller Gmail".into(),
            as_of: Some(now),
            ..Default::default()
        })
        .unwrap();
    let dup_user_entries: Vec<_> = brief_dup
        .tentative_decisions
        .iter()
        .filter(|td| td.user_node_id == "u_dup_reject")
        .collect();
    assert_eq!(
        dup_user_entries.len(),
        1,
        "tentative_decisions must deduplicate by user_node_id: {dup_user_entries:?}"
    );
    assert_eq!(dup_user_entries[0].stance, "rejected");
    assert_eq!(dup_user_entries[0].confidence, 0.95);
    assert_eq!(
        dup_user_entries[0].model.as_deref(),
        Some("gemini-4-neon-xhigh")
    );

    // 5. `doctor_audit(fix: false)` detects `duplicate_assistant_turns`, and `fix: true` soft-prunes
    //    the redundant un-modeled copy (`asst_dup_unmodeled`) + its bot-proposed arrow while
    //    keeping `asst_dup_modeled` live and preserving immutable signatures.
    let audit_before = vault
        .doctor_audit(DoctorRequest {
            fix: false,
            ..Default::default()
        })
        .unwrap();
    assert!(
        audit_before
            .issues
            .iter()
            .any(|i| i.code == "duplicate_assistant_turns"),
        "doctor must flag duplicate_assistant_turns: {:?}",
        audit_before.issues
    );

    let audit_fix = vault
        .doctor_audit(DoctorRequest {
            fix: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        audit_fix
            .fixes
            .as_ref()
            .expect("fixes summary")
            .pruned_duplicate_assistants,
        1
    );
    let pruned_copy = vault.node("asst_dup_unmodeled").unwrap().unwrap();
    let pruned_lm: Value = serde_json::from_str(&pruned_copy.local_meta_json).unwrap();
    assert_eq!(pruned_lm["ui_state"], "pruned");
    assert_eq!(pruned_lm["pruned_duplicate_of"], "asst_dup_modeled");
    let survivor = vault.node("asst_dup_modeled").unwrap().unwrap();
    let survivor_lm: Value = serde_json::from_str(&survivor.local_meta_json).unwrap();
    assert_ne!(survivor_lm["ui_state"], "pruned");
    assert!(
        !audit_fix
            .issues
            .iter()
            .any(|i| i.code == "duplicate_assistant_turns"),
        "duplicate_assistant_turns issue must clear after --fix: {:?}",
        audit_fix.issues
    );
}
