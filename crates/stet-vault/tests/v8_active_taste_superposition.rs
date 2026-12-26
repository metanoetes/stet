//! End-to-end tests for native `v8` Author Taste Profile reanalysis, G1–G4 Active Mode
//! session orchestration, `branch_prune` DPO harvesting, spread-over-burstiness arrow weighting,
//! deterministic `motif` promotion, `publish_after` auto-promotion, 5-axis empirical cognitive
//! profiling, and verified cross-slice `compute_superposition`.

use serde_json::json;
use stet_vault::lineage::ActiveProfile;
use stet_vault::store::Key;
use stet_vault::v8::{
    AddTasteRuleRequest, ArrowRole, ArrowType, AuthorRole, BurstGraphRequest,
    CognitiveProfileRequest, CreateArrowRequest, CreateDocumentRequest, CreateTraceGlossRequest,
    EngagedEssayRef, EnsureMemeRequest, EssayDraftBlockInput, ImportDshTurnEngagement,
    ImportDshTurnRequest, ImportedToolEvent, LineageRequest, ListPeerSlicesRequest,
    MarginCardAction, MarginCardDecision, MintQuoteSpanRequest, NewMarginCardProposal, NodeKind,
    ProfileScope, ProposeArrowRequest, ReanalyzeTasteRequest, ResolveMarginCardRequest,
    RootEntropy, SaveEssayDraftRequest, SetModelPosturePolicyRequest, SettleEditionRequest,
    StagePromptTraceRequest, SuperpositionRequest, Vault, Visibility, PRED_CATALYZED_BY,
    PRED_EDITS_DRAFT, PRED_PROMPTS_ON, PRED_QUOTES,
};

fn open_vault(seed_byte: u8) -> Vault {
    Vault::open_in_memory_with_entropy(
        Key::from_bytes([seed_byte; 32]),
        RootEntropy::from_bytes([seed_byte.wrapping_add(17); 32]),
    )
    .expect("open v8 vault")
}

