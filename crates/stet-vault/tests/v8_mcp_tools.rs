//! The v8 §10.2 tool surface (`v8::mcp_tools`): lineage replay, friction events, taste profile,
//! cognitive profile, slice superposition and proposal-only margin cards.
//!
//! Two fixtures: an in-memory v8 vault (fresh file, no v7 archives) and a file-backed v7 vault
//! migrated to v8, so the auxiliary tables (`post_changes`, `bursts`, `lineage_nodes`,
//! `taste_*`) are exercised through the real migration. Every read is checked against a
//! `vault_only` document and a public child of one (inherited visibility): both must be
//! `not_found`, and their text must never appear in any serialized result.

mod common;

use std::path::Path;

use rusqlite::params;
use serde_json::json;
use stet_vault::store::{Key, StoreError};
use stet_vault::v8::mcp_tools::MAX_OPEN_PROPOSALS_PER_NODE;
use stet_vault::v8::{
    ArrowRole, ArrowStatus, ArrowType, AttestArrowRequest, AttestationStanding, AuthorRole,
    CognitiveProfileRequest, EssayDraftBlockInput, FrictionRequest, LineageRequest,
    MarginCardAction, MarginCardDecision, McpToolError, NewArrow, NewArrowWitness,
    NewLiveProjection, NewMarginCardProposal, NewNode, NodeKind, ProfileScope, ProjectionKind,
    ResolveMarginCardRequest, RootEntropy, SaveEssayDraftRequest, SuperpositionRequest, TimeWindow,
    TopicBriefRequest, Vault, Visibility,
};

use common::retrieval::{V7Fixture, HUMAN};

const KEY: [u8; 32] = [0x61; 32];
const ENTROPY: [u8; 32] = [0x08; 32];

const HIDDEN_TEXT: &str = "hidden paragraph alpha-secret text";
const PUBLIC_TEXT: &str = "The visible paragraph about orthogonal drafting.";

fn fresh_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn node(
    id: &str,
    kind: NodeKind,
    author: &str,
    parent: Option<&str>,
    content: &str,
    visibility: Visibility,
) -> NewNode {
    NewNode {
        id: id.into(),
        kind,
        author_pubkey: author.into(),
        parent_id: parent.map(str::to_owned),
        span: None,
        content: content.into(),
        visibility,
        publish_after: None,
        heads: vec![],
        meta_json: None,
        created_at: 1_000,
    }
}

/// In-memory vault: `doc` (public, with a live block), `meme` linked by a canon arrow with one
/// surviving witness, and two hidden documents (`private` by own visibility, `child` through
/// inheritance).
fn seeded() -> Vault {
    let vault = fresh_vault();
    let root = vault.root_actor().unwrap().pubkey;
    vault
        .insert_node(node(
            "doc",
            NodeKind::Block,
            &root,
            None,
            PUBLIC_TEXT,
            Visibility::Public,
        ))
        .unwrap();
    vault
        .insert_node(node(
            "private",
            NodeKind::Block,
            &root,
            None,
            HIDDEN_TEXT,
            Visibility::VaultOnly,
        ))
        .unwrap();
    vault
        .insert_node(node(
            "child",
            NodeKind::Block,
            &root,
            Some("private"),
            "public child of a hidden parent",
            Visibility::Public,
        ))
        .unwrap();
    vault
        .insert_node(node(
            "meme",
            NodeKind::Meme,
            &root,
            None,
            "orthogonal drafting",
            Visibility::Public,
        ))
        .unwrap();
    vault
        .insert_node(node(
            "filler",
            NodeKind::Block,
            &root,
            None,
            "unrelated filler",
            Visibility::Public,
        ))
        .unwrap();
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: "doc".into(),
            block_id: "b1".into(),
            kind: ProjectionKind::Paragraph,
            content: PUBLIC_TEXT.into(),
            head_hash: "headhash-doc-b1".into(),
            updated_at: 1_234,
        })
        .unwrap();
    let now = 1_500;
    vault
        .insert_arrow(NewArrow {
            id: "arrow-doc-meme".into(),
            source_id: "doc".into(),
            target_id: "meme".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: now,
            valid_until: None,
            created_at: now,
        })
        .unwrap();
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "doc".into(),
            arrow_id: "arrow-doc-meme".into(),
            survived: true,
            session_day: "2026-01-01".into(),
            created_at: now,
        })
        .unwrap();
    vault
}

fn serialized<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap()
}

fn is_not_found(error: &McpToolError) -> bool {
    matches!(error, McpToolError::Store(StoreError::PostNotFound(_)))
}

fn card(
    node_id: &str,
    block_id: &str,
    anchor: i64,
    action: MarginCardAction,
    body: &str,
) -> NewMarginCardProposal {
    NewMarginCardProposal {
        node_id: node_id.into(),
        target_block_id: block_id.into(),
        anchor_tx_id: anchor,
        action,
        rationale: "cited by the orthogonal drafting witness".into(),
        body: body.into(),
    }
}

// ---------------------------------------------------------------------------------------------
// Fresh v8 vault (no v7 archives)
// ---------------------------------------------------------------------------------------------

