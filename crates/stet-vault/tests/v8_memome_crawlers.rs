//! End-to-end verification for:
//! - Immutable nodes + mutable/deletable edges with fail-closed `vault_only` ratcheting
//! - Epigenetic memome binding flags (5 chromatin marks, Human Epistasis, insulator walls, decay)
//! - Deterministic `stet doctor` audit & safe non-destructive repair
//! - Hasse-diagram memosome decomposition & PMI/Relational CRM `motif` promotion
//! - 5-species Markov crawler ecology (`pioneer`, `logician`, `chiasma` intra+peer crossover,
//!   `repair`, `eraser`), in-graph unread salience surfacing, and exosome silencing on dismiss.

use serde_json::json;

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::{
    self, ArrowRole, ArrowStatus, ArrowType, AuthorRole, ClearMemomeFlagRequest, CrawlRequest,
    DeleteArrowRequest, DoctorRequest, FindingKind, FlagMarkKind, FlagPolarity, FlagSource,
    InboxAction, ListMemomeFlagsRequest, ListSubconsciousInboxRequest, MemomeStrandsRequest,
    NewArrow, NewNode, NodeKind, ResolveInboxItemRequest, RootEntropy, SearchFieldRequest,
    SetMemomeFlagRequest, TopicBriefRequest, UpdateArrowRequest, Vault, Visibility,
    WalkArrowsRequest,
};

const KEY: [u8; 32] = [0x51; 32];
const ENTROPY_SOLO: [u8; 32] = [0x19; 32];
const ENTROPY_PEER: [u8; 32] = [0x29; 32];

fn open_mem(entropy: [u8; 32]) -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(entropy))
        .expect("open in-memory v8 vault")
}

#[allow(clippy::too_many_arguments)]
fn add_node(
    vault: &Vault,
    id: &str,
    kind: NodeKind,
    author: &str,
    parent_id: Option<&str>,
    content: &str,
    visibility: Visibility,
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
            meta_json: None,
            created_at,
        })
        .expect("insert node");
}