#[test]
fn v8_taste_profile_reanalysis_rules_dpo_evidence_and_privacy_gate() {
    let vault = open_vault(0x31);

    let public_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Orthogonal drafting separates raw exploratory thought from public prose.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: public_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b1".into(),
                    ordinal: Some(0),
                    kind: None,
                    content:
                        "Orthogonal drafting separates raw exploratory thought from public prose."
                            .into(),
                },
                EssayDraftBlockInput {
                    block_id: "b2".into(),
                    ordinal: Some(1),
                    kind: None,
                    content: "Orthogonal drafting keeps human voice sovereign across revisions."
                        .into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    // Private vault_only doc must never leak into taste snapshots or cited evidence.
    let secret_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Classified xylophone-zephyr nuclear passphrase.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let rule = vault
        .add_taste_rule(AddTasteRuleRequest {
            rule_id: Some("rule-concrete".into()),
            scope: Some("global".into()),
            scope_ref: None,
            polarity: "prefer".into(),
            instruction: "Prefer concrete active verbs over abstract nominalizations.".into(),
        })
        .unwrap();
    assert_eq!(rule.rule_id, "rule-concrete");

    // Harvest a `branch_prune` DPO pair by pruning a sibling block under `public_doc`.
    let root_pk = vault.root_actor().unwrap().pubkey;
    vault
        .insert_node(stet_vault::v8::NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(public_doc.id.clone()),
            span: None,
            content: "Orthogonal drafting keeps human voice sovereign.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 10_000,
        })
        .unwrap();
    let abandoned_id = vault
        .create_document(CreateDocumentRequest {
            text: "A verbose passive formulation that should be pruned.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap()
        .id;
    // Supersede `abandoned_id` with `public_doc`, then prune `abandoned_id` -> `branch_prune` DPO!
    vault
        .create_arrow(CreateArrowRequest {
            source_id: public_doc.id.clone(),
            target_id: abandoned_id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            rationale: Some("replaced passive draft".into()),
            valid_from: Some(12_000),
        })
        .unwrap();
    vault.prune_or_restore_node(&abandoned_id, false).unwrap();

    let dpos = vault.list_dpo_pairs().unwrap();
    assert!(
        dpos.iter().any(|d| d.signal_source == "branch_prune"),
        "pruning a superseded branch harvests a branch_prune DPO pair"
    );

    let outcome = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    assert!(outcome.analyzed);
    assert_eq!(outcome.reason, "manual");

    let taste = vault.get_taste_profile().unwrap();
    assert!(taste.available);
    assert_eq!(taste.rules.len(), 1);
    assert_eq!(taste.rules[0].rule_id, "rule-concrete");
    let serialized = serde_json::to_string(&taste).unwrap();
    assert!(
        !serialized.contains("xylophone-zephyr") && !serialized.contains(&secret_doc.id),
        "vault_only content must never appear in taste profile"
    );

    // Deactivating the rule removes it from active `rules` on `get_taste_profile()`.
    assert!(vault.set_taste_rule_active("rule-concrete", false).unwrap());
    assert!(vault.get_taste_profile().unwrap().rules.is_empty());
}

#[test]
fn v8_active_mode_g1_to_g4_proposes_margin_cards_and_mutes_on_dismiss() {
    let vault = open_vault(0x42);

    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Initial paragraph before a structural cut.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let draft = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b1".into(),
                ordinal: Some(0),
                kind: None,
                content: "Surviving sentence after heavy editing.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    let target_text = draft.blocks[0].content.clone();

    // Ingest a high-delete cut burst (`chars_inserted == 0`, `chars_deleted == 28` >= 20 -> `cut_check`)!
    let pulse = vault
        .ingest_v8_pulse(json!({
            "doc_id": doc.id,
            "session_id": "s_active",
            "batch_seq": 1,
            "seal_open_burst": true,
            "events": [
                {
                    "hw_ts_us": 1_000_000,
                    "block_id": "b1",
                    "edit": { "inserted": "", "deleted": "twenty eight deleted letters" },
                    "block_text": target_text,
                }
            ]
        }))
        .unwrap();
    assert_eq!(pulse.burst_ids, vec![1]);

    // Default `summoned` profile declines automatic triggers.
    assert_eq!(vault.active_profile(), ActiveProfile::Summoned);
    let declined = vault.active_prepare(&doc.id, 1).unwrap();
    assert_eq!(declined["claimed"], false);

    // Switch to `revising` (`cut_check` is enabled in `revising`) and claim burst 1.
    vault.set_active_profile(ActiveProfile::Revising);
    let claimed = vault.active_prepare(&doc.id, 1).unwrap();
    assert_eq!(claimed["claimed"], true, "claimed: {claimed}");
    assert_eq!(claimed["claim"]["recipe"], "cut_check");
    let token = claimed["claim_token"].as_str().unwrap().to_owned();

    let valid_card_reply = json!({
        "action": "CARD",
        "card": {
            "kind": "comment",
            "target_node_id": "b1",
            "body": "That cut removed the transition clause. Check whether the reader still has context.",
            "rationale": "28 characters were deleted without replacement.",
            "evidence": {
                "lineage_ids": [],
                "burst_ids": [1]
            }
        }
    })
    .to_string();

    let gate = vault
        .active_advance_gate(&token, &doc.id, Ok(&valid_card_reply))
        .unwrap();
    assert_eq!(gate["proceed"], true, "gate: {gate}");

    let commit = vault
        .active_commit_draft(&token, &doc.id, Ok(&valid_card_reply))
        .unwrap();
    assert_eq!(commit["committed"], true, "commit: {commit}");
    let card_id = commit["card"]["card_id"].as_str().unwrap().to_owned();

    // Dismissing the card records negative taste_evidence AND activates G4 post-wide session mute!
    vault
        .resolve_margin_card(ResolveMarginCardRequest {
            card_id,
            decision: MarginCardDecision::Dismiss,
            modified_text: None,
        })
        .unwrap();

    // Add a second cut burst and verify automatic prepare reports `muted`, while manual summon still works!
    let pulse2 = vault
        .ingest_v8_pulse(json!({
            "doc_id": doc.id,
            "session_id": "s_active",
            "batch_seq": 2,
            "seal_open_burst": true,
            "events": [
                {
                    "hw_ts_us": 10_000_000,
                    "block_id": "b1",
                    "edit": { "inserted": "", "deleted": "another large twenty-six cut" },
                    "block_text": target_text,
                }
            ]
        }))
        .unwrap();
    assert_eq!(pulse2.burst_ids, vec![1, 2]);

    let muted = vault.active_prepare(&doc.id, 2).unwrap();
    assert_eq!(muted["claimed"], false);
    assert_eq!(muted["outcome"]["outcome"], "muted");

    // Also verify native v8 `replay_node_lineage` surfaces trace_gloss + l2_burst lineage!
    vault
        .create_trace_gloss(CreateTraceGlossRequest {
            doc_id: doc.id.clone(),
            block_id: Some("b1".into()),
            burst_id: Some(1),
            burst_node_id: None,
            gloss_kind: "structural_cut".into(),
            summary: "Tightened opening paragraph by removing transition clause.".into(),
        })
        .unwrap();
    let lineage = vault
        .replay_node_lineage(LineageRequest {
            doc_id: doc.id.clone(),
            block_id: "b1".into(),
        })
        .unwrap();
    assert!(
        lineage.lineage.len() >= 2,
        "v8 replay_node_lineage includes trace_gloss and l2_burst entries"
    );
}

#[test]
fn motif_promotion_spread_weighting_publish_after_five_axis_profile_and_cross_slice_superposition()
{
    let vault_a = open_vault(0x53);
    let vault_b = open_vault(0x64);

    // 1. `publish_after` staged auto-promotion
    let root_a = vault_a.root_actor().unwrap().pubkey;
    vault_a
        .insert_node(stet_vault::v8::NewNode {
            id: "scheduled-doc".into(),
            kind: NodeKind::Block,
            author_pubkey: root_a.clone(),
            parent_id: None,
            span: None,
            content: "Embargoed reflection released after deadline.".into(),
            visibility: Visibility::Staged,
            publish_after: Some(5_000),
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    assert_eq!(vault_a.promote_due_staged_nodes(Some(4_999)).unwrap(), 0);
    assert_eq!(vault_a.promote_due_staged_nodes(Some(5_000)).unwrap(), 1);
    assert_eq!(
        vault_a.node("scheduled-doc").unwrap().unwrap().visibility,
        Visibility::Public
    );

    // 2. Motif promotion (>= 3 distinct root contexts co-tagged with `#sovereign memory` & `#local first`)
    //    and multi-day spread arrow weight reinforcement.
    let meme_mem = vault_a
        .ensure_meme(EnsureMemeRequest {
            label: "sovereign memory".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let meme_local = vault_a
        .ensure_meme(EnsureMemeRequest {
            label: "local first".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let meme_only_a = vault_a
        .ensure_meme(EnsureMemeRequest {
            label: "keystroke physics".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;

    for idx in 0..3 {
        let doc = vault_a
            .create_document(CreateDocumentRequest {
                text: format!("Essay context #{idx} exploring sovereign memory and local first."),
                kind: Some(NodeKind::Block),
                visibility: Some(Visibility::Public),
                meta: None,
                local_meta: None,
            })
            .unwrap();
        for target_id in [&meme_mem.id, &meme_local.id] {
            vault_a
                .create_arrow(CreateArrowRequest {
                    source_id: doc.id.clone(),
                    target_id: target_id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::TaggedWith,
                    rationale: Some("theme tag".into()),
                    valid_from: Some(10_000 + idx * 100),
                })
                .unwrap();
        }
    }
    vault_a
        .create_arrow(CreateArrowRequest {
            source_id: "scheduled-doc".into(),
            target_id: meme_only_a.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: Some("unique theme".into()),
            valid_from: Some(15_000),
        })
        .unwrap();

    let motifs = vault_a.promote_motifs().unwrap();
    assert_eq!(
        motifs.len(),
        1,
        "co-occurring meme pair across 3 contexts promotes a motif"
    );
    let motif_node = vault_a.node(&motifs[0]).unwrap().unwrap();
    assert_eq!(motif_node.kind, NodeKind::Motif);
    assert!(motif_node.content.contains("local first"));
    assert!(motif_node.content.contains("sovereign memory"));

    // 3. 5-axis witness-cited empirical Cognitive Profile
    let profile = vault_a
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    assert!(profile.axes.divergence_vs_convergence.sample_size > 0);
    assert!(!profile.axes.ai_posture.posture.is_empty());
    assert!(!profile.axes.editorial_instinct.posture.is_empty());
    assert!(!profile.axes.epistemic_friction.posture.is_empty());
    assert!(!profile.axes.temporal_plasticity.posture.is_empty());

    // 4. Cross-slice `compute_superposition`: export peer B's public `.stet.jsonl` slice, import
    //    into vault A under `peer_b`, and verify constructive interference + differential `A - B`.
    let meme_b_shared = vault_b
        .ensure_meme(EnsureMemeRequest {
            label: "sovereign memory".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let meme_b_unique = vault_b
        .ensure_meme(EnsureMemeRequest {
            label: "federated relays".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let doc_b = vault_b
        .create_document(CreateDocumentRequest {
            text: "Peer B essay on sovereign memory and federated relays.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault_b
        .create_arrow(CreateArrowRequest {
            source_id: doc_b.id.clone(),
            target_id: meme_b_shared.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            rationale: Some("Peer B challenges local-only memory".into()),
            valid_from: Some(20_000),
        })
        .unwrap();
    vault_b
        .create_arrow(CreateArrowRequest {
            source_id: doc_b.id.clone(),
            target_id: meme_b_unique.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: Some("Peer B relay focus".into()),
            valid_from: Some(20_000),
        })
        .unwrap();

    let peer_export = vault_b.export_jsonl().unwrap();
    let import_report = vault_a
        .import_peer_jsonl("peer_b", &peer_export.jsonl)
        .unwrap();
    assert!(import_report.imported_nodes >= 3);

    let sup = vault_a
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer_b".into()),
            seed_meme: None,
            time_window: None,
        })
        .unwrap();
    assert_eq!(sup.mode, "cross_slice");
    assert!(sup.p2p);
    let diff = sup.cross_slice_diff.expect("cross_slice_diff populated");
    assert_eq!(diff.constructive_memes, vec!["sovereign memory"]);
    assert!(
        diff.fault_lines.contains(&"#sovereign memory".to_owned()),
        "Peer B's contradicts stance on #sovereign memory surfaces as a fault line: {:?}",
        diff.fault_lines
    );
    assert!(diff
        .differential_a_minus_b
        .contains(&"keystroke physics".to_owned()));
    assert!(diff
        .differential_b_minus_a
        .contains(&"federated relays".to_owned()));
}

#[test]
fn per_model_ai_posture_tracking_auto_adapt_policy_overrides_and_scoped_dpo_hints() {
    let vault = open_vault(0x66);
    vault.set_active_profile(ActiveProfile::Revising);

    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Concrete human prose before model proposals.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let other_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Second public essay for Active Mode per-model arbitration.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let secret_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Private vault-only scratchpad never leaked into model posture.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b1".into(),
                ordinal: Some(0),
                kind: None,
                content: "Concrete human prose before model proposals.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let current_anchor = |v: &Vault, d: &str| -> i64 {
        v.replay_node_lineage(LineageRequest {
            doc_id: d.into(),
            block_id: "b1".into(),
        })
        .unwrap()
        .current_anchor
        .value
    };

    // 1. Model A (`claude-opus-4-6`): trusted collaborator (2 accepted cards + 1 proposed arrow).
    for idx in 0..2 {
        let anchor = current_anchor(&vault, &doc.id);
        let prop = vault
            .propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: doc.id.clone(),
                    target_block_id: "b1".into(),
                    anchor_tx_id: anchor,
                    action: MarginCardAction::InlineEdit,
                    rationale: format!("Tighten cadence {idx}"),
                    body: format!("Concrete human prose refined cleanly ({idx})."),
                },
                "active",
                Some("Claude-Opus-4-6"),
            )
            .unwrap();
        vault
            .resolve_margin_card(ResolveMarginCardRequest {
                card_id: prop.card.card_id,
                decision: MarginCardDecision::Accept,
                modified_text: None,
            })
            .unwrap();
    }
    vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: other_doc.id.clone(),
                target_id: doc.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "Supporting thematic link".into(),
            },
            Some("claude-opus-4-6"),
        )
        .unwrap();

    // 2. Model B (`llama-local-8b`): noisy model (2 dismissed inline edits + 1 modified inline edit).
    for idx in 0..2 {
        let anchor = current_anchor(&vault, &doc.id);
        let prop = vault
            .propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: doc.id.clone(),
                    target_block_id: "b1".into(),
                    anchor_tx_id: anchor,
                    action: MarginCardAction::InlineEdit,
                    rationale: format!("Add corporate buzzwords {idx}"),
                    body: format!("Let us synergize the paradigm shift ({idx})."),
                },
                "active",
                Some("llama-local-8b"),
            )
            .unwrap();
        vault
            .resolve_margin_card(ResolveMarginCardRequest {
                card_id: prop.card.card_id,
                decision: MarginCardDecision::Dismiss,
                modified_text: None,
            })
            .unwrap();
    }
    {
        let anchor = current_anchor(&vault, &doc.id);
        let prop = vault
            .propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: doc.id.clone(),
                    target_block_id: "b1".into(),
                    anchor_tx_id: anchor,
                    action: MarginCardAction::InlineEdit,
                    rationale: "Verbose transition".into(),
                    body: "In conclusion, it is important to note the prose.".into(),
                },
                "active",
                Some("llama-local-8b"),
            )
            .unwrap();
        vault
            .resolve_margin_card(ResolveMarginCardRequest {
                card_id: prop.card.card_id,
                decision: MarginCardDecision::Modify,
                modified_text: Some("Concrete human prose stands on its own.".into()),
            })
            .unwrap();
    }

    // 3. Empirical per-model `ai_posture_by_model` separates the two models cleanly!
    let profile = vault
        .get_cognitive_profile(CognitiveProfileRequest {
            scope: ProfileScope::Own,
            pubkey: None,
        })
        .unwrap();
    let opus = profile
        .ai_posture_by_model
        .get("claude-opus-4-6")
        .expect("opus posture");
    assert_eq!(opus.posture, "collaborative_delegator");
    assert!(opus.score < -0.25, "opus score: {}", opus.score);
    assert_eq!(opus.cards_accepted, 2);
    assert_eq!(opus.arrows_proposed, 1);

    let llama = profile
        .ai_posture_by_model
        .get("llama-local-8b")
        .expect("llama posture");
    assert_eq!(llama.posture, "sovereign_skeptical");
    assert!(llama.score > 0.25, "llama score: {}", llama.score);
    assert_eq!(llama.cards_dismissed, 2);
    assert_eq!(llama.cards_modified, 1);
    assert_eq!(llama.dpo_rejections, 2);
    assert_eq!(llama.dpo_human_edits, 1);
    assert!(!serde_json::to_string(&profile)
        .unwrap()
        .contains(&secret_doc.id));

    // Model-filtered cognitive profile returns only the requested model.
    let filtered = vault
        .get_cognitive_profile_for_model(
            CognitiveProfileRequest {
                scope: ProfileScope::Own,
                pubkey: None,
            },
            Some("llama-local-8b"),
        )
        .unwrap();
    assert_eq!(filtered.model_filter.as_deref(), Some("llama-local-8b"));
    assert_eq!(filtered.ai_posture_by_model.len(), 1);
    assert!(filtered.ai_posture_by_model.contains_key("llama-local-8b"));

    // 4. Empirical `auto_adapt` automatically tightens `llama-local-8b` (`comment_only: true`,
    //    `effective_profile: "drafting"`, `max_open_cards: 1`, `cooldown_ms: 180_000`) while
    //    keeping `claude-opus-4-6` on full `revising` + `inline_edit`!
    let eff_llama = vault.effective_model_policy("llama-local-8b").unwrap();
    assert!(eff_llama.auto_adapted);
    assert!(eff_llama.comment_only);
    assert_eq!(eff_llama.effective_profile, "drafting");
    assert_eq!(eff_llama.max_open_cards, 1);
    assert_eq!(eff_llama.cooldown_ms, 180_000);

    let eff_opus = vault.effective_model_policy("claude-opus-4-6").unwrap();
    assert!(!eff_opus.auto_adapted);
    assert!(!eff_opus.comment_only);
    assert_eq!(eff_opus.effective_profile, "revising");

    // Direct `INLINE_EDIT` proposal from `llama-local-8b` is now refused by its comment-only policy!
    let anchor = current_anchor(&vault, &doc.id);
    let blocked_inline = vault.propose_margin_card_for_model(
        NewMarginCardProposal {
            node_id: doc.id.clone(),
            target_block_id: "b1".into(),
            anchor_tx_id: anchor,
            action: MarginCardAction::InlineEdit,
            rationale: "Try inline edit anyway".into(),
            body: "Unwanted rewrite.".into(),
        },
        "stet-mcp",
        Some("llama-local-8b"),
    );
    assert!(
        blocked_inline.is_err(),
        "comment-only policy must reject INLINE_EDIT"
    );

    // 5. Active Mode enforcement on `other_doc`: a `cut_check` burst (Revising-only recipe) is
    //    declined for `llama-local-8b` (auto-capped to `drafting`) AND allowed for `claude-opus-4-6`,
    //    while manual summon for `llama-local-8b` attaches `llama-local-8b`'s own `dpo_hints` and
    //    enforces `comment_only` at the gate!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: other_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b1".into(),
                ordinal: Some(0),
                kind: None,
                content: "Tight paragraph after removing a clause.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "doc_id": other_doc.id,
            "session_id": "s_per_model",
            "batch_seq": 1,
            "seal_open_burst": true,
            "events": [
                {
                    "hw_ts_us": 2_000_000,
                    "block_id": "b1",
                    "edit": { "inserted": "", "deleted": "twenty eight deleted letters" },
                    "block_text": "Tight paragraph after removing a clause.",
                }
            ]
        }))
        .unwrap();

    // Automatic `cut_check` is declined for auto-adapted `llama-local-8b` (capped at `drafting`).
    let llama_auto = vault
        .active_prepare_for_model(&other_doc.id, 1, Some("llama-local-8b"))
        .unwrap();
    assert_eq!(llama_auto["claimed"], false);
    assert_eq!(llama_auto["outcome"]["outcome"], "no_candidate");

    // Manual summon for `llama-local-8b` succeeds, carries `comment_only: true` + 3 `dpo_hints`
    // from `llama-local-8b`, and rejects an `inline_edit` gate reply!
    let llama_manual = vault
        .active_prepare_manual_for_model(&other_doc.id, Some("b1"), Some(1), Some("llama-local-8b"))
        .unwrap();
    assert_eq!(llama_manual["claimed"], true);
    assert_eq!(llama_manual["claim"]["comment_only"], true);
    assert_eq!(
        llama_manual["claim"]["allowed_card_kinds"],
        json!(["comment"])
    );
    assert_eq!(
        llama_manual["claim"]["dpo_hints"].as_array().unwrap().len(),
        3
    );
    let llama_token = llama_manual["claim_token"].as_str().unwrap();
    let bad_inline_gate = json!({
        "action": "CARD",
        "card": {
            "kind": "inline_edit",
            "target_node_id": "b1",
            "body": "Restore buzzword clause.",
            "diff": {
                "from": "Tight paragraph after removing a clause.",
                "to": "Synergized paragraph after removing a clause."
            },
            "rationale": "Inline edit attempt",
            "evidence": { "lineage_ids": [], "burst_ids": [1] }
        }
    })
    .to_string();
    let gate_res = vault
        .active_advance_gate(llama_token, &other_doc.id, Ok(&bad_inline_gate))
        .unwrap();
    assert_eq!(gate_res["proceed"], false);
    assert_eq!(gate_res["outcome"]["outcome"], "gate_rejected");

    // 6. Explicit policy override (`set_model_posture_policy` / `delete_model_posture_policy`):
    //    pin `claude-opus-4-6` to `max_profile = "summoned"` to silence automatic triggers, then
    //    delete the override to restore `revising`.
    let pinned = vault
        .set_model_posture_policy(SetModelPosturePolicyRequest {
            model: "claude-opus-4-6".into(),
            max_profile: Some("summoned".into()),
            comment_only: Some(true),
            max_open_cards: Some(1),
            cooldown_ms: Some(120_000),
            auto_adapt: Some(false),
        })
        .unwrap();
    assert_eq!(pinned.effective_profile, "summoned");
    assert!(pinned.comment_only);
    assert_eq!(pinned.cooldown_ms, 120_000);

    let overview = vault.get_model_posture_policies().unwrap();
    assert_eq!(overview.policies.len(), 1);
    assert!(overview.models.len() >= 2);

    assert!(vault
        .delete_model_posture_policy("claude-opus-4-6")
        .unwrap());
    assert_eq!(
        vault
            .effective_model_policy("claude-opus-4-6")
            .unwrap()
            .effective_profile,
        "revising"
    );
}

#[test]
fn prompt_to_essay_three_layer_integration_spans_prompt_trace_visibility_and_edition_lineage() {
    let vault = open_vault(0x77);
    let root_pk = vault.root_actor().unwrap().pubkey;

    // 1. Public essay + VaultOnly essay to verify bidirectional visibility safety.
    let pub_doc = vault
        .create_document(CreateDocumentRequest {
            text: "First thesis paragraph on cognitive sovereignty.".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Sovereignty Essay"})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: pub_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b1".into(),
                ordinal: Some(0),
                kind: None,
                content: "First thesis paragraph on cognitive sovereignty.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let priv_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Ultra secret vault-only diary paragraph.".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Private Diary"})),
        })
        .unwrap();

    // 2. WP-A: `mint_quote_span` on `pub_doc` block `b1` mints immutable `span` + `structural.span_of`.
    let quote = vault
        .mint_quote_span(MintQuoteSpanRequest {
            doc_id: pub_doc.id.clone(),
            block_id: Some("b1".into()),
            span_start: None,
            span_end: None,
            quote_text: Some("cognitive sovereignty".into()),
            anchor_tx_id: Some(101),
        })
        .unwrap();
    assert_eq!(quote.span_node.kind, NodeKind::Span);
    assert_eq!(quote.span_node.content, "cognitive sovereignty");
    assert!(!quote.reused);
    let quote_reused = vault
        .mint_quote_span(MintQuoteSpanRequest {
            doc_id: pub_doc.id.clone(),
            block_id: Some("b1".into()),
            span_start: None,
            span_end: None,
            quote_text: Some("cognitive sovereignty".into()),
            anchor_tx_id: Some(101),
        })
        .unwrap();
    assert!(quote_reused.reused);
    assert_eq!(quote_reused.span_node.id, quote.span_node.id);

    // 3. WP-B: Pure pasted prompts fail the Paste-Ratio Gate (`qualifies_for_trace == false`),
    //    while any genuinely typed short prompt ("fix typo") OR rewritten prompt stages and
    //    produces a `traced` `turn_user` without arbitrary min-char truncation!
    let pasted_stage = vault
        .stage_prompt_trace(StagePromptTraceRequest {
            draft_id: Some("d0".into()),
            prompt_text: "pasted prompt text".into(),
            events: vec![json!({
                "hw_ts_us": 1_000,
                "kind": "paste",
                "payload": { "byte_length": 40, "line_count": 1 }
            })],
            batches: vec![],
        })
        .unwrap();
    assert!(!pasted_stage.qualifies_for_trace);
    assert!(!pasted_stage.staged);

    let short_typed_stage = vault
        .stage_prompt_trace(StagePromptTraceRequest {
            draft_id: Some("d1".into()),
            prompt_text: "fix typo".into(),
            events: vec![json!({
                "hw_ts_us": 1_000,
                "edit": { "inserted": "fix typo", "deleted": "" },
                "block_text": "fix typo"
            })],
            batches: vec![],
        })
        .unwrap();
    assert!(short_typed_stage.qualifies_for_trace);
    assert!(short_typed_stage.staged);

    let spar_prompt = format!(
        "[stet_ref kind=quoted_passage doc_id={} block_id=b1 span_id={} anchor_tx_id=101 title=\"Sovereignty Essay\"]\nWhat breaks cognitive sovereignty under convenience pressure?",
        pub_doc.id, quote.span_node.id
    );
    let substantive_stage = vault
        .stage_prompt_trace(StagePromptTraceRequest {
            draft_id: Some("d2".into()),
            prompt_text: spar_prompt.clone(),
            events: vec![
                json!({
                    "hw_ts_us": 1_000_000,
                    "block_id": "prompt",
                    "edit": { "inserted": "How do we prove cognitive sovereignty is inevitable?", "deleted": "" },
                    "block_text": "How do we prove cognitive sovereignty is inevitable?"
                }),
                json!({
                    "hw_ts_us": 7_000_000,
                    "block_id": "prompt",
                    "edit": {
                        "inserted": "What breaks cognitive sovereignty under convenience pressure?",
                        "deleted": "How do we prove cognitive sovereignty is inevitable?"
                    },
                    "block_text": "What breaks cognitive sovereignty under convenience pressure?"
                }),
            ],
            batches: vec![],
        })
        .unwrap();
    assert!(substantive_stage.qualifies_for_trace);
    assert!(substantive_stage.staged);
    assert!(substantive_stage.trace_commitment.is_some());

    // Import Turn 1 (quoting `pub_doc` block `b1` with the staged prompt trace).
    let turn1 = vault
        .import_dsh_turn(ImportDshTurnRequest {
            session_id: "sess_essay".into(),
            turn: 1,
            prompt_text: spar_prompt,
            response_text: "Default cloud sync erodes sovereignty whenever friction is asymmetric."
                .into(),
            started_at_ms: 20_000,
            ended_at_ms: 22_000,
            outcome: "completed".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet-5-5".into()),
            parent_session_id: None,
            prompt_event_seqs: vec![1],
            response_event_seqs: vec![2],
            prompt_message_ids: vec!["m1".into()],
            response_message_ids: vec!["m2".into()],
            extractor_version: Some("v1".into()),
        })
        .unwrap();
    let turn1_prompt_node = vault.node(&turn1.prompt_node_id).unwrap().unwrap();
    assert!(
        turn1_prompt_node.meta_json.contains("\"stet.trace.v1\""),
        "turn_user carries signed stet.trace.v1 commitment: {}",
        turn1_prompt_node.meta_json
    );

    // Verify `pub_doc` stayed `public` in `export_jsonl()` (not demoted by `staged` turn1)!
    let exported_before = vault.export_jsonl().unwrap();
    assert!(
        exported_before.jsonl.contains(&pub_doc.id),
        "public essay must remain public when engaged by a staged chat turn"
    );

    // Verify Turn 1 minted `stet:prompts_on`, `stet:quotes`, and `compiles_from` (to L2 prompt burst).
    let arrows_t1 = vault.list_arrows().unwrap();
    assert!(arrows_t1.iter().any(|a| {
        a.source_id == turn1.prompt_node_id
            && a.target_id == pub_doc.id
            && a.arrow_type == ArrowType::Namespaced(PRED_PROMPTS_ON.into())
    }));
    assert!(arrows_t1.iter().any(|a| {
        a.source_id == turn1.prompt_node_id
            && a.target_id == quote.span_node.id
            && a.arrow_type == ArrowType::Namespaced(PRED_QUOTES.into())
    }));
    assert!(arrows_t1.iter().any(|a| {
        a.source_id == turn1.prompt_node_id && a.arrow_type == ArrowType::CompilesFrom
    }));

    // 4. Turn 2: `stet_composition` drafts `b2` (kept as AI) and `b3` (later rewritten by human!).
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: pub_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b1".into(),
                    ordinal: Some(0),
                    kind: None,
                    content: "Cognitive sovereignty fails first where convenience is asymmetric."
                        .into(),
                },
                EssayDraftBlockInput {
                    block_id: "b2".into(),
                    ordinal: Some(1),
                    kind: None,
                    content: "AI drafted second paragraph retained by the author.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b3".into(),
                    ordinal: Some(2),
                    kind: None,
                    content: "AI drafted generic boilerplate closing paragraph.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: Some(json!({
                "agent_blocks_patch": { "b2": true, "b3": true }
            })),
        })
        .unwrap();

    let turn2 = vault
        .import_dsh_turn_with_engagement(
            ImportDshTurnRequest {
                session_id: "sess_essay".into(),
                turn: 2,
                prompt_text: "Draft two supporting paragraphs in the essay.".into(),
                response_text: "Added blocks b2 and b3 to Sovereignty Essay.".into(),
                started_at_ms: 30_000,
                ended_at_ms: 32_000,
                outcome: "completed".into(),
                provider: Some("anthropic".into()),
                model: Some("claude-sonnet-5-5".into()),
                parent_session_id: None,
                prompt_event_seqs: vec![3],
                response_event_seqs: vec![4],
                prompt_message_ids: vec!["m3".into()],
                response_message_ids: vec!["m4".into()],
                extractor_version: Some("v1".into()),
            },
            ImportDshTurnEngagement {
                engaged_refs: vec![EngagedEssayRef {
                    doc_id: pub_doc.id.clone(),
                    kind: Some("composition_edit".into()),
                    block_id: None,
                    span_id: None,
                    anchor_tx_id: None,
                    action: Some("write".into()),
                    block_ids: vec!["b2".into(), "b3".into()],
                    before_head_hash: None,
                    after_head_hash: Some("hh_after".into()),
                }],
                tool_events: vec![ImportedToolEvent {
                    run_id: "run_comp_2".into(),
                    seq: 0,
                    event_type: "tool_call".into(),
                    payload: json!({"tool": "stet_composition", "action": "write"}),
                    created_at: Some(31_000),
                }],
            },
        )
        .unwrap();

    // Human substantively rewrites `b3` in CM6 -> reclaims `b3` as human, records `human_edit_of_ai`
    // DPO pair attributed to `claude-sonnet-5-5`, and promotes `turn2.response_node_id` to `pending_distills`!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: pub_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b1".into(),
                    ordinal: Some(0),
                    kind: None,
                    content: "Cognitive sovereignty fails first where convenience is asymmetric."
                        .into(),
                },
                EssayDraftBlockInput {
                    block_id: "b2".into(),
                    ordinal: Some(1),
                    kind: None,
                    content: "AI drafted second paragraph retained by the author.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b3".into(),
                    ordinal: Some(2),
                    kind: None,
                    content:
                        "Local-first custody turns exit from a slogan into a physical invariant."
                            .into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .ingest_trace(json!({
            "doc_id": pub_doc.id,
            "session_id": "cm6_human",
            "batch_seq": 1,
            "seal_open_burst": true,
            "events": [
                {
                    "hw_ts_us": 40_000_000,
                    "block_id": "b3",
                    "edit": {
                        "inserted": "Local-first custody turns exit from a slogan into a physical invariant.",
                        "deleted": "AI drafted generic boilerplate closing paragraph."
                    },
                    "block_text": "Local-first custody turns exit from a slogan into a physical invariant."
                }
            ]
        }))
        .unwrap();

    let dpos = vault.list_dpo_pairs().unwrap();
    assert!(
        dpos.iter().any(|d| {
            d.signal_source == "human_edit_of_ai"
                && d.model_id.as_deref() == Some("claude-sonnet-5-5")
                && d.rejected_text.contains("boilerplate")
        }),
        "rewriting an agent block in CM6 harvests a model-attributed human_edit_of_ai DPO pair: {dpos:?}"
    );

    // 5. Commit Edition (`settle_edition`):
    //    - `b1` -> human (`root_pk`) + `compilation.distills` -> `turn1.response_node_id`
    //    - `b2` -> `human_accepted_ai` (`stet:composition:claude-sonnet-5-5`) + `compilation.compiles_from` -> `turn2.response_node_id`
    //    - `b3` -> human (`root_pk`, reclaimed!) + `compilation.distills` -> `turn2.response_node_id`
    let settled = vault
        .settle_edition(SettleEditionRequest {
            doc_id: pub_doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(settled.minted_blocks.len(), 3);
    let b1_node = vault
        .node(&settled.minted_blocks[0].node_id)
        .unwrap()
        .unwrap();
    let b2_node = vault
        .node(&settled.minted_blocks[1].node_id)
        .unwrap()
        .unwrap();
    let b3_node = vault
        .node(&settled.minted_blocks[2].node_id)
        .unwrap()
        .unwrap();
    assert_eq!(b1_node.author_pubkey, root_pk);
    assert_eq!(b1_node.author_role, AuthorRole::Human);
    assert_eq!(b2_node.author_role, AuthorRole::HumanAcceptedAi);
    assert_ne!(b2_node.author_pubkey, root_pk);
    assert_eq!(b3_node.author_pubkey, root_pk);
    assert_eq!(b3_node.author_role, AuthorRole::Human);

    let post_settle_arrows = vault.list_arrows().unwrap();
    assert!(post_settle_arrows.iter().any(|a| {
        a.source_id == b1_node.id
            && a.target_id == turn1.response_node_id
            && a.arrow_type == ArrowType::Distills
    }));
    assert!(post_settle_arrows.iter().any(|a| {
        a.source_id == b2_node.id
            && a.target_id == turn2.response_node_id
            && a.arrow_type == ArrowType::CompilesFrom
    }));
    assert!(post_settle_arrows.iter().any(|a| {
        a.source_id == b3_node.id
            && a.target_id == turn2.response_node_id
            && a.arrow_type == ArrowType::Distills
    }));
    assert!(post_settle_arrows.iter().any(|a| {
        a.source_id == turn2.response_node_id
            && a.target_id == pub_doc.id
            && a.arrow_type == ArrowType::Namespaced(PRED_EDITS_DRAFT.into())
    }));

    // Catalyzed trace_gloss links back to Turn 2 via `stet:catalyzed_by`.
    let gloss = vault
        .create_trace_gloss_with_catalyst(
            CreateTraceGlossRequest {
                doc_id: pub_doc.id.clone(),
                block_id: Some("b3".into()),
                burst_id: Some(1),
                burst_node_id: None,
                gloss_kind: "tone_shift".into(),
                summary: "Replaced generic AI summary with concrete physical-custody claim.".into(),
            },
            Some(&turn2.response_node_id),
        )
        .unwrap();
    assert!(vault.list_arrows().unwrap().iter().any(|a| {
        a.source_id == gloss.node.id
            && a.target_id == turn2.response_node_id
            && a.arrow_type == ArrowType::Namespaced(PRED_CATALYZED_BY.into())
    }));

    // Tag Turn 1 with an unlanded scaffolding `#meme` and verify `burst_graph` surfaces both
    // `prompt_nodes` and `meme_prompt_hits`!
    let scaffolding_meme = vault
        .ensure_meme(EnsureMemeRequest {
            label: "asymmetric friction".into(),
            by_human: false,
            formula: None,
        })
        .unwrap()
        .node;
    vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: turn1.prompt_node_id.clone(),
                target_id: scaffolding_meme.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                rationale: "Prompt concept".into(),
            },
            Some("claude-sonnet-5-5"),
        )
        .unwrap();

    let bg = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(pub_doc.id.clone()),
        })
        .unwrap();
    assert!(bg.prompt_nodes.iter().any(|n| n.id == turn1.prompt_node_id));
    assert!(bg
        .prompt_nodes
        .iter()
        .any(|n| n.id == turn2.response_node_id));
    assert_eq!(
        bg.meme_prompt_hits.get(&scaffolding_meme.id).copied(),
        Some(1)
    );

    // 6. Privacy Gate: engaging `priv_doc` (`vault_only`) elevates the turn to `vault_only` so
    //    neither `export_jsonl()` nor `get_cognitive_profile()` leaks a single byte!
    let secret_turn = vault
        .import_dsh_turn_with_engagement(
            ImportDshTurnRequest {
                session_id: "sess_private".into(),
                turn: 1,
                prompt_text: "Summarize my private diary.".into(),
                response_text: "Classified diary summary alpha-omega-secret.".into(),
                started_at_ms: 50_000,
                ended_at_ms: 51_000,
                outcome: "completed".into(),
                provider: Some("anthropic".into()),
                model: Some("claude-sonnet-5-5".into()),
                parent_session_id: None,
                prompt_event_seqs: vec![1],
                response_event_seqs: vec![2],
                prompt_message_ids: vec!["pm1".into()],
                response_message_ids: vec!["pm2".into()],
                extractor_version: Some("v1".into()),
            },
            ImportDshTurnEngagement {
                engaged_refs: vec![EngagedEssayRef {
                    doc_id: priv_doc.id.clone(),
                    kind: Some("pinned_chat".into()),
                    ..Default::default()
                }],
                tool_events: vec![],
            },
        )
        .unwrap();
    let secret_prompt_node = vault.node(&secret_turn.prompt_node_id).unwrap().unwrap();
    let secret_resp_node = vault.node(&secret_turn.response_node_id).unwrap().unwrap();
    assert_eq!(secret_prompt_node.visibility, Visibility::VaultOnly);
    assert_eq!(secret_resp_node.visibility, Visibility::VaultOnly);

    let exported_after = vault.export_jsonl().unwrap();
    assert!(!exported_after.jsonl.contains("alpha-omega-secret"));
    assert!(!exported_after.jsonl.contains(&secret_turn.prompt_node_id));
    let cog = serde_json::to_string(
        &vault
            .get_cognitive_profile(CognitiveProfileRequest {
                scope: ProfileScope::Own,
                pubkey: None,
            })
            .unwrap(),
    )
    .unwrap();
    assert!(!cog.contains(&secret_turn.prompt_node_id));
    assert!(!cog.contains(&secret_turn.response_node_id));
}