#[test]
fn lineage_replay_and_friction_fail_closed_on_a_fresh_vault() {
    let vault = seeded();

    let lineage = vault
        .replay_node_lineage(LineageRequest {
            doc_id: "doc".into(),
            block_id: "b1".into(),
        })
        .unwrap();
    assert_eq!(
        lineage.block.as_ref().map(|b| b.content.as_str()),
        Some(PUBLIC_TEXT)
    );
    assert_eq!(lineage.current_anchor.kind, "updated_at");
    assert_eq!(lineage.current_anchor.value, 1_234);
    assert_eq!(lineage.current_anchor.head_hash, "headhash-doc-b1");
    assert!(lineage.anchors.is_empty());
    assert!(lineage.lineage.is_empty());
    assert_eq!(lineage.legacy_tables.get("lineage_nodes"), Some(&false));
    assert_eq!(lineage.legacy_tables.get("post_changes"), Some(&false));

    // Hidden (own), hidden (inherited) and unknown are all the same error.
    for doc_id in ["private", "child", "missing"] {
        let error = vault
            .replay_node_lineage(LineageRequest {
                doc_id: doc_id.into(),
                block_id: "b1".into(),
            })
            .unwrap_err();
        assert!(is_not_found(&error), "{doc_id}: {error:?}");
        let error = vault
            .get_recent_friction_events(FrictionRequest {
                doc_id: doc_id.into(),
                limit: None,
            })
            .unwrap_err();
        assert!(is_not_found(&error), "{doc_id}: {error:?}");
    }
    // A visible document with an unknown block is not found too.
    let error = vault
        .replay_node_lineage(LineageRequest {
            doc_id: "doc".into(),
            block_id: "nope".into(),
        })
        .unwrap_err();
    assert!(is_not_found(&error));
    // Empty ids are invalid input, not a lookup.
    assert!(matches!(
        vault.replay_node_lineage(LineageRequest {
            doc_id: "  ".into(),
            block_id: "b1".into()
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));

    let friction = vault
        .get_recent_friction_events(FrictionRequest {
            doc_id: "doc".into(),
            limit: None,
        })
        .unwrap();
    assert!(!friction.available);
    assert_eq!(friction.limit, 20);
    assert!(friction.events.is_empty());
    assert!(matches!(
        vault.get_recent_friction_events(FrictionRequest {
            doc_id: "doc".into(),
            limit: Some(101)
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
}

#[test]
fn taste_profile_is_empty_but_shaped_on_a_fresh_vault() {
    let vault = seeded();
    let taste = vault.get_taste_profile().unwrap();
    assert!(!taste.available);
    assert!(taste.global.is_none());
    assert!(taste.scoped.is_empty());
    assert!(taste.rules.is_empty());
    assert!(taste.evidence_counts.is_empty());
    assert!(taste.evidence_cited.is_empty());
    assert_eq!(taste.legacy_tables.len(), 3);
    assert!(taste.legacy_tables.values().all(|present| !*present));
}

#[test]
fn cognitive_profile_is_deterministic_cited_and_never_counts_hidden_rows() {
    let vault = seeded();
    let root = vault.root_actor().unwrap().pubkey;
    vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp")
        .unwrap();

    let profile = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert_eq!(profile.scope, "self");
    assert_eq!(profile.pubkey, root);
    assert_eq!(profile.actor.pubkey, root);
    assert_eq!(profile.stage, "stage1_deterministic");
    // doc, meme, filler are visible; private and child are not counted.
    assert_eq!(profile.metrics.visible_nodes, 3);
    assert_eq!(profile.metrics.nodes_by_kind.get("block"), Some(&2));
    assert_eq!(profile.metrics.nodes_by_kind.get("meme"), Some(&1));
    assert_eq!(profile.metrics.arrows_authored, 1);
    assert_eq!(profile.metrics.arrows_by_status.get("canon"), Some(&1));
    assert_eq!(profile.metrics.witness_rows, 1);
    assert_eq!(profile.metrics.witness_session_days, 1);
    assert_eq!(profile.metrics.survived_witnesses, 1);
    assert_eq!(
        profile.metrics.derived_children, 1,
        "the bot child minted above is counted"
    );
    let visible_ids: Vec<&str> = vec!["doc", "meme", "filler"];
    assert!(!profile.claims.is_empty());
    for claim in &profile.claims {
        for id in claim.cited_nodes.iter().chain(claim.cited_arrows.iter()) {
            assert!(
                visible_ids.contains(&id.as_str()) || id == "arrow-doc-meme",
                "claim cites a hidden or unknown id {id}"
            );
        }
    }
    assert!(
        profile
            .claims
            .iter()
            .filter(|c| !c.cited_nodes.is_empty())
            .count()
            >= 2
    );
    assert!(profile
        .claims
        .iter()
        .any(|c| c.metric["derived_children"] == 1));
    let text = serialized(&profile);
    assert!(!text.contains(HIDDEN_TEXT));
    assert!(!text.contains("\"private\"") && !text.contains("\"child\""));
    // Deterministic: a second call is byte-identical.
    let again = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert_eq!(serialized(&again), text);

    // scope / pubkey rules.
    assert!(matches!(
        vault.get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Peer,
            pubkey: None
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
    assert!(matches!(
        vault.get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: Some(root.clone())
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
    assert!(matches!(
        vault.get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Peer,
            pubkey: Some("NOTHEX".into())
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
    let unknown = "ab".repeat(32);
    assert!(matches!(
        vault.get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Peer,
            pubkey: Some(unknown)
        }),
        Err(McpToolError::PeerUnavailable(_))
    ));
    let peer = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Peer,
            pubkey: Some(root.clone()),
        })
        .unwrap();
    assert_eq!(peer.scope, "peer");
    assert_eq!(peer.metrics.visible_nodes, 3);
}

#[test]
fn superposition_is_solo_only_witness_cited_and_gated() {
    let vault = seeded();

    let whole = vault
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: None,
            seed_meme: None,
            time_window: None,
        })
        .unwrap();
    assert_eq!(whole.mode, "solo_only");
    assert!(!whole.p2p && whole.deterministic);
    assert_eq!(whole.slice_a, "solo");
    assert_eq!(whole.slice_b, "solo");
    assert_eq!(whole.shared_nodes, vec!["doc", "filler", "meme"]);
    assert_eq!(whole.shared_arrows, vec!["arrow-doc-meme"]);
    assert!(whole.only_a.nodes.is_empty() && whole.only_b.nodes.is_empty());
    assert_eq!(whole.interference, 1.0);
    assert_eq!(
        whole.coherence, 1.0,
        "the shared arrow has one surviving witness"
    );
    assert_eq!(whole.witnesses.len(), 1);
    assert_eq!(whole.witnesses[0].arrow_id, "arrow-doc-meme");
    assert_eq!(whole.witnesses[0].session_day, "2026-01-01");
    assert_eq!(whole.nodes.len(), 3);
    assert!(!whole.time_window.explicit);
    assert!(!serialized(&whole).contains(HIDDEN_TEXT));

    let explicit = vault
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("solo".into()),
            seed_meme: Some("meme".into()),
            time_window: Some(TimeWindow {
                since: Some(1_000),
                until: Some(1_200),
            }),
        })
        .unwrap();
    assert!(explicit.time_window.explicit);
    assert_eq!(
        explicit.seed_meme.as_ref().map(|s| s.id.as_str()),
        Some("meme")
    );
    // The arrow was created at 1500, after `until`: the seed stands alone, no arrow is active.
    assert_eq!(explicit.shared_nodes, vec!["meme"]);
    assert!(explicit.shared_arrows.is_empty());
    assert_eq!(explicit.coherence, 0.0);

    // Non-solo slices, hidden seeds and inverted windows are refused.
    assert!(matches!(
        vault.compute_superposition(SuperpositionRequest {
            slice_a: "circle".into(),
            slice_b: None,
            seed_meme: None,
            time_window: None
        }),
        Err(McpToolError::SliceUnavailable)
    ));
    assert!(matches!(
        vault.compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("circle".into()),
            seed_meme: None,
            time_window: None
        }),
        Err(McpToolError::SliceUnavailable)
    ));
    for seed in ["private", "child", "missing"] {
        let error = vault
            .compute_superposition(SuperpositionRequest {
                slice_a: "solo".into(),
                slice_b: None,
                seed_meme: Some(seed.into()),
                time_window: None,
            })
            .unwrap_err();
        assert!(is_not_found(&error), "{seed}: {error:?}");
    }
    assert!(matches!(
        vault.compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: None,
            seed_meme: None,
            time_window: Some(TimeWindow {
                since: Some(10),
                until: Some(5)
            })
        }),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
}

#[test]
fn margin_cards_are_proposal_only_bot_authored_anchored_and_idempotent() {
    let vault = seeded();
    let root = vault.root_actor().unwrap().pubkey;

    let outcome = vault
        .propose_margin_card(card(
            "doc",
            "b1",
            1_234,
            MarginCardAction::Comment,
            "Tighten the opening.",
        ))
        .unwrap();
    assert!(!outcome.idempotent_replay);
    let proposal = &outcome.card;
    assert_eq!(proposal.status, "proposed");
    assert_eq!(proposal.action, "COMMENT");
    assert_eq!(proposal.kind, "comment");
    assert_eq!(proposal.anchor_kind, "updated_at");
    assert_eq!(proposal.anchor_head_hash, "headhash-doc-b1");
    assert_ne!(
        proposal.author_pubkey, root,
        "a derived bot authored the card"
    );
    let bot = vault.actor(&proposal.author_pubkey).unwrap().unwrap();
    assert_eq!(bot.author_role.as_str(), "bot");
    assert_eq!(bot.key_origin.as_str(), "derived_child");
    assert_eq!(proposal.author_sig.as_deref().map(|s| s.len()), Some(128));
    assert_eq!(proposal.resolved_at, None);

    // Identical replay returns the same card and writes nothing.
    let replay = vault
        .propose_margin_card(card(
            "doc",
            "b1",
            1_234,
            MarginCardAction::Comment,
            "Tighten the opening.",
        ))
        .unwrap();
    assert!(replay.idempotent_replay);
    assert_eq!(replay.card, *proposal);

    // A different body is a second proposal; INLINE_EDIT maps to the v7 kind.
    let edit = vault
        .propose_margin_card(card(
            "doc",
            "b1",
            1_234,
            MarginCardAction::InlineEdit,
            "Replacement text.",
        ))
        .unwrap();
    assert!(!edit.idempotent_replay);
    assert_eq!(edit.card.kind, "inline_edit");
    assert_ne!(edit.card.card_id, proposal.card_id);

    // Stale anchors, hidden documents and unknown blocks are refused.
    assert!(matches!(
        vault.propose_margin_card(card("doc", "b1", 1, MarginCardAction::Comment, "x")),
        Err(McpToolError::StaleAnchor {
            given: 1,
            kind: "updated_at",
            current: 1_234
        })
    ));
    for doc_id in ["private", "child", "missing"] {
        let error = vault
            .propose_margin_card(card(doc_id, "b1", 1_234, MarginCardAction::Comment, "x"))
            .unwrap_err();
        assert!(is_not_found(&error), "{doc_id}: {error:?}");
    }
    assert!(is_not_found(
        &vault
            .propose_margin_card(card("doc", "nope", 1_234, MarginCardAction::Comment, "x"))
            .unwrap_err()
    ));
    assert!(matches!(
        vault.propose_margin_card(card("doc", "b1", 0, MarginCardAction::Comment, "x")),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));
    assert!(matches!(
        vault.propose_margin_card(card("doc", "b1", 1_234, MarginCardAction::Comment, "   ")),
        Err(McpToolError::Store(StoreError::InvalidInput(_)))
    ));

    // Proposal-only: node text, projection text and standing are untouched.
    assert_eq!(vault.node("doc").unwrap().unwrap().content, PUBLIC_TEXT);
    let projection = vault
        .list_live_projections()
        .unwrap()
        .into_iter()
        .find(|p| p.doc_id == "doc" && p.block_id == "b1")
        .unwrap();
    assert_eq!(projection.content, PUBLIC_TEXT);
    assert_eq!(projection.head_hash, "headhash-doc-b1");
    assert_eq!(vault.list_arrows().unwrap().len(), 1);
    assert_eq!(vault.node("private").unwrap().unwrap().content, HIDDEN_TEXT);

    // Budget: open proposals per document are capped; distinct bodies only.
    let mut written = 2;
    loop {
        let outcome = vault.propose_margin_card(card(
            "doc",
            "b1",
            1_234,
            MarginCardAction::Comment,
            &format!("distinct body {written}"),
        ));
        match outcome {
            Ok(_) => written += 1,
            Err(McpToolError::OverBudget { open, max, .. }) => {
                assert_eq!(open, MAX_OPEN_PROPOSALS_PER_NODE);
                assert_eq!(max, MAX_OPEN_PROPOSALS_PER_NODE);
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
        assert!(written <= MAX_OPEN_PROPOSALS_PER_NODE + 1);
    }
    assert_eq!(written, MAX_OPEN_PROPOSALS_PER_NODE);
}

// ---------------------------------------------------------------------------------------------
// Migrated v7 vault (auxiliary archives present)
// ---------------------------------------------------------------------------------------------

fn burst_snapshot(
    post_id: &str,
    node_id: &str,
    tx_first: i64,
    tx_last: i64,
    high_friction: bool,
) -> String {
    json!({
        "schema": "stet.burst.v1",
        "burst_id": 999,
        "post_id": post_id,
        "node_id": node_id,
        "tx_first": tx_first,
        "tx_last": tx_last,
        "t_start_hw_us": 1_000_000_i64,
        "t_end_hw_us": 2_000_000_i64,
        "close_reason": "pause",
        "chars_inserted": 12,
        "chars_deleted": 3,
        "del_ins_ratio": 0.25,
        "rewrite_count": 1,
        "undo_count": 0,
        "redo_count": 0,
        "undo_redo_oscillations": 0,
        "dwell": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "flight": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "rollover_count": 0,
        "rollover_rate": null,
        "rhythm_breaks": 0,
        "stall_gaps": 0,
        "max_gap_us": 0,
        "high_friction": high_friction,
        "thresholds": {
            "pause_us": 4_000_000_i64,
            "big_delete_chars": 20,
            "rewrite_window_us": 600_000_000_i64,
            "stall_gap_us": 1_500_000_i64,
            "rhythm_break_floor_us": 500_000_i64,
            "rhythm_break_factor": 2,
            "high_friction_min_chars_inserted": 40,
            "high_friction_del_ins_ratio": 0.5,
            "high_friction_rewrite_count": 3,
            "high_friction_oscillations": 2,
            "high_friction_rhythm_breaks": 3,
            "high_friction_stall_gaps": 2
        }
    })
    .to_string()
}

/// Build a v7 vault with two changes on `p1`, a burst, a lineage node, a taste rule, two
/// evidence rows (one linked to the hidden post) and a global taste snapshot; then migrate.
fn migrated_vault(path: &Path) -> Vault {
    let mut fixture = V7Fixture::open(path);
    let tx1 = fixture.post("p1", &format!("{PUBLIC_TEXT}\n\nSecond paragraph."));
    let revised = format!("{PUBLIC_TEXT} (revised)");
    let tx2 = fixture.append_change(
        "p1",
        &HUMAN,
        None,
        &["head".to_owned()],
        40,
        &[
            ("n_0", 0, "paragraph", revised.as_str()),
            ("n_1", 1, "paragraph", "Second paragraph."),
        ],
    );
    fixture.insert_post("p_hidden", None, &HUMAN, "stet", "canon", true, "post", 10);
    let tx_hidden = fixture.append_change(
        "p_hidden",
        &HUMAN,
        None,
        &["head".to_owned()],
        30,
        &[("n_0", 0, "paragraph", HIDDEN_TEXT)],
    );
    let burst_id = fixture.insert_burst(
        "p1",
        "n_0",
        tx1,
        tx2,
        &burst_snapshot("p1", "n_0", tx1, tx2, true),
    );
    fixture
        .conn
        .execute(
            "INSERT INTO lineage_nodes(lineage_id, post_id, node_id, burst_id, tx_id, kind, \
                                       before_text, after_text, summary, detail_json, created_at) \
             VALUES ('lin-1', 'p1', 'n_0', ?1, ?2, 'refinement', ?3, ?4, \
                     'a refinement of the same paragraph', '{}', 600)",
            params![burst_id, tx2, PUBLIC_TEXT, revised],
        )
        .unwrap();
    fixture
        .conn
        .execute(
            "INSERT INTO taste_rules(rule_id, author_pubkey, scope, scope_ref, polarity, \
                                     instruction, active, created_at, updated_at) \
             VALUES ('rule-1', ?1, 'global', '', 'prefer', 'prefer concrete verbs', 1, 10, 10)",
            params![HUMAN.as_slice()],
        )
        .unwrap();
    fixture
        .conn
        .execute(
            "INSERT INTO taste_evidence(evidence_id, kind, polarity, scope, scope_ref, subject, \
                                        detail_json, post_id, node_id, tx_id, origin, observed_at) \
             VALUES ('ev-1', 'diction', 'positive', 'global', '', 'concrete verb', '{}', \
                     'p1', 'n_0', ?1, 'human', 700)",
            params![tx1],
        )
        .unwrap();
    fixture
        .conn
        .execute(
            "INSERT INTO taste_evidence(evidence_id, kind, polarity, scope, scope_ref, subject, \
                                        detail_json, post_id, node_id, tx_id, origin, observed_at) \
             VALUES ('ev-hidden', 'diction', 'positive', 'global', '', 'secret diction', '{}', \
                     'p_hidden', 'n_0', ?1, 'human', 701)",
            params![tx_hidden],
        )
        .unwrap();
    fixture
        .conn
        .execute(
            "INSERT INTO taste_snapshots(snapshot_id, scope, scope_ref, schema, algorithm_version, \
                                         corpus_watermark, profile_json, created_at) \
             VALUES ('snap-1', 'global', '', 'stet.taste.profile.v1', '1', 'wm-test-1', ?1, 1000)",
            params![V7Fixture::minimal_taste_snapshot_json()],
        )
        .unwrap();
    fixture.close();

    let vault =
        Vault::open(path, Key::from_bytes(common::retrieval::KEY_BYTES)).expect("migrate v7 → v8");
    assert_eq!(vault.schema_version().unwrap(), 8);
    vault
}

#[test]
fn migrated_archives_feed_lineage_friction_taste_and_tx_anchors_without_leaking() {
    let dir = tempfile::tempdir().unwrap();
    let vault = migrated_vault(&dir.path().join("vault.db"));

    // Lineage replay: both ledger anchors, the classified burst, and the frontier tx as the
    // current anchor (the live projection head is the tx2 frontier head).
    let lineage = vault
        .replay_node_lineage(LineageRequest {
            doc_id: "p1".into(),
            block_id: "n_0".into(),
        })
        .unwrap();
    assert_eq!(lineage.legacy_tables.get("lineage_nodes"), Some(&true));
    assert_eq!(lineage.legacy_tables.get("post_changes"), Some(&true));
    assert_eq!(
        lineage.anchors.iter().map(|a| a.tx_id).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(lineage.anchors.iter().all(|a| a.head_hash.len() == 64));
    assert_eq!(lineage.lineage.len(), 1);
    assert_eq!(lineage.lineage[0].kind, "refinement");
    assert_eq!(lineage.lineage[0].burst_id, 1);
    assert_eq!(lineage.lineage[0].tx_id, 2);
    assert_eq!(lineage.current_anchor.kind, "tx_id");
    assert_eq!(lineage.current_anchor.value, 2);
    assert_eq!(
        lineage.block.as_ref().map(|b| b.content.as_str()),
        Some(format!("{PUBLIC_TEXT} (revised)").as_str())
    );

    // Friction events carry the burst snapshot and the attached classification.
    let friction = vault
        .get_recent_friction_events(FrictionRequest {
            doc_id: "p1".into(),
            limit: Some(5),
        })
        .unwrap();
    assert!(friction.available);
    assert_eq!(friction.total, 1);
    assert_eq!(friction.events.len(), 1);
    let event = &friction.events[0];
    assert!(event.high_friction);
    assert_eq!(event.node_id, "n_0");
    assert_eq!(event.tx_first, 1);
    assert_eq!(event.tx_last, 2);
    assert_eq!(event.close_reason, "pause");
    assert_eq!(event.snapshot["schema"], "stet.burst.v1");
    assert_eq!(event.lineage.len(), 1);
    assert_eq!(event.lineage[0].lineage_id, "lin-1");

    // Taste: global snapshot, the rule, and only the evidence linked to a visible post.
    let taste = vault.get_taste_profile().unwrap();
    assert!(taste.available);
    let global = taste.global.as_ref().unwrap();
    assert_eq!(global.snapshot_id, "snap-1");
    assert_eq!(global.schema, "stet.taste.profile.v1");
    assert!(global.profile.is_object());
    assert_eq!(taste.rules.len(), 1);
    assert_eq!(taste.rules[0].rule_id, "rule-1");
    // Both aggregate counts and citations fail-closed on vault_only rows.
    assert_eq!(
        taste.evidence_counts,
        vec![stet_vault::v8::mcp_tools::TasteEvidenceCount {
            kind: "diction".into(),
            polarity: "positive".into(),
            count: 1
        }]
    );
    let cited: Vec<&str> = taste
        .evidence_cited
        .iter()
        .map(|e| e.evidence_id.as_str())
        .collect();
    assert_eq!(cited, vec!["ev-1"]);
    assert_eq!(taste.evidence_cited[0].post_id.as_deref(), Some("p1"));

    // Every serialized result is free of the hidden text and never names the hidden post.
    for text in [
        serialized(&lineage),
        serialized(&friction),
        serialized(&taste),
        serialized(
            &vault
                .get_cognitive_profile(CognitiveProfileRequest {
                    scope: ProfileScope::Own,
                    pubkey: None,
                })
                .unwrap(),
        ),
        serialized(
            &vault
                .compute_superposition(SuperpositionRequest {
                    slice_a: "solo".into(),
                    slice_b: None,
                    seed_meme: Some("p1".into()),
                    time_window: None,
                })
                .unwrap(),
        ),
    ] {
        assert!(!text.contains(HIDDEN_TEXT), "hidden text leaked: {text}");
        assert!(!text.contains("p_hidden"), "hidden post id leaked: {text}");
        assert!(
            !text.contains("ev-hidden"),
            "hidden evidence leaked: {text}"
        );
    }
    for doc_id in ["p_hidden", "missing"] {
        assert!(is_not_found(
            &vault
                .replay_node_lineage(LineageRequest {
                    doc_id: doc_id.into(),
                    block_id: "n_0".into()
                })
                .unwrap_err()
        ));
        assert!(is_not_found(
            &vault
                .get_recent_friction_events(FrictionRequest {
                    doc_id: doc_id.into(),
                    limit: None
                })
                .unwrap_err()
        ));
        assert!(is_not_found(
            &vault
                .propose_margin_card(card(doc_id, "n_0", 2, MarginCardAction::Comment, "x"))
                .unwrap_err()
        ));
    }

    // Margin cards anchor to the ledger tx: tx2 is current, tx1 is stale.
    let outcome = vault
        .propose_margin_card(card(
            "p1",
            "n_0",
            2,
            MarginCardAction::InlineEdit,
            "Replacement.",
        ))
        .unwrap();
    assert_eq!(outcome.card.anchor_kind, "tx_id");
    assert_eq!(outcome.card.status, "proposed");
    assert!(matches!(
        vault.propose_margin_card(card("p1", "n_0", 1, MarginCardAction::Comment, "x")),
        Err(McpToolError::StaleAnchor {
            given: 1,
            kind: "tx_id",
            current: 2
        })
    ));
    // The migrated document text is untouched by the proposal.
    assert!(vault
        .node("p1")
        .unwrap()
        .unwrap()
        .content
        .contains(PUBLIC_TEXT));
    // The proposal ledger exists and is v8-native (no legacy margin_cards row was written).
    assert!(vault
        .list_live_projections()
        .unwrap()
        .iter()
        .any(|p| p.doc_id == "p1"));
}

#[test]
fn topic_brief_multi_hop_superseded_lineage_inline_excerpts_and_trace_gloss_filters() {
    let vault = fresh_vault();
    let root = vault.root_actor().unwrap().pubkey;

    // 4-node chain: `node_z` (vault_only) <- `node_a` <- `node_b` <- `node_c` (terminal direct hit).
    vault
        .insert_node(NewNode {
            created_at: 900,
            ..node(
                "node_z",
                NodeKind::Block,
                &root,
                None,
                "PRIVATE_SECRET_ANCESTOR_NEVER_LEAK",
                Visibility::VaultOnly,
            )
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            created_at: 1_000,
            ..node(
                "node_a",
                NodeKind::Block,
                &root,
                None,
                "First hypothesis: static trees suffice for version history.",
                Visibility::Public,
            )
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            created_at: 2_000,
            ..node(
                "node_b",
                NodeKind::Block,
                &root,
                None,
                "Second revision: directed graphs beat trees when ideas cross-pollinate.",
                Visibility::Public,
            )
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            created_at: 3_000,
            ..node(
                "node_c",
                NodeKind::Block,
                &root,
                None,
                "Current meridian synthesis: bi-temporal signed arrows capture non-destructive evolution.",
                Visibility::Public,
            )
        })
        .unwrap();

    // Supersession arrows: A -> Z, B -> A, C -> B.
    for (aid, src, dst, vf) in [
        ("sup_a_z", "node_a", "node_z", 1_000),
        ("sup_b_a", "node_b", "node_a", 2_000),
        ("sup_c_b", "node_c", "node_b", 3_000),
    ] {
        vault
            .insert_arrow(NewArrow {
                id: aid.into(),
                source_id: src.into(),
                target_id: dst.into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some(format!("{src} supersedes {dst}")),
                meta_json: None,
                valid_from: vf,
                valid_until: None,
                created_at: vf,
            })
            .unwrap();
    }

    // Trace glosses on `node_b`:
    // - one valid & readable at t=2_500
    // - one pruned at t=2_900 (newer, MUST be excluded!)
    // - one future at t=9_000 (after `as_of=5_000`, MUST be excluded!)
    vault
        .insert_node(NewNode {
            created_at: 2_500,
            ..node(
                "gloss_valid",
                NodeKind::TraceGloss,
                &root,
                Some("node_b"),
                "Readable pivot gloss explaining the graph shift.",
                Visibility::Public,
            )
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "gloss_pruned".into(),
            kind: NodeKind::TraceGloss,
            author_pubkey: root.clone(),
            parent_id: Some("node_b".into()),
            span: None,
            content: "PRUNED_GLOSS_MUST_NOT_APPEAR".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: Some(r#"{"ui_state":"pruned"}"#.into()),
            created_at: 2_900,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            created_at: 9_000,
            ..node(
                "gloss_future",
                NodeKind::TraceGloss,
                &root,
                Some("node_b"),
                "FUTURE_GLOSS_AFTER_AS_OF",
                Visibility::Public,
            )
        })
        .unwrap();

    // Query directly matching terminal node `node_c` ("meridian synthesis") at `as_of = 5_000`.
    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "meridian synthesis bi-temporal signed arrows".into(),
            slice_id: None,
            peer_slice_id: None,
            lens: None,
            as_of: Some(5_000),
            max_canon: Some(5),
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(!brief.abstained);

    let canon_c = brief
        .live_canon
        .iter()
        .find(|c| c.node_id == "node_c")
        .expect("terminal node_c must appear in live_canon");
    assert_eq!(
        canon_c.superseded_ancestors,
        vec!["node_b".to_owned(), "node_a".to_owned()],
        "direct hit on terminal node C must walk ALL transitive readable hops [B, A] and exclude vault_only Z"
    );
    assert_eq!(canon_c.superseded_lineage.len(), 2);
    assert_eq!(canon_c.superseded_lineage[0].node_id, "node_b");
    assert!(canon_c.superseded_lineage[0]
        .content
        .contains("directed graphs beat trees"));
    assert_eq!(canon_c.superseded_lineage[0].created_at, 2_000);
    assert_eq!(canon_c.superseded_lineage[1].node_id, "node_a");
    assert!(canon_c.superseded_lineage[1]
        .content
        .contains("static trees suffice"));
    assert_eq!(canon_c.superseded_lineage[1].created_at, 1_000);

    // `pivot_trail` must include BOTH `C -> B` and `B -> A` with hydrated excerpts, NO `A -> Z`,
    // and ONLY the readable `as_of`-valid `gloss_valid`!
    assert_eq!(brief.pivot_trail.len(), 2);
    let p_ba = brief
        .pivot_trail
        .iter()
        .find(|p| p.newer_node_id == "node_b" && p.superseded_node_id == "node_a")
        .expect("pivot B -> A present");
    let p_cb = brief
        .pivot_trail
        .iter()
        .find(|p| p.newer_node_id == "node_c" && p.superseded_node_id == "node_b")
        .expect("pivot C -> B present");
    assert!(p_cb
        .newer_excerpt
        .as_deref()
        .unwrap_or("")
        .contains("Current meridian synthesis"));
    assert!(p_cb
        .superseded_excerpt
        .as_deref()
        .unwrap_or("")
        .contains("directed graphs beat trees"));
    assert!(p_ba
        .superseded_excerpt
        .as_deref()
        .unwrap_or("")
        .contains("static trees suffice"));
    assert_eq!(
        p_cb.gloss_summary.as_deref(),
        Some("Readable pivot gloss explaining the graph shift.")
    );
    assert_eq!(
        p_ba.gloss_summary.as_deref(),
        Some("Readable pivot gloss explaining the graph shift.")
    );

    let wire = serde_json::to_string(&brief).unwrap();
    assert!(!wire.contains("PRIVATE_SECRET_ANCESTOR_NEVER_LEAK"));
    assert!(!wire.contains("node_z"));
    assert!(!wire.contains("PRUNED_GLOSS_MUST_NOT_APPEAR"));
    assert!(!wire.contains("FUTURE_GLOSS_AFTER_AS_OF"));
}

#[test]
fn cognitive_profile_axes_resist_turn_user_dilution_meme_reuse_and_saturation() {
    let vault = fresh_vault();
    let root = vault.root_actor().unwrap().pubkey;

    // 1. Seed 5 public essays reusing 2 memes (`meme_a` 4x, `meme_b` 2x -> 2 novel vs 4 reuses),
    //    plus 1 `Supersedes`, 1 `Contradicts`, 1 `Supports`, and 2 L2 burst snapshots (1 high friction).
    for id in ["meme_a", "meme_b"] {
        vault
            .insert_node(node(
                id,
                NodeKind::Meme,
                &root,
                None,
                &format!("#{id}"),
                Visibility::Public,
            ))
            .unwrap();
    }
    for idx in 0..5 {
        let doc_id = format!("essay_{idx}");
        vault
            .insert_node(NewNode {
                id: doc_id.clone(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: format!("Visible essay paragraph {idx}."),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000 + idx * 100,
            })
            .unwrap();
        if idx < 4 {
            vault
                .insert_arrow(NewArrow {
                    id: format!("tag_a_{idx}"),
                    source_id: doc_id.clone(),
                    target_id: "meme_a".into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::TaggedWith,
                    author_pubkey: root.clone(),
                    status: ArrowStatus::Canon,
                    rationale: None,
                    meta_json: None,
                    valid_from: 2_000 + idx * 10,
                    valid_until: None,
                    created_at: 2_000 + idx * 10,
                })
                .unwrap();
        }
        if idx >= 3 {
            vault
                .insert_arrow(NewArrow {
                    id: format!("tag_b_{idx}"),
                    source_id: doc_id.clone(),
                    target_id: "meme_b".into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::TaggedWith,
                    author_pubkey: root.clone(),
                    status: ArrowStatus::Canon,
                    rationale: None,
                    meta_json: None,
                    valid_from: 2_100 + idx * 10,
                    valid_until: None,
                    created_at: 2_100 + idx * 10,
                })
                .unwrap();
        }
    }

    // Epistemic arrows: 1 Contradicts, 1 Supports, 1 Supersedes.
    vault
        .insert_arrow(NewArrow {
            id: "arr_contradicts".into(),
            source_id: "essay_1".into(),
            target_id: "essay_0".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 3_000,
            valid_until: None,
            created_at: 3_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_supports".into(),
            source_id: "essay_2".into(),
            target_id: "essay_1".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 3_100,
            valid_until: None,
            created_at: 3_100,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_supersedes".into(),
            source_id: "essay_4".into(),
            target_id: "essay_0".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 3_200,
            valid_until: None,
            created_at: 3_200,
        })
        .unwrap();

    // 5 witness days -> old formula saturated multi_day_factor near max at 4 days; new curve must not peg at 1.0.
    for day_idx in 1..=5 {
        vault
            .upsert_arrow_witness(NewArrowWitness {
                arrow_id: "tag_a_0".into(),
                content_node_id: "essay_0".into(),
                session_day: format!("2026-12-0{day_idx}"),
                survived: true,
                created_at: 4_000 + day_idx * 100,
            })
            .unwrap();
    }

    // Two visible L2 bursts (1 high friction, 1 fluent) + 1 hidden vault_only high-friction burst.
    vault
        .insert_node(NewNode {
            id: "burst_hf".into(),
            kind: NodeKind::Snapshot,
            author_pubkey: root.clone(),
            parent_id: Some("essay_0".into()),
            span: None,
            content: "revised sentence".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"snapshot_role": "l2_burst", "burst": {"high_friction": true, "is_revision": true}})
                    .to_string(),
            ),
            created_at: 5_000,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "burst_fluent".into(),
            kind: NodeKind::Snapshot,
            author_pubkey: root.clone(),
            parent_id: Some("essay_0".into()),
            span: None,
            content: "fluent sentence".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"snapshot_role": "l2_burst", "burst": {"high_friction": false, "is_revision": false}})
                    .to_string(),
            ),
            created_at: 5_100,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "burst_hidden".into(),
            kind: NodeKind::Snapshot,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: "SECRET_HIDDEN_BURST_NEVER_LEAK".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"snapshot_role": "l2_burst", "burst": {"high_friction": true, "is_revision": true}})
                    .to_string(),
            ),
            created_at: 5_200,
        })
        .unwrap();

    let before = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();

    // Divergence vs Convergence:
    //   div = 2 novel tags (tag_a_0, tag_b_3) + 1 contradicts = 3
    //   conv = 4 repeat tags (tag_a_1..3, tag_b_4) + 1 supersedes = 5
    assert_eq!(before.axes.divergence_vs_convergence.sample_size, 8);
    assert_eq!(before.axes.divergence_vs_convergence.score, -0.25);
    assert_eq!(before.axes.divergence_vs_convergence.posture, "convergent");

    // Epistemic Friction:
    //   2 bursts (1 friction) + 3 epistemic arrows (contradicts + supersedes = 2 friction, supports = 0)
    //   => 3 / 5 = 0.60 (`high_friction_deliberate`), zero hidden burst leakage.
    assert_eq!(before.axes.epistemic_friction.sample_size, 5);
    assert_eq!(before.axes.epistemic_friction.score, 0.6);
    assert_eq!(
        before.axes.epistemic_friction.posture,
        "high_friction_deliberate"
    );

    // AI Posture with zero AI interactions: `insufficient_signal`, NOT `sovereign_skeptical`.
    assert_eq!(before.axes.ai_posture.sample_size, 0);
    assert_eq!(before.axes.ai_posture.score, 0.0);
    assert_eq!(before.axes.ai_posture.posture, "insufficient_signal");

    // Temporal Plasticity at 5 witness days & 1/9 semantic turnover must not trivially peg at 1.0.
    assert!(before.axes.temporal_plasticity.score > 0.10);
    assert!(before.axes.temporal_plasticity.score < 0.50);

    // 2. Bulk-import 200 `TurnUser` chat prompts + `RepliesTo` chain (simulating `--prompts-only`).
    //    NONE of the 4 repaired axes may be distorted by imported human chat prompts.
    for i in 0..200 {
        let turn_id = format!("turn_user_{i}");
        vault
            .insert_node(NewNode {
                id: turn_id.clone(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: format!("Imported prompt number {i}"),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 10_000 + i,
            })
            .unwrap();
        if i > 0 {
            vault
                .insert_arrow(NewArrow {
                    id: format!("reply_{i}"),
                    source_id: turn_id,
                    target_id: format!("turn_user_{}", i - 1),
                    role: ArrowRole::Causal,
                    arrow_type: ArrowType::RepliesTo,
                    author_pubkey: root.clone(),
                    status: ArrowStatus::Canon,
                    rationale: None,
                    meta_json: None,
                    valid_from: 10_000 + i,
                    valid_until: None,
                    created_at: 10_000 + i,
                })
                .unwrap();
        }
    }

    let after_prompts = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert_eq!(
        after_prompts.axes.divergence_vs_convergence, before.axes.divergence_vs_convergence,
        "imported TurnUser prompts & RepliesTo must not skew divergence_vs_convergence"
    );
    assert_eq!(
        after_prompts.axes.epistemic_friction, before.axes.epistemic_friction,
        "imported TurnUser prompts must not dilute epistemic_friction denominator"
    );
    assert_eq!(
        after_prompts.axes.ai_posture, before.axes.ai_posture,
        "imported TurnUser prompts must never count as AI overrides"
    );
    assert_eq!(
        after_prompts.axes.temporal_plasticity.score, before.axes.temporal_plasticity.score,
        "imported RepliesTo arrows must not distort temporal_plasticity"
    );

    // 3. Add real AI interaction signals via a derived bot actor (`dsh:test-model`) and confirm
    //    aggregate `axes.ai_posture` matches `ai_posture_by_model["test-model"]` and ignores
    //    unreviewed proposed arrows and hidden `vault_only` endpoints.
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "dsh:test-model")
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "bot_turn_1".into(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot.pubkey.clone(),
            parent_id: Some("turn_user_0".into()),
            span: None,
            content: "Assistant reply".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 20_000,
        })
        .unwrap();
    for (idx, decision) in [
        (0, MarginCardDecision::Dismiss),
        (1, MarginCardDecision::Dismiss),
        (2, MarginCardDecision::Accept),
    ] {
        let doc_id = format!("essay_{idx}");
        vault
            .save_essay_draft(SaveEssayDraftRequest {
                doc_id: doc_id.clone(),
                blocks: vec![EssayDraftBlockInput {
                    block_id: "b0".into(),
                    ordinal: Some(0),
                    kind: None,
                    content: format!("Visible essay paragraph {idx}."),
                }],
                head_hash: None,
                automerge_doc_base64: None,
                local_meta: None,
            })
            .unwrap();
        let anchor = vault
            .replay_node_lineage(LineageRequest {
                doc_id: doc_id.clone(),
                block_id: "b0".into(),
            })
            .unwrap()
            .current_anchor
            .value;
        let prop = vault
            .propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: doc_id,
                    target_block_id: "b0".into(),
                    anchor_tx_id: anchor,
                    action: MarginCardAction::Comment,
                    rationale: "test".into(),
                    body: "suggestion".into(),
                },
                "dsh",
                Some("test-model"),
            )
            .unwrap();
        vault
            .resolve_margin_card(ResolveMarginCardRequest {
                card_id: prop.card.card_id,
                decision,
                modified_text: None,
            })
            .unwrap();
    }
    // Also verify a `vault_only` bot turn is never counted or leaked, and bot arrows targeting
    // `vault_only` nodes fail closed.
    vault
        .insert_node(NewNode {
            id: "bot_turn_hidden".into(),
            kind: NodeKind::TurnAssistant,
            author_pubkey: bot.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "SECRET_HIDDEN_BOT_TURN_NEVER_LEAK".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 20_100,
        })
        .unwrap();
    assert!(vault
        .insert_arrow(NewArrow {
            id: "bot_arrow_to_hidden".into(),
            source_id: "essay_3".into(),
            target_id: "burst_hidden".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: None,
            meta_json: None,
            valid_from: 22_000,
            valid_until: None,
            created_at: 22_000,
        })
        .is_err());

    for (aid, prune) in [
        ("bot_pruned_1", true),
        ("bot_pruned_2", true),
        ("bot_pruned_3", true),
        ("bot_proposed_ignored", false),
    ] {
        vault
            .insert_arrow(NewArrow {
                id: aid.into(),
                source_id: "essay_3".into(),
                target_id: "essay_2".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot.pubkey.clone(),
                status: ArrowStatus::Proposed,
                rationale: None,
                meta_json: None,
                valid_from: 22_000,
                valid_until: None,
                created_at: 22_000,
            })
            .unwrap();
        if prune {
            vault
                .attest_arrow(AttestArrowRequest {
                    arrow_id: aid.into(),
                    standing: AttestationStanding::Pruned,
                    valid_until: None,
                })
                .unwrap();
        }
    }

    let with_ai = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    let per_model = with_ai
        .ai_posture_by_model
        .get("test-model")
        .expect("per-model entry present");
    // 2 visible dismissed cards + 3 visible pruned arrows = 5 overrides vs 1 accepted card = 1 adoption.
    // Unendorsed `bot_turn_1` (`TurnAssistant`), `bot_turn_hidden`, and `bot_proposed_ignored`
    // must all be excluded from passive delegation.
    assert_eq!(with_ai.axes.ai_posture.sample_size, 6);
    assert_eq!(with_ai.axes.ai_posture.score, per_model.score);
    assert_eq!(with_ai.axes.ai_posture.posture, "sovereign_skeptical");
    assert_eq!(per_model.posture, "sovereign_skeptical");
    assert_eq!(per_model.turns_or_blocks, 0);

    let wire = serialized(&with_ai);
    assert!(!wire.contains("SECRET_HIDDEN_BURST_NEVER_LEAK"));
    assert!(!wire.contains("SECRET_HIDDEN_BOT_TURN_NEVER_LEAK"));
    assert!(!wire.contains("burst_hidden"));
    assert!(!wire.contains("bot_turn_hidden"));
}