#[test]
fn nodes_stay_immutable_while_edges_mutate_and_delete_with_vault_only_ratchet() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet:test-bot")
        .unwrap()
        .pubkey;

    add_node(
        &vault,
        "n-a",
        NodeKind::Block,
        &root,
        None,
        "Claim A",
        Visibility::Public,
        100,
    );
    add_node(
        &vault,
        "n-b",
        NodeKind::Block,
        &root,
        None,
        "Claim B",
        Visibility::Public,
        101,
    );
    add_node(
        &vault,
        "n-c",
        NodeKind::Block,
        &root,
        None,
        "Claim C",
        Visibility::Public,
        102,
    );
    add_node(
        &vault,
        "n-secret",
        NodeKind::Block,
        &root,
        None,
        "Top secret",
        Visibility::VaultOnly,
        103,
    );
    add_node(
        &vault,
        "n-derived",
        NodeKind::Block,
        &root,
        None,
        "Derived public block",
        Visibility::Public,
        104,
    );

    // Human creates an associative arrow and mutates it in place.
    vault
        .insert_arrow(NewArrow {
            id: "a-human".into(),
            source_id: "n-a".into(),
            target_id: "n-b".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("initial".into()),
            meta_json: None,
            valid_from: 110,
            valid_until: None,
            created_at: 110,
        })
        .unwrap();

    let updated = vault
        .update_arrow(UpdateArrowRequest {
            arrow_id: "a-human".into(),
            target_id: Some("n-c".into()),
            arrow_type: Some(ArrowType::Contradicts),
            weight: Some(2.5),
            rationale: Some("retargeted to C".into()),
            ..Default::default()
        })
        .expect("human may mutate edge");
    assert_eq!(updated.target_id, "n-c");
    assert_eq!(updated.arrow_type, ArrowType::Contradicts);
    assert!((updated.weight - 2.5).abs() < 1e-9);
    assert!(
        v8::signing::verify_arrow_signature(&updated),
        "locally mutated arrow must carry refreshed valid BIP-340 signature"
    );

    // Bot CANNOT mutate or delete a human canon arrow.
    let bot_err = vault
        .update_arrow(UpdateArrowRequest {
            arrow_id: "a-human".into(),
            weight: Some(0.1),
            actor_pubkey: Some(bot.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(bot_err, StoreError::BotCannotChangeEdgeStatus));

    let bot_del_err = vault
        .delete_arrow(DeleteArrowRequest {
            arrow_id: "a-human".into(),
            actor_pubkey: Some(bot.clone()),
            cascade_meta_arrows: Some(true),
        })
        .unwrap_err();
    assert!(matches!(bot_del_err, StoreError::BotCannotChangeEdgeStatus));

    // Bot CAN mutate & delete its own `proposed` arrow (but never promote to canon).
    vault
        .insert_arrow(NewArrow {
            id: "a-bot".into(),
            source_id: "n-a".into(),
            target_id: "n-b".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: bot.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("bot guess".into()),
            meta_json: None,
            valid_from: 120,
            valid_until: None,
            created_at: 120,
        })
        .unwrap();
    let bot_promote = vault
        .update_arrow(UpdateArrowRequest {
            arrow_id: "a-bot".into(),
            status: Some(ArrowStatus::Canon),
            actor_pubkey: Some(bot.clone()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(matches!(
        bot_promote,
        StoreError::BotEdgeStatusForbidden { .. }
    ));

    let bot_mut = vault
        .update_arrow(UpdateArrowRequest {
            arrow_id: "a-bot".into(),
            target_id: Some("n-c".into()),
            actor_pubkey: Some(bot.clone()),
            ..Default::default()
        })
        .expect("bot may edit own proposed arrow");
    assert_eq!(bot_mut.target_id, "n-c");

    let bot_del = vault
        .delete_arrow(DeleteArrowRequest {
            arrow_id: "a-bot".into(),
            actor_pubkey: Some(bot.clone()),
            cascade_meta_arrows: Some(true),
        })
        .expect("bot may delete own proposed arrow");
    assert_eq!(bot_del.deleted_arrow_ids, vec!["a-bot"]);
    assert!(vault.arrow("a-bot").unwrap().is_none());

    // Fail-closed `vault_only` ratchet: wire `n-secret --contains--> n-derived`, confirm
    // `n-derived` inherits `vault_only`, then DELETE the edge and confirm `n-derived` was
    // ratcheted to `vault_only` so it can never be accidentally declassified!
    vault
        .insert_arrow(NewArrow {
            id: "a-secret-link".into(),
            source_id: "n-secret".into(),
            target_id: "n-derived".into(),
            role: ArrowRole::Structural,
            arrow_type: ArrowType::Contains,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 130,
            valid_until: None,
            created_at: 130,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("n-derived").unwrap(),
        Some(Visibility::VaultOnly)
    );
    let del_secret = vault
        .delete_arrow(DeleteArrowRequest {
            arrow_id: "a-secret-link".into(),
            actor_pubkey: None,
            cascade_meta_arrows: Some(true),
        })
        .unwrap();
    assert!(
        del_secret
            .ratcheted_vault_only_nodes
            .contains(&"n-derived".to_owned()),
        "deleting a vault_only structural link must ratchet vault_only onto affected node"
    );
    assert_eq!(
        vault.effective_visibility("n-derived").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.node("n-derived").unwrap().unwrap().visibility,
        Visibility::VaultOnly
    );

    // Higher-order cascade vs no-cascade protection.
    vault
        .insert_arrow(NewArrow {
            id: "a-meta".into(),
            source_id: "a-human".into(),
            target_id: "n-b".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 140,
            valid_until: None,
            created_at: 140,
        })
        .unwrap();
    let refused = vault
        .delete_arrow(DeleteArrowRequest {
            arrow_id: "a-human".into(),
            actor_pubkey: None,
            cascade_meta_arrows: Some(false),
        })
        .unwrap_err();
    assert!(matches!(refused, StoreError::EdgeConflict(_)));
    let cascaded = vault
        .delete_arrow(DeleteArrowRequest {
            arrow_id: "a-human".into(),
            actor_pubkey: None,
            cascade_meta_arrows: Some(true),
        })
        .unwrap();
    assert_eq!(cascaded.deleted_arrow_ids.len(), 2);
}

#[test]
fn epigenetic_flags_enforce_human_epistasis_and_vault_only_isolation() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;
    add_node(
        &vault,
        "doc-1",
        NodeKind::Block,
        &root,
        None,
        "Public root essay",
        Visibility::Public,
        100,
    );
    add_node(
        &vault,
        "blk-1",
        NodeKind::Block,
        &root,
        Some("doc-1"),
        "Child paragraph",
        Visibility::Public,
        101,
    );
    add_node(
        &vault,
        "secret-1",
        NodeKind::Block,
        &root,
        None,
        "Private diary",
        Visibility::VaultOnly,
        102,
    );

    // MCP cannot plant or list flags on `vault_only` targets (uniform PostNotFound).
    let err = vault
        .set_memome_flag_mcp(SetMemomeFlagRequest {
            target_id: "secret-1".into(),
            species: Some("logician".into()),
            mark_kind: Some(FlagMarkKind::Affinity),
            polarity: FlagPolarity::Promote,
            strength: Some(2.0),
            reason: None,
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human), // ignored & forced to Crawler
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::PostNotFound(_)));

    // Human soft-inhibits `doc-1`; MCP crawler tries to promote `doc-1` with max strength.
    vault
        .set_memome_flag(SetMemomeFlagRequest {
            target_id: "doc-1".into(),
            species: Some("logician".into()),
            mark_kind: Some(FlagMarkKind::Affinity),
            polarity: FlagPolarity::Inhibit,
            strength: Some(3.0),
            reason: Some("cool down".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();
    let mcp_flag = vault
        .set_memome_flag_mcp(SetMemomeFlagRequest {
            target_id: "doc-1".into(),
            species: Some("logician".into()),
            mark_kind: Some(FlagMarkKind::Affinity),
            polarity: FlagPolarity::Promote,
            strength: Some(9.0), // clamped to 4.0 and forced to Crawler
            reason: Some("bot push".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();
    assert_eq!(mcp_flag.source, FlagSource::Crawler);
    assert!(mcp_flag.strength <= 4.0);

    // Human hard-inhibits `doc-1` (strength >= 5.0) -> blocks `logician` on BOTH `doc-1` and child `blk-1`!
    vault
        .set_memome_flag(SetMemomeFlagRequest {
            target_id: "doc-1".into(),
            species: Some("logician".into()),
            mark_kind: Some(FlagMarkKind::Affinity),
            polarity: FlagPolarity::Inhibit,
            strength: Some(8.0),
            reason: Some("hard silence".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();

    let crawl = vault
        .run_crawler(CrawlRequest {
            species: Some("logician".into()),
            steps: Some(4),
            max_findings: Some(4),
            seed_ids: vec!["doc-1".into(), "blk-1".into()],
            use_llm: Some(false),
            rng_seed: Some(42),
            ..Default::default()
        })
        .unwrap();
    assert!(
        crawl.species_reports[0].visited_ids.is_empty(),
        "hard human inhibit on doc-1 must silence both doc-1 and inherited child blk-1"
    );

    // Clear flags cleanly.
    let cleared = vault
        .clear_memome_flag(ClearMemomeFlagRequest {
            target_id: "doc-1".into(),
            species: Some("logician".into()),
            mark_kind: None,
            source: None,
        })
        .unwrap();
    assert!(cleared >= 2);
    assert!(vault
        .list_memome_flags(
            ListMemomeFlagsRequest {
                target_id: Some("doc-1".into()),
                ..Default::default()
            },
            true
        )
        .unwrap()
        .is_empty());
}

#[test]
fn doctor_audit_detects_and_safely_repairs_graph_anomalies() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;

    add_node(
        &vault,
        "d1",
        NodeKind::Block,
        &root,
        None,
        "Identical essay root content for testing",
        Visibility::Public,
        1000,
    );
    add_node(
        &vault,
        "d2",
        NodeKind::Block,
        &root,
        None,
        "Identical essay root content for testing",
        Visibility::Public,
        1001,
    );
    add_node(
        &vault,
        "p1",
        NodeKind::TurnUser,
        &root,
        None,
        "what is consciousness?",
        Visibility::Staged,
        2000,
    );
    add_node(
        &vault,
        "p2",
        NodeKind::TurnUser,
        &root,
        None,
        "what is consciousness?",
        Visibility::Staged,
        2900,
    );
    add_node(
        &vault,
        "m-bad",
        NodeKind::Meme,
        &root,
        None,
        "2026-07-02-referee-corrections",
        Visibility::Public,
        3000,
    );

    // Two exact duplicate active arrows between d1 -> m-bad.
    for (aid, ts) in [("dup-1", 4000), ("dup-2", 4001)] {
        vault
            .insert_arrow(NewArrow {
                id: aid.into(),
                source_id: "d1".into(),
                target_id: "m-bad".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: ts,
                valid_until: None,
                created_at: ts,
            })
            .unwrap();
    }

    let report = vault
        .doctor_audit(DoctorRequest {
            verify_signatures: true,
            fix: false,
            sample_limit: Some(10),
        })
        .unwrap();
    let codes: Vec<&str> = report.issues.iter().map(|i| i.code.as_str()).collect();
    assert!(codes.contains(&"duplicate_active_arrows"), "{codes:?}");
    assert!(codes.contains(&"duplicate_root_documents"), "{codes:?}");
    assert!(codes.contains(&"duplicate_prompt_captures"), "{codes:?}");
    assert!(codes.contains(&"polluted_meme_hubs"), "{codes:?}");
    assert!(!codes.contains(&"invalid_node_signatures"));

    let fixed = vault
        .doctor_audit(DoctorRequest {
            verify_signatures: false,
            fix: true,
            sample_limit: Some(10),
        })
        .unwrap();
    let fx = fixed.fixes.expect("fix summary present");
    assert_eq!(fx.deduplicated_arrows, 1);
    assert!(
        !fixed
            .issues
            .iter()
            .any(|i| i.code == "duplicate_active_arrows"),
        "duplicate active arrows must be gone after --fix"
    );
    // Immutable nodes were NOT deleted!
    assert_eq!(vault.list_nodes().unwrap().len(), 5);
}

#[test]
fn crawlers_surface_unread_in_all_reads_and_exosome_silence_on_dismiss() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;

    add_node(
        &vault,
        "m-listen",
        NodeKind::Meme,
        &root,
        None,
        "i am not the voice; i am what listens",
        Visibility::Public,
        1000,
    );
    add_node(
        &vault,
        "m-voice",
        NodeKind::Meme,
        &root,
        None,
        "the voice of the mind is identical to the self",
        Visibility::Public,
        1010,
    );
    add_node(
        &vault,
        "m-junk",
        NodeKind::Meme,
        &root,
        None,
        "2026-07-02-referee-corrections",
        Visibility::Public,
        1020,
    );
    add_node(
        &vault,
        "dark-prompt",
        NodeKind::TurnUser,
        &root,
        None,
        "i am reflecting on how the voice listens quietly inside consciousness and memory",
        Visibility::Staged,
        1030,
    );
    add_node(
        &vault,
        "vo-secret",
        NodeKind::Block,
        &root,
        None,
        "vault only secret voice listening reflection",
        Visibility::VaultOnly,
        1040,
    );

    // Unresolved contradiction between `m-listen` and `m-voice`.
    vault
        .insert_arrow(NewArrow {
            id: "a-contra".into(),
            source_id: "m-listen".into(),
            target_id: "m-voice".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("direct tension".into()),
            meta_json: None,
            valid_from: 1050,
            valid_until: None,
            created_at: 1050,
        })
        .unwrap();

    // Run `repair` + `logician` + `pioneer` zero-LLM.
    let report = vault
        .run_crawler(CrawlRequest {
            species: Some("all".into()),
            steps: Some(8),
            max_findings: Some(6),
            use_llm: Some(false),
            rng_seed: Some(7),
            ..Default::default()
        })
        .unwrap();
    assert!(
        report.total_findings_emitted >= 2,
        "expected repair + logician findings, got: {report:?}"
    );

    // `repair` auto-insulated `m-junk`.
    let junk_flags = vault
        .list_memome_flags(
            ListMemomeFlagsRequest {
                target_id: Some("m-junk".into()),
                mark_kind: Some(FlagMarkKind::Insulator),
                ..Default::default()
            },
            true,
        )
        .unwrap();
    assert!(
        !junk_flags.is_empty(),
        "repair must auto-insulate filename #meme"
    );

    // Global inbox contains the logic issue, NEVER citing `vo-secret`.
    let inbox = vault
        .list_subconscious_inbox(ListSubconsciousInboxRequest::default())
        .unwrap();
    assert!(inbox.unread_count >= 2);
    assert!(inbox
        .items
        .iter()
        .all(|i| i.anchor_id != "vo-secret" && !i.summary.contains("vault only secret")));

    let logic_item = inbox
        .items
        .iter()
        .find(|i| i.finding_kind == FindingKind::LogicIssue)
        .expect("logician emitted unresolved contradiction finding");

    // Unread finding surfaces automatically on `get_node_subgraph`, `walk_arrows`, and `get_topic_brief`!
    let sub = vault.get_node_subgraph("m-listen").unwrap().unwrap();
    assert!(
        sub.subconscious_inbox
            .iter()
            .any(|i| i.finding_node_id == logic_item.finding_node_id),
        "get_node_subgraph must bubble unread findings anchored to this node"
    );

    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["m-listen".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(
        walk.subconscious_inbox
            .iter()
            .any(|i| i.finding_node_id == logic_item.finding_node_id),
        "walk_arrows must bubble unread findings on the walked region"
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "voice listens".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(
        brief
            .subconscious_inbox
            .iter()
            .any(|i| i.finding_node_id == logic_item.finding_node_id),
        "get_topic_brief must bubble unread region findings"
    );

    // Default `search_field` does NOT pollute results with crawler `trace_gloss` nodes.
    let search = vault
        .search_field(SearchFieldRequest {
            query: "unresolved contradiction".into(),
            min_score: Some(0.05),
            ..Default::default()
        })
        .unwrap();
    assert!(
        search
            .items
            .iter()
            .all(|h| h.node.id != logic_item.finding_node_id),
        "default search_field must exclude crawler trace_gloss nodes"
    );

    // Dismissing the `repair` anomaly applies EXOSOME SILENCING (deletes anchor arrows, prunes
    // the immutable `trace_gloss` from search even when `kinds: [TraceGloss]`, and plants an
    // inhibitory cooldown).
    let anomaly_item = inbox
        .items
        .iter()
        .find(|i| i.finding_kind == FindingKind::GraphAnomaly)
        .expect("repair emitted filename meme anomaly");
    let dismissed = vault
        .resolve_inbox_item(ResolveInboxItemRequest {
            arrow_id: None,
            finding_node_id: Some(anomaly_item.finding_node_id.clone()),
            action: InboxAction::Dismiss,
            promote_edge: None,
            inhibit_ttl_ms: None,
            theme_label: None,
        })
        .unwrap();
    assert!(!dismissed.planted_flags.is_empty());
    assert!(vault.arrow(&anomaly_item.arrow_id).unwrap().is_none());
    let gloss_node = vault.node(&anomaly_item.finding_node_id).unwrap().unwrap();
    assert!(
        gloss_node.local_meta_json.contains("\"pruned\""),
        "dismissed crawler trace_gloss must be exosome-pruned in local_meta_json"
    );

    // Promoting the logic issue mints a human-signed `canon` arrow (`synthesizes`)!
    let promoted = vault
        .resolve_inbox_item(ResolveInboxItemRequest {
            arrow_id: Some(logic_item.arrow_id.clone()),
            finding_node_id: None,
            action: InboxAction::Promote,
            promote_edge: None,
            inhibit_ttl_ms: None,
            theme_label: None,
        })
        .unwrap();
    let canon_aid = promoted
        .promoted_arrow_id
        .expect("promote must mint human canon arrow");
    let canon_arrow = vault.arrow(&canon_aid).unwrap().unwrap();
    assert_eq!(canon_arrow.status, ArrowStatus::Canon);
    assert_eq!(canon_arrow.author_pubkey, root);
    assert!(v8::signing::verify_arrow_signature(&canon_arrow));
}

#[test]
fn hasse_memosomes_relational_crm_motifs_and_stacked_peer_chiasma_crossover() {
    let solo = open_mem(ENTROPY_SOLO);
    let root = solo.root_actor().unwrap().pubkey;

    // Memosome 1: Credo triad A -> B -> C with redundant transitive edge A -> C!
    add_node(
        &solo,
        "m-a",
        NodeKind::Meme,
        &root,
        None,
        "jesus is lord",
        Visibility::Public,
        100,
    );
    add_node(
        &solo,
        "m-b",
        NodeKind::Meme,
        &root,
        None,
        "i must walk as he walked",
        Visibility::Public,
        101,
    );
    add_node(
        &solo,
        "m-c",
        NodeKind::Meme,
        &root,
        None,
        "i must love my neighbor as myself",
        Visibility::Public,
        102,
    );

    // Memosome 2: Disconnected second strand (consciousness / memory).
    add_node(
        &solo,
        "m-d",
        NodeKind::Meme,
        &root,
        None,
        "consciousness listens to memory sediment",
        Visibility::Public,
        103,
    );
    add_node(
        &solo,
        "m-e",
        NodeKind::Meme,
        &root,
        None,
        "aji shapes receptivity to future events",
        Visibility::Public,
        104,
    );

    for (id, s, t, ty) in [
        (
            "e-ab",
            "m-a",
            "m-b",
            ArrowType::Namespaced("stet:entails".into()),
        ),
        (
            "e-bc",
            "m-b",
            "m-c",
            ArrowType::Namespaced("stet:entails".into()),
        ),
        (
            "e-ac",
            "m-a",
            "m-c",
            ArrowType::Namespaced("stet:entails".into()),
        ), // redundant shortcut!
        (
            "e-de",
            "m-d",
            "m-e",
            ArrowType::Namespaced("stet:entails".into()),
        ),
    ] {
        solo.insert_arrow(NewArrow {
            id: id.into(),
            source_id: s.into(),
            target_id: t.into(),
            role: ArrowRole::Associative,
            arrow_type: ty,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 110,
            valid_until: None,
            created_at: 110,
        })
        .unwrap();
    }

    // 1. Hasse-diagram memosome decomposition discovers 2 disconnected memosomes and prunes
    //    the redundant `A -> C` shortcut in Memosome 1!
    let strands = solo
        .memome_hasse_strands(MemomeStrandsRequest::default())
        .unwrap();
    assert!(!strands.unified);
    assert_eq!(strands.strand_count, 2);
    let s1 = &strands.strands[0];
    assert_eq!(s1.size, 3);
    assert_eq!(s1.depth, 2);
    assert_eq!(s1.redundant_edge_count, 1);
    assert_eq!(s1.hasse_edges.len(), 2);
    assert_eq!(s1.axiomatic_roots, vec!["m-a"]);

    // 2. `eraser` promotes the closed Credo triad `{m-a, m-b, m-c}` into a relational CRM `motif`!
    let eraser = solo
        .run_crawler(CrawlRequest {
            species: Some("eraser".into()),
            use_llm: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(
        eraser.species_reports[0].motifs_promoted >= 1,
        "eraser must promote closed relational argument triad into a motif CRM"
    );

    // 3. Build a separate peer vault with a homologous `#meme` ("consciousness listens to memory
    //    sediment") extending into an unexplored peer `#meme` ("phenomenal binding across timescales"),
    //    export `.stet.jsonl`, import as peer slice `"alice"`, and run `chiasma`!
    let peer = open_mem(ENTROPY_PEER);
    let p_hom = peer
        .create_document(v8::CreateDocumentRequest {
            text: "consciousness listens to memory sediment".into(),
            kind: Some(NodeKind::Meme),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let p_ext = peer
        .create_document(v8::CreateDocumentRequest {
            text: "phenomenal binding across timescales creates unified experience".into(),
            kind: Some(NodeKind::Meme),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    peer.create_arrow(v8::CreateArrowRequest {
        source_id: p_hom.id.clone(),
        target_id: p_ext.id.clone(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Namespaced("stet:entails".into()),
        rationale: Some("peer extension".into()),
        valid_from: None,
    })
    .unwrap();
    let peer_jsonl = peer.export_jsonl().unwrap().jsonl;
    solo.import_peer_jsonl("alice", &peer_jsonl).unwrap();

    let xover = solo
        .run_crawler(CrawlRequest {
            species: Some("chiasma".into()),
            steps: Some(4),
            max_findings: Some(4),
            peer_slice_id: Some("alice".into()),
            include_peers: Some(true),
            use_llm: Some(false),
            rng_seed: Some(99),
            ..Default::default()
        })
        .unwrap();
    let peer_finding = xover.species_reports[0]
        .findings
        .iter()
        .find(|f| f.peer_slice_id.as_deref() == Some("alice"))
        .expect("chiasma must introduce homologous peer memosome extension onto solo locus");
    assert_eq!(peer_finding.finding_kind, FindingKind::UnexploredRelation);
    assert!(peer_finding.summary.contains("phenomenal binding"));
    assert!(peer_finding.anchor_ids.contains(&"m-d".to_owned()));
}

#[test]
fn cross_thread_archaeologist_alias_and_wen_chinese_gloss_emit() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;

    add_node(
        &vault,
        "m-listen",
        NodeKind::Meme,
        &root,
        None,
        "i am not the voice; i am what listens",
        Visibility::Public,
        1000,
    );
    add_node(
        &vault,
        "b-listen",
        NodeKind::Block,
        &root,
        None,
        "Listening is sovereign presence rather than passive intake.",
        Visibility::Public,
        1010,
    );
    vault
        .insert_arrow(NewArrow {
            id: "a-tag".into(),
            source_id: "b-listen".into(),
            target_id: "m-listen".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1020,
            valid_until: None,
            created_at: 1020,
        })
        .unwrap();

    // (a) `"archaeologist"` normalizes to `"pioneer"` across flag & inbox surfaces.
    let flag = vault
        .set_memome_flag(SetMemomeFlagRequest {
            target_id: "m-listen".into(),
            species: Some("archaeologist".into()),
            mark_kind: Some(FlagMarkKind::Affinity),
            polarity: FlagPolarity::Promote,
            strength: Some(2.0),
            reason: Some("alias check".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();
    assert_eq!(flag.species, "pioneer");
    let listed = vault
        .list_memome_flags(
            ListMemomeFlagsRequest {
                species: Some("archaeologist".into()),
                ..Default::default()
            },
            true,
        )
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].species, "pioneer");

    // (b) `emit_crawler_finding` RPC accepts exact `wen.py` payload (`finding_kind = "chinese_gloss"`
    //     with `evidence_hash` nested in `extra_meta`) and surfaces in `subconscious_inbox` +
    //     `get_topic_brief.subconscious_inbox`, while staying excluded from `walk_arrows` & `search_field`.
    let wen_payload = serde_json::json!({
        "species": "wen",
        "finding_kind": "chinese_gloss",
        "salience": 0.85,
        "summary": "【文 · 字与典】聽 (tīng) — ear (耳), sovereign (王), heart-mind (心).",
        "anchor_ids": ["m-listen"],
        "walk_path": ["m-listen"],
        "model": "deepseek-chat",
        "extra_meta": {
            "mode": "both",
            "characters": "聽",
            "pinyin": "tīng",
            "source": "《庄子·人间世》",
            "original_quote": "无听之以耳而听之以心。",
            "divergence_or_edge": "Zhuangzi empties the listener into qi.",
            "evidence_hash": "evhash_wen_001"
        }
    });
    let rpc_out = v8::daemon::dispatch_value(&vault, "emit_crawler_finding", wen_payload.clone())
        .expect("daemon emit_crawler_finding RPC must accept wen.py payload");
    assert_eq!(rpc_out["emitted"], serde_json::Value::Bool(true));
    let finding_id = rpc_out["finding_node_id"]
        .as_str()
        .expect("finding_node_id returned")
        .to_owned();
    let arrow_id = rpc_out["arrow_ids"][0]
        .as_str()
        .expect("arrow_id returned")
        .to_owned();
    let arrow = vault.arrow(&arrow_id).unwrap().unwrap();
    assert_eq!(
        arrow.arrow_type,
        ArrowType::Namespaced("stet:chinese_gloss".into())
    );

    // Repeat emit deduplicates cleanly.
    let rpc_dup =
        v8::daemon::dispatch_value(&vault, "emit_crawler_finding", wen_payload.clone()).unwrap();
    assert_eq!(rpc_dup["emitted"], serde_json::Value::Bool(false));
    assert_eq!(rpc_dup["deduplicated"], serde_json::Value::Bool(true));

    // Surfaces in `list_subconscious_inbox` (filtered by `chinese_gloss`) AND `get_topic_brief`!
    let inbox = vault
        .list_subconscious_inbox(ListSubconsciousInboxRequest {
            species: Some("wen".into()),
            finding_kind: Some(FindingKind::ChineseGloss),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(inbox.total_returned, 1);
    assert_eq!(inbox.items[0].finding_node_id, finding_id);
    assert_eq!(inbox.items[0].finding_kind, FindingKind::ChineseGloss);

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "voice listens".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(
        brief
            .subconscious_inbox
            .iter()
            .any(|i| i.finding_node_id == finding_id),
        "wen chinese_gloss finding must surface in get_topic_brief.subconscious_inbox"
    );

    // Custom finding kinds work end-to-end too (`etymology_note` -> `stet:finding_etymology_note`).
    let custom_out = vault
        .emit_crawler_finding(v8::EmitCrawlerFindingRequest {
            species: "archaeologist".into(),
            finding_kind: FindingKind::Custom("etymology_note".into()),
            salience: 0.72,
            summary: "Custom crawler gloss anchored cleanly.".into(),
            anchor_ids: vec!["m-listen".into()],
            walk_path: vec!["m-listen".into()],
            suggested_edge: None,
            evidence_hash: "evhash_custom_1".into(),
            peer_slice_id: None,
            model: None,
            extra_meta: None,
        })
        .unwrap();
    assert!(custom_out.emitted);
    let custom_arrow = vault.arrow(&custom_out.arrow_ids[0]).unwrap().unwrap();
    assert_eq!(
        custom_arrow.arrow_type,
        ArrowType::Namespaced("stet:finding_etymology_note".into())
    );
    // Querying with `"archaeologist"` returns the finding stored under canonical `"pioneer"`.
    let pioneer_inbox = vault
        .list_subconscious_inbox(ListSubconsciousInboxRequest {
            species: Some("archaeologist".into()),
            finding_kind: Some(FindingKind::Custom("etymology_note".into())),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(pioneer_inbox.total_returned, 1);
    assert_eq!(pioneer_inbox.items[0].species, "pioneer");

    // Neither `stet:chinese_gloss` nor `stet:finding_*` leaks into `walk_arrows` topology!
    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["m-listen".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(walk
        .arrows
        .iter()
        .all(|e| e.arrow_type.as_str() != "stet:chinese_gloss"
            && !e.arrow_type.as_str().starts_with("stet:finding_")));
}

#[test]
fn legacy_inbox_markers_without_evidence_hash_upgrades_cleanly_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("legacy_inbox_upgrade.db");
    let root = {
        let vault = Vault::open_with_entropy(
            &db_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY_SOLO),
        )
        .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        add_node(
            &vault,
            "m-anchor",
            NodeKind::Meme,
            &root,
            None,
            "anchor concept",
            Visibility::Public,
            100,
        );
        add_node(
            &vault,
            "n-finding",
            NodeKind::Block,
            &root,
            None,
            "legacy finding text",
            Visibility::Staged,
            101,
        );
        vault
            .insert_arrow(NewArrow {
                id: "a-legacy".into(),
                source_id: "n-finding".into(),
                target_id: "m-anchor".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Namespaced("stet:finding_logic_issue".into()),
                author_pubkey: root.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                valid_from: 101,
                valid_until: None,
                meta_json: None,
                created_at: 101,
            })
            .unwrap();
        vault.close().unwrap();
        root
    };

    // Downgrade BOTH `v8_memome_flags` (pre-`mark_kind`/`half_life_ms`) AND `v8_inbox_markers`
    // (pre-`evidence_hash` 4-kind CHECK) with live rows.
    {
        stet_vault::v8::schema::register_sqlite_vec();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(KEY)))
            .unwrap();
        conn.execute_batch(
            "DROP TABLE v8_memome_flags;
             CREATE TABLE v8_memome_flags (
               id           TEXT PRIMARY KEY CHECK (length(id) > 0),
               target_id    TEXT NOT NULL CHECK (length(target_id) > 0),
               species      TEXT NOT NULL DEFAULT '*' CHECK (length(trim(species)) > 0),
               polarity     TEXT NOT NULL CHECK (polarity IN ('promote','inhibit')),
               strength     REAL NOT NULL DEFAULT 1.0 CHECK (strength > 0.0 AND strength <= 10.0),
               source       TEXT NOT NULL DEFAULT 'human' CHECK (source IN ('human','crawler','system')),
               reason       TEXT NOT NULL DEFAULT '',
               expires_at   INTEGER,
               created_at   INTEGER NOT NULL CHECK (created_at >= 0),
               updated_at   INTEGER NOT NULL CHECK (updated_at >= created_at),
               UNIQUE (target_id, species, source)
             ) STRICT;
             CREATE INDEX idx_v8_memome_flags_target ON v8_memome_flags(target_id, species);
             INSERT INTO v8_memome_flags
               (id, target_id, species, polarity, strength, source, reason, expires_at, created_at, updated_at)
             VALUES
               ('mflag-legacy', 'm-anchor', 'wen', 'promote', 2.0, 'human', 'legacy boost', NULL, 100, 100);
             DROP TABLE v8_inbox_markers;
             CREATE TABLE v8_inbox_markers (
               arrow_id         TEXT PRIMARY KEY REFERENCES arrows(id) ON DELETE CASCADE,
               finding_node_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE RESTRICT,
               anchor_id        TEXT NOT NULL CHECK (length(anchor_id) > 0),
               species          TEXT NOT NULL CHECK (length(trim(species)) > 0),
               finding_kind     TEXT NOT NULL
                                  CHECK (finding_kind IN ('logic_issue','unexplored_relation','graph_anomaly','forgotten_thread')),
               inbox_state      TEXT NOT NULL DEFAULT 'unread'
                                  CHECK (inbox_state IN ('unread','surfaced','acknowledged','promoted','dismissed')),
               salience         REAL NOT NULL DEFAULT 0.5 CHECK (salience >= 0.0 AND salience <= 1.0),
               surface_count    INTEGER NOT NULL DEFAULT 0 CHECK (surface_count >= 0),
               last_surfaced_at INTEGER,
               created_at       INTEGER NOT NULL CHECK (created_at >= 0),
               updated_at       INTEGER NOT NULL CHECK (updated_at >= created_at)
             ) STRICT;
             INSERT INTO v8_inbox_markers
               (arrow_id, finding_node_id, anchor_id, species, finding_kind, inbox_state, salience, surface_count, last_surfaced_at, created_at, updated_at)
             VALUES
               ('a-legacy', 'n-finding', 'm-anchor', 'logician', 'logic_issue', 'unread', 0.8, 0, NULL, 101, 101);",
        )
        .unwrap();
    }

    // Reopening via `Vault::open_with_entropy` must migrate BOTH tables cleanly, preserve legacy
    // rows, and admit chromatin marks + `chinese_gloss` + `evidence_hash`.
    let reopened = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY_SOLO),
    )
    .expect("vault with legacy memome_flags + inbox_markers must upgrade cleanly");
    let _ = root;
    let flags = reopened
        .list_memome_flags(
            ListMemomeFlagsRequest {
                species: Some("wen".into()),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].id, "mflag-legacy");
    assert_eq!(flags[0].mark_kind, FlagMarkKind::Affinity);
    let existing = reopened
        .list_subconscious_inbox(ListSubconsciousInboxRequest::default())
        .unwrap();
    assert_eq!(existing.total_returned, 1);
    assert_eq!(existing.items[0].arrow_id, "a-legacy");

    let emitted = reopened
        .emit_crawler_finding(v8::EmitCrawlerFindingRequest {
            species: "wen".into(),
            finding_kind: FindingKind::ChineseGloss,
            salience: 0.88,
            summary: "Migrated table admits chinese_gloss cleanly.".into(),
            anchor_ids: vec!["m-anchor".into()],
            walk_path: vec!["m-anchor".into()],
            suggested_edge: None,
            evidence_hash: "upgraded_hash_1".into(),
            peer_slice_id: None,
            model: None,
            extra_meta: None,
        })
        .unwrap();
    assert!(emitted.emitted);
}

#[test]
fn crawler_pauses_species_when_unread_inbox_is_full_and_resumes_after_triage() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;
    // Create 26 distinct readable anchors so per-anchor cap (3) never trips before per-species cap (25).
    let mut anchors = Vec::new();
    for i in 0..26 {
        let id = format!("doc_pause_{i}");
        add_node(
            &vault,
            &id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Substantive engineering note number {i} analyzing helical rotary attention and memory consolidation across long horizons."
            ),
            Visibility::Staged,
            1_798_000_000_000 + (i as i64) * 1_000,
        );
        anchors.push(id);
    }

    // Fill `pioneer` inbox to exact `MAX_UNREAD_PER_SPECIES` (25).
    let mut first_finding_id = None;
    for (idx, aid) in anchors.iter().take(v8::MAX_UNREAD_PER_SPECIES).enumerate() {
        let out = vault
            .emit_crawler_finding(v8::EmitCrawlerFindingRequest {
                species: "pioneer".into(),
                finding_kind: FindingKind::ForgottenThread,
                salience: 0.72,
                summary: format!("Pre-existing unread pioneer finding #{idx}"),
                anchor_ids: vec![aid.clone()],
                walk_path: vec![aid.clone()],
                suggested_edge: None,
                evidence_hash: format!("ev_full_{idx}"),
                peer_slice_id: None,
                model: None,
                extra_meta: None,
            })
            .unwrap();
        assert!(out.emitted, "finding #{idx} should emit before cap");
        if first_finding_id.is_none() {
            first_finding_id = out.finding_node_id;
        }
    }

    // Running `all` when `pioneer` is full must pause `pioneer` (0 steps, 0 LLM calls, 0 flags)
    // while `eraser` still executes homeostatic maintenance.
    let paused_report = vault
        .run_crawler(CrawlRequest {
            species: Some("all".into()),
            steps: Some(3),
            max_findings: Some(4),
            use_llm: Some(false),
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    let pioneer_rep = paused_report
        .species_reports
        .iter()
        .find(|r| r.species == "pioneer")
        .expect("pioneer report present");
    assert!(pioneer_rep.paused_inbox_full);
    assert_eq!(pioneer_rep.inbox_unread, v8::MAX_UNREAD_PER_SPECIES);
    assert_eq!(pioneer_rep.steps_executed, 0);
    assert_eq!(pioneer_rep.patches_inspected, 0);
    assert_eq!(pioneer_rep.findings_emitted, 0);
    assert_eq!(pioneer_rep.flags_planted, 0);
    assert_eq!(pioneer_rep.llm_calls, 0);

    let eraser_rep = paused_report
        .species_reports
        .iter()
        .find(|r| r.species == "eraser")
        .expect("eraser report present");
    assert!(!eraser_rep.paused_inbox_full);
    assert_eq!(eraser_rep.steps_executed, 1);

    // `--dry-run` still previews without pausing so operators can inspect candidate patches.
    let dry_report = vault
        .run_crawler(CrawlRequest {
            species: Some("pioneer".into()),
            steps: Some(2),
            max_findings: Some(2),
            use_llm: Some(false),
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert!(!dry_report.species_reports[0].paused_inbox_full);
    assert_eq!(
        dry_report.species_reports[0].inbox_unread,
        v8::MAX_UNREAD_PER_SPECIES
    );

    // Acknowledging 1 unread `pioneer` finding drops unread count to 24 and immediately unpauses
    // `pioneer`, clamping newly emitted findings to the 1 remaining slot.
    vault
        .resolve_inbox_item(ResolveInboxItemRequest {
            arrow_id: None,
            finding_node_id: first_finding_id,
            action: InboxAction::Acknowledge,
            promote_edge: None,
            inhibit_ttl_ms: None,
            theme_label: None,
        })
        .unwrap();
    let resumed_report = vault
        .run_crawler(CrawlRequest {
            species: Some("pioneer".into()),
            steps: Some(3),
            max_findings: Some(4),
            use_llm: Some(false),
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    let resumed = &resumed_report.species_reports[0];
    assert!(!resumed.paused_inbox_full);
    assert!(resumed.findings_emitted <= 1);
}

#[test]
fn doctor_stats_separates_actionable_spine_and_intentionally_dark_matter() {
    let vault = open_mem(ENTROPY_SOLO);
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_900_000_000i64;

    // 1. #meme target.
    add_node(
        &vault,
        "m-anchor",
        NodeKind::Meme,
        &root,
        None,
        "epistemic calibration",
        Visibility::Public,
        base,
    );

    // 2. Quarantined context_only TurnAssistant (must be intentionally_dark, NOT actionable).
    vault
        .insert_node(NewNode {
            id: "asst-ctx".into(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: "Long unendorsed assistant reply quarantined as context_only in local_meta."
                .into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"session_id": "s-q"}).to_string()),
            created_at: base + 100,
        })
        .unwrap();
    vault
        .update_local_meta("asst-ctx", json!({"context_only": true}))
        .unwrap();

    // 3. Micro turn + short turn + pruned wrapper (all intentionally_dark).
    add_node(
        &vault,
        "t-micro",
        NodeKind::TurnUser,
        &root,
        None,
        "ok",
        Visibility::Staged,
        base + 200,
    );
    add_node(
        &vault,
        "t-short",
        NodeKind::TurnUser,
        &root,
        None,
        "Brief 25-char prompt.",
        Visibility::Staged,
        base + 210,
    );
    vault
        .insert_node(NewNode {
            id: "t-pruned-wrap".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: "[IMPORTANT: You are running as a scheduled cron job.]".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: base + 220,
        })
        .unwrap();
    vault
        .update_local_meta("t-pruned-wrap", json!({"ui_state": "pruned"}))
        .unwrap();

    // 4. Connected document spine: `doc-root` + `blk-linked` (tagged) + `blk-sibling` (spine-connected).
    add_node(
        &vault,
        "doc-root",
        NodeKind::Block,
        &root,
        None,
        "# Calibration Essay",
        Visibility::Public,
        base + 300,
    );
    add_node(
        &vault,
        "blk-linked",
        NodeKind::Block,
        &root,
        Some("doc-root"),
        "Substantive opening paragraph explicitly linked to the epistemic calibration meme.",
        Visibility::Public,
        base + 310,
    );
    add_node(
        &vault,
        "blk-sibling",
        NodeKind::Block,
        &root,
        Some("doc-root"),
        "Substantive second paragraph inheriting connectivity from its parent document spine.",
        Visibility::Public,
        base + 320,
    );
    vault
        .insert_arrow(NewArrow {
            id: "a-tag-blk".into(),
            source_id: "blk-linked".into(),
            target_id: "m-anchor".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: base + 315,
            valid_until: None,
            created_at: base + 315,
        })
        .unwrap();

    // 5. Connected chat session spine: `sess-turn-1` (tagged) + `sess-turn-2` (spine-connected).
    for (id, body, ts) in [
        (
            "sess-turn-1",
            "First substantive prompt in an interactive session connected to epistemic calibration.",
            base + 400,
        ),
        (
            "sess-turn-2",
            "Second substantive follow-up prompt sharing the same interactive session spine.",
            base + 410,
        ),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: body.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(json!({"host": "codex", "session_id": "s-live-chat"}).to_string()),
                created_at: ts,
            })
            .unwrap();
    }
    vault
        .insert_arrow(NewArrow {
            id: "a-tag-sess".into(),
            source_id: "sess-turn-1".into(),
            target_id: "m-anchor".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: base + 405,
            valid_until: None,
            created_at: base + 405,
        })
        .unwrap();

    // 6. Synthetic Twitter monthly bucket: linking one tweet must NOT mark another unrelated
    // tweet in the same `twitter_2025-01` bucket as spine-connected!
    for (id, body, ts) in [
        (
            "tw-linked",
            "Substantive tweet about epistemic calibration inside the January archive bucket.",
            base + 500,
        ),
        (
            "tw-actionable",
            "Completely unrelated substantive tweet inside the same January archive bucket.",
            base + 510,
        ),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: body.into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({"host": "twitter", "session_id": "twitter_2025-01"}).to_string(),
                ),
                created_at: ts,
            })
            .unwrap();
    }
    vault
        .insert_arrow(NewArrow {
            id: "a-tag-tw".into(),
            source_id: "tw-linked".into(),
            target_id: "m-anchor".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: base + 505,
            valid_until: None,
            created_at: base + 505,
        })
        .unwrap();

    // 7. Standalone unlinked substantive Block (genuinely actionable dark matter).
    add_node(
        &vault,
        "blk-orphan",
        NodeKind::Block,
        &root,
        None,
        "Standalone substantive physics essay note with zero associative links anywhere in its doc.",
        Visibility::Public,
        base + 600,
    );

    // 8. Mixed-visibility session: a `vault_only` turn holding an associative arrow MUST NOT
    //    credit the session spine as connected for a readable unlinked turn in the same session.
    vault
        .insert_node(NewNode {
            id: "priv-linked".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content:
                "Private vault-only reflection tagged with anchor meme inside a mixed session."
                    .into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"host": "antigravity", "session_id": "sess-mixed-priv"}).to_string(),
            ),
            created_at: base + 700,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a-tag-priv".into(),
            source_id: "priv-linked".into(),
            target_id: "m-anchor".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: base + 705,
            valid_until: None,
            created_at: base + 705,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "pub-in-mixed-sess".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content:
                "Readable substantive turn sharing session_id with a private vault-only linked turn."
                    .into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"host": "antigravity", "session_id": "sess-mixed-priv"}).to_string(),
            ),
            created_at: base + 710,
        })
        .unwrap();

    let report = vault.doctor_audit(DoctorRequest::default()).unwrap();
    let s = &report.stats;
    // Raw dark matter = asst-ctx, t-micro, t-short, t-pruned-wrap, doc-root (heading),
    // blk-sibling, sess-turn-2, tw-actionable, blk-orphan, pub-in-mixed-sess = 10.
    assert_eq!(s.dark_matter_nodes, 10, "raw dark_matter_nodes={s:?}");
    // Substantive = blk-linked, blk-sibling, sess-turn-1, sess-turn-2, tw-linked, tw-actionable,
    // blk-orphan, pub-in-mixed-sess = 8.
    assert_eq!(s.substantive_nodes, 8, "substantive_nodes={s:?}");
    // Spine-connected = blk-sibling, sess-turn-2 = 2 (`priv-linked` must NOT credit sess-mixed-priv!).
    assert_eq!(
        s.spine_connected_dark_matter_nodes, 2,
        "spine_connected_dark_matter_nodes={s:?}"
    );
    // Actionable = tw-actionable, blk-orphan, pub-in-mixed-sess = 3 (3/8 = 37.5% <= 50%).
    assert_eq!(
        s.actionable_dark_matter_nodes, 3,
        "actionable_dark_matter_nodes={s:?}"
    );
    // Intentionally dark = asst-ctx, t-micro, t-short, t-pruned-wrap, doc-root = 5.
    assert_eq!(
        s.intentionally_dark_nodes, 5,
        "intentionally_dark_nodes={s:?}"
    );
    assert_eq!(
        s.actionable_dark_matter_nodes
            + s.spine_connected_dark_matter_nodes
            + s.intentionally_dark_nodes,
        s.dark_matter_nodes
    );
    // Even though raw dark_matter_nodes > 50%, actionable is 3/8 = 37.5% <= 50%,
    // so `dark_matter_sparsity` must NOT fire!
    assert!(
        !report
            .issues
            .iter()
            .any(|i| i.code == "dark_matter_sparsity"),
        "dark_matter_sparsity must track actionable ratio, not raw quarantined/noise ratio: {:?}",
        report.issues
    );
}

#[test]
fn crawler_ignore_inbox_cap_allows_opt_in_override_while_default_still_pauses_at_25() {
    let vault = open_mem([0x89; 32]);
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_798_500_000_000i64;

    // Seed 28 distinct readable anchors so per-anchor cap (3) never trips before species cap (25).
    for i in 0..28 {
        add_node(
            &vault,
            &format!("cap-anc-{i}"),
            NodeKind::Block,
            &root,
            None,
            &format!("Substantive anchor block #{i} exploring semantic geometry and invariance."),
            Visibility::Public,
            base + i as i64 * 100,
        );
    }
    // Fill `pioneer` inbox to exact MAX_UNREAD_PER_SPECIES (25).
    for i in 0..v8::MAX_UNREAD_PER_SPECIES {
        let res = vault
            .emit_crawler_finding(v8::EmitCrawlerFindingRequest {
                species: "pioneer".into(),
                finding_kind: FindingKind::ForgottenThread,
                salience: 0.72,
                summary: format!("Seeded unread finding #{i}"),
                anchor_ids: vec![format!("cap-anc-{i}")],
                walk_path: vec![format!("cap-anc-{i}")],
                suggested_edge: None,
                evidence_hash: format!("cap-seed-hash-{i}"),
                peer_slice_id: None,
                model: None,
                extra_meta: None,
            })
            .unwrap();
        assert!(res.emitted);
    }

    // Default (`ignore_inbox_cap: false`) MUST pause with zero steps.
    let paused = vault
        .run_crawler(CrawlRequest {
            species: Some("pioneer".into()),
            steps: Some(2),
            max_findings: Some(2),
            use_llm: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(paused.species_reports[0].paused_inbox_full);
    assert_eq!(paused.species_reports[0].steps_executed, 0);

    // Explicit opt-in (`ignore_inbox_cap: true`) walks cleanly without pausing!
    let overridden = vault
        .run_crawler(CrawlRequest {
            species: Some("pioneer".into()),
            steps: Some(2),
            max_findings: Some(2),
            use_llm: Some(false),
            ignore_inbox_cap: true,
            ..Default::default()
        })
        .unwrap();
    assert!(!overridden.species_reports[0].paused_inbox_full);
    assert!(overridden.species_reports[0].steps_executed >= 1);
}