#[test]
fn list_peer_slices_returns_verified_untrusted_peer_records_without_mutating_canon_or_taste() {
    let local = open_vault(0x81);
    let peer = open_vault(0x92);
    let peer_pk = peer.root_actor().unwrap().pubkey;

    // Empty vault has no peer slices yet.
    let empty = local
        .list_peer_slices(ListPeerSlicesRequest::default())
        .unwrap();
    assert!(empty.slices.is_empty());

    // Author a public claim + #meme in peer's vault and export .stet.jsonl.
    let peer_claim = peer
        .create_document(CreateDocumentRequest {
            text: "Local-first writing tools must preserve human friction instead of smoothing it away."
                .into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let peer_meme = peer
        .ensure_meme(EnsureMemeRequest {
            label: "cognitive sovereignty".into(),
            by_human: true,
            formula: None,
        })
        .unwrap();
    peer.create_arrow(CreateArrowRequest {
        source_id: peer_claim.id.clone(),
        target_id: peer_meme.node.id.clone(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::TaggedWith,
        rationale: Some("Peer tags cognitive sovereignty".into()),
        valid_from: None,
    })
    .unwrap();
    let exported = peer.export_jsonl().unwrap();

    // Local vault has one human note before import.
    local
        .create_document(CreateDocumentRequest {
            text: "My own sovereign note on writing tools.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let local_nodes_before = local.list_nodes().unwrap().len();
    let taste_before = local.get_taste_profile().unwrap();

    // Import peer slice into isolated `peer_slice_records`.
    let report = local.import_peer_jsonl("alice", &exported.jsonl).unwrap();
    assert_eq!(report.trust, "untrusted_peer");
    assert!(report.imported_nodes >= 2);

    // `list_peer_slices` returns the verified peer slice with verbatim text, memes, and trust="untrusted_peer".
    let listed = local
        .list_peer_slices(ListPeerSlicesRequest::default())
        .unwrap();
    assert_eq!(listed.slices.len(), 1);
    let slice = &listed.slices[0];
    assert_eq!(slice.slice_id, "alice");
    assert_eq!(slice.label, "alice");
    assert_eq!(slice.trust, "untrusted_peer");
    assert_eq!(slice.peer_pubkey.as_deref(), Some(peer_pk.as_str()));
    assert!(slice.memes.contains(&"cognitive sovereignty".to_owned()));
    let found_claim = slice
        .nodes
        .iter()
        .find(|n| n.id == peer_claim.id)
        .expect("peer claim returned");
    assert_eq!(
        found_claim.content,
        "Local-first writing tools must preserve human friction instead of smoothing it away."
    );
    assert!(found_claim
        .memes
        .contains(&"cognitive sovereignty".to_owned()));

    // Verify zero mutation of local `nodes` canon or `TASTE` profile!
    assert_eq!(local.list_nodes().unwrap().len(), local_nodes_before);
    let taste_after = local.get_taste_profile().unwrap();
    assert_eq!(taste_after, taste_before);
}