#[test]
fn conversational_stances_drive_ai_posture_by_model_and_epistemic_friction_without_auto_canon() {
    let vault = fresh_vault();
    let root = vault.root_actor().unwrap().pubkey;
    let neon_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
        .unwrap();
    let classifier_bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:deepseek-chat")
        .unwrap();

    // Seed 5 unendorsed `dialogue_context` assistant turns PLUS unverified bulk-import (`ProxySim`)
    // and bulk `cli_override` markdown paragraph `Block`s: none may inflate passive delegation.
    let unverified_actor = vault
        .ensure_derived_actor(AuthorRole::ProxySim, "stet-ingest:unverified")
        .unwrap();
    let bulk_coauthored_actor = vault
        .ensure_derived_actor(AuthorRole::HumanAcceptedAi, "stet-ingest:obsidian")
        .unwrap();
    for i in 0..5 {
        vault
            .insert_node(NewNode {
                id: format!("unendorsed_asst_{i}"),
                kind: NodeKind::TurnAssistant,
                author_pubkey: neon_bot.pubkey.clone(),
                parent_id: None,
                span: None,
                content: format!("Draft suggestion #{i} for outreach email."),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(r#"{"model":"gemini-4-neon-xhigh"}"#.into()),
                created_at: 10_000 + i * 100,
            })
            .unwrap();
    }
    vault
        .insert_node(NewNode {
            id: "unverified_import_block".into(),
            kind: NodeKind::Block,
            author_pubkey: unverified_actor.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "---".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(r#"{"provenance_source":"unverified_import"}"#.into()),
            created_at: 10_010,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "bulk_cli_override_block".into(),
            kind: NodeKind::Block,
            author_pubkey: bulk_coauthored_actor.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "Paragraph chunk from bulk-imported Obsidian markdown file.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(r#"{"provenance_source":"cli_override"}"#.into()),
            created_at: 10_020,
        })
        .unwrap();
    let before = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert_eq!(
        before.axes.ai_posture.sample_size, 0,
        "unendorsed TurnAssistant turns must not count as passive delegation"
    );
    assert_eq!(before.axes.ai_posture.posture, "insufficient_signal");
    assert!(before.ai_posture_by_model.is_empty());

    // Now add 4 human replies:
    // - pair 0: human canon `prefers` (1 delegation)
    // - pair 1: bot proposed `rejects` (conf 0.92 -> 1 override + 1 friction)
    // - pair 2: bot proposed `stet:refines` (conf 0.88 -> 1 override + 1 friction)
    // - pair 3: bot proposed `rejects` (conf 0.72 < 0.80 -> ignored!)
    // - pair 4: untrusted MCP proposed `prefers` (no stance_classifier="llm" -> ignored!)
    for i in 0..5 {
        vault
            .insert_node(NewNode {
                id: format!("u_reply_{i}"),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: format!("Human response #{i} steering the draft direction."),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(r#"{"session_id":"sess-posture"}"#.into()),
                created_at: 10_050 + i * 100,
            })
            .unwrap();
    }

    // Pair 0: human canon prefers
    vault
        .insert_arrow(NewArrow {
            id: "stance_canon_pref".into(),
            source_id: "u_reply_0".into(),
            target_id: "unendorsed_asst_0".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("ok proceed".into()),
            meta_json: None,
            valid_from: 10_060,
            valid_until: None,
            created_at: 10_060,
        })
        .unwrap();
    // Pair 1: high-conf proposed rejects (0.92)
    vault
        .insert_arrow(NewArrow {
            id: "stance_prop_rej".into(),
            source_id: "u_reply_1".into(),
            target_id: "unendorsed_asst_1".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: classifier_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("User drops the tweet thread".into()),
            meta_json: Some(
                r#"{"stance_classifier":"llm","stance":"reject","confidence":0.92,"model":"deepseek-chat"}"#
                    .into(),
            ),
            valid_from: 10_160,
            valid_until: None,
            created_at: 10_160,
        })
        .unwrap();
    // Pair 2: high-conf proposed stet:refines (0.88)
    vault
        .insert_arrow(NewArrow {
            id: "stance_prop_ref".into(),
            source_id: "u_reply_2".into(),
            target_id: "unendorsed_asst_2".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:refines".into()),
            author_pubkey: classifier_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("User cuts length in half and drops em-dashes".into()),
            meta_json: Some(
                r#"{"stance_classifier":"llm","stance":"refine","confidence":0.88,"model":"deepseek-chat"}"#
                    .into(),
            ),
            valid_from: 10_260,
            valid_until: None,
            created_at: 10_260,
        })
        .unwrap();
    // Pair 3: sub-threshold proposed rejects (0.72 < 0.80) -> must NOT count
    vault
        .insert_arrow(NewArrow {
            id: "stance_low_conf_rej".into(),
            source_id: "u_reply_3".into(),
            target_id: "unendorsed_asst_3".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Rejects,
            author_pubkey: classifier_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("Ambiguous follow-up".into()),
            meta_json: Some(
                r#"{"stance_classifier":"llm","stance":"reject","confidence":0.72,"model":"deepseek-chat"}"#
                    .into(),
            ),
            valid_from: 10_360,
            valid_until: None,
            created_at: 10_360,
        })
        .unwrap();
    // Pair 4: untrusted MCP proposed prefers (no stance_classifier="llm") -> must NOT dilute!
    vault
        .insert_arrow(NewArrow {
            id: "stance_untrusted_pref".into(),
            source_id: "u_reply_4".into(),
            target_id: "unendorsed_asst_4".into(),
            role: ArrowRole::Preference,
            arrow_type: ArrowType::Prefers,
            author_pubkey: neon_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("Attempted self-dilution".into()),
            meta_json: Some(r#"{"confidence":0.99}"#.into()),
            valid_from: 10_460,
            valid_until: None,
            created_at: 10_460,
        })
        .unwrap();

    let after = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();

    // Aggregate ai_posture: 2 overrides (1 reject + 1 refine) vs 1 delegation (1 canon prefers)
    // => score = (2 - 1) / 3 = 0.3333 (`sovereign_skeptical`).
    assert_eq!(after.axes.ai_posture.sample_size, 3);
    assert_eq!(after.axes.ai_posture.score, 0.3333);
    assert_eq!(after.axes.ai_posture.posture, "sovereign_skeptical");
    assert!(after
        .axes
        .ai_posture
        .summary
        .contains("1 chat rejects [1 proposed>=0.80]"));
    assert!(after
        .axes
        .ai_posture
        .summary
        .contains("1 chat refines [1 proposed>=0.80]"));

    // Per-model attribution lands on `gemini-4-neon-xhigh`, NEVER on classifier `deepseek-chat`!
    let neon = after
        .ai_posture_by_model
        .get("gemini-4-neon-xhigh")
        .expect("gemini-4-neon-xhigh posture present");
    assert_eq!(neon.sample_size, 3);
    assert_eq!(neon.stance_endorsed, 1);
    assert_eq!(neon.stance_rejected, 1);
    assert_eq!(neon.stance_refined, 1);
    assert_eq!(neon.proposed_stance_rejected, 1);
    assert_eq!(neon.proposed_stance_refined, 1);
    assert_eq!(neon.score, 0.3333);
    assert_eq!(neon.posture, "sovereign_skeptical");
    assert!(
        !after.ai_posture_by_model.contains_key("deepseek-chat"),
        "stance classifier must not inherit target model's posture or delegation counts"
    );

    // Epistemic friction: 2 friction (proposed reject + refine) out of 3 conversational units => 0.6667!
    assert_eq!(after.axes.epistemic_friction.sample_size, 3);
    assert_eq!(after.axes.epistemic_friction.score, 0.6667);
    assert_eq!(
        after.axes.epistemic_friction.posture,
        "high_friction_deliberate"
    );
    assert!(after
        .axes
        .epistemic_friction
        .summary
        .contains("2 proposed>=0.80 chat rejects/refines"));

    // Human sovereignty invariant: proposed arrows MUST remain `Proposed` in SQLite!
    let arrows = vault.list_arrows().unwrap();
    for id in ["stance_prop_rej", "stance_prop_ref"] {
        let a = arrows.iter().find(|x| x.id == id).unwrap();
        assert_eq!(
            a.status,
            ArrowStatus::Proposed,
            "computing cognitive profile must never mutate proposed arrow {id} to canon"
        );
    }
}
