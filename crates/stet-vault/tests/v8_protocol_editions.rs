//! Integration gate for `stet-core/v1` + `stet-trace/v1` protocol primitives:
//! 1. NIP-06 (`m/44'/1237'/0'/0/0`) root derivation + automatic root-signed `Delegation`.
//! 2. RFC 8785 (JCS) content-addressed IDs + mutable `local_meta_json` preserving BIP-340 signatures.
//! 3. Non-destructive Essay Palette `save_essay_draft` -> `ingest_v8_pulse` -> `settle_edition`
//!    (Edition 1 & Edition 2 block reuse, `stet.trace.v1`, and `associative.supersedes` retirement).
//! 4. `propose_margin_card` -> `resolve_margin_card` (`accept`, `modify`, `dismiss` + `dpo_pairs`).
//! 5. `set_visibility(Public)` -> `export_jsonl` -> `import_jsonl` round-trip verification &
//!    strict `vault_only`/`staged` leak prevention.
//! 6. `import_dsh_turn` idempotency + causal `replies_to` chain + arrow attestation/voting.

use serde_json::{json, Value};
use stet_vault::store::Key;
use stet_vault::v8::retrieval::{SearchFieldRequest, WalkArrowsRequest};
use stet_vault::v8::signing::{
    canonicalize_jcs, domain_content_id_hex, verify_arrow_signature, verify_attestation_signature,
    verify_delegation_signature, verify_node_signature, DOMAIN_NODE_V1,
};
use stet_vault::v8::{
    identity, ArrowRole, ArrowStatus, ArrowType, AttestArrowRequest, AttestationStanding,
    AuthorRole, CreateArrowRequest, CreateDocumentRequest, EssayDraftBlockInput, FrictionRequest,
    ImportDshTurnRequest, ImportJsonlRequest, LineageRequest, MarginCardAction, MarginCardDecision,
    NewMarginCardProposal, NodeKind, ProjectionKind, ProposeArrowRequest, ResolveMarginCardRequest,
    RootEntropy, SaveEssayDraftRequest, SettleEditionRequest, Vault, Visibility,
};

const KEY: [u8; 32] = [0x73; 32];
const ENTROPY: [u8; 32] = [0x19; 32];

fn open_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

#[test]
fn nip06_root_derivation_and_automatic_signed_delegation() {
    // 12-word official NIP-06 test vector
    let phrase12 = "leader monkey parrot ring guide accident before fence cannon height naive bean";
    let seed12 = identity::parse_phrase(phrase12).unwrap().to_seed("");
    let sk12 = identity::root_secret_key(&seed12).unwrap();
    assert_eq!(
        identity::xonly_hex(&sk12),
        "17162c921dc4d2518f9a101db33695df1afb56ab82f5ff3e5da6eec3ca5cd917"
    );

    // 24-word official NIP-06 test vector
    let phrase24 = "what bleak badge arrange retreat wolf trade produce cricket blur garlic valid proud rude strong choose busy staff weather area salt hollow arm fade";
    let seed24 = identity::parse_phrase(phrase24).unwrap().to_seed("");
    let sk24 = identity::root_secret_key(&seed24).unwrap();
    assert_eq!(
        identity::xonly_hex(&sk24),
        "d41b22899549e1f3d335a31002cfd382174006e166d3e658e3a5eecdb6463573"
    );

    let vault = open_vault();
    let root = vault.root_actor().unwrap();
    assert!(vault.list_delegations().unwrap().is_empty());

    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-scaffolder")
        .unwrap();
    let delegations = vault.list_delegations().unwrap();
    assert_eq!(delegations.len(), 1);
    let delegation = &delegations[0];
    assert_eq!(delegation.operator_pubkey, root.pubkey);
    assert_eq!(delegation.child_pubkey, bot.pubkey);
    assert_eq!(delegation.author_role, AuthorRole::Bot);
    assert_eq!(delegation.label, "stet-scaffolder");
    assert_eq!(delegation.id.len(), 64);
    assert_eq!(delegation.author_sig.len(), 128);
    assert!(verify_delegation_signature(delegation));

    // Idempotent call does not duplicate the delegation row.
    let bot_again = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-scaffolder")
        .unwrap();
    assert_eq!(bot_again.pubkey, bot.pubkey);
    assert_eq!(vault.list_delegations().unwrap().len(), 1);
}

#[test]
fn jcs_content_addressed_ids_and_local_meta_preserve_signatures_and_prune_gate() {
    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Essays on protocol longevity".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({
                "essay": true,
                "title": "Protocol Longevity",
                "pinned": true,
                "palette_order": 1
            })),
        })
        .unwrap();

    // Verify 64-hex JCS content-addressed ID matches domain_content_id("stet.node.v1", unsigned)
    assert_eq!(doc.id.len(), 64);
    let unsigned = json!({
        "v": 1,
        "record": "node",
        "kind": "block",
        "author_pubkey": doc.author_pubkey,
        "author_role": "human",
        "parent_id": null,
        "span": null,
        "content": "Essays on protocol longevity",
        "meta": {"head_hash": "", "heads": []},
        "created_at": doc.created_at,
    });
    assert_eq!(doc.id, domain_content_id_hex(DOMAIN_NODE_V1, &unsigned));
    assert!(verify_node_signature(&doc));

    let local_before: Value = serde_json::from_str(&doc.local_meta_json).unwrap();
    assert_eq!(local_before["title"], "Protocol Longevity");
    assert_eq!(local_before["pinned"], true);

    // Patching local_meta_json (renaming title, unpinning, linking file) must NEVER break author_sig!
    let updated = vault
        .update_local_meta(
            &doc.id,
            json!({
                "title": "Protocol Longevity (v2)",
                "pinned": false,
                "linked_path": "/essays/longevity.md",
                "palette_order": null
            }),
        )
        .unwrap();
    assert_eq!(updated.id, doc.id);
    assert_eq!(updated.author_sig, doc.author_sig);
    assert!(verify_node_signature(&updated));
    let local_after: Value = serde_json::from_str(&updated.local_meta_json).unwrap();
    assert_eq!(local_after["title"], "Protocol Longevity (v2)");
    assert_eq!(local_after["pinned"], false);
    assert_eq!(local_after["essay"], true);
    assert!(local_after.get("palette_order").is_none());

    // Readable before pruning via local_meta_json
    let found = vault
        .search_field(SearchFieldRequest {
            query: "longevity".into(),
            kinds: None,
            as_of: None,
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(found.items.len(), 1);

    // Pruning via local_meta_json hides from agent retrieval while remaining in list_nodes()
    let pruned = vault
        .update_local_meta(&doc.id, json!({ "ui_state": "pruned" }))
        .unwrap();
    assert!(verify_node_signature(&pruned));
    let after_prune = vault
        .search_field(SearchFieldRequest {
            query: "longevity".into(),
            kinds: None,
            as_of: None,
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(after_prune.abstained);
    assert_eq!(vault.list_nodes().unwrap().len(), 1);
}

#[test]
fn essay_editions_reuse_unchanged_blocks_attach_trace_and_supersede_edited_blocks() {
    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Living Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Living Essay"})),
        })
        .unwrap();

    // Empty settle_edition fails with InvalidInput (`invalid_params` on RPC)
    assert!(vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .is_err());

    // Save two draft blocks (heading + two paragraphs, then trim to two blocks to test deletion)
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_intro".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First paragraph remains invariant across editions.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_body".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph initial draft before revision.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_temp".into(),
                    ordinal: Some(2),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Temporary third paragraph.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: Some("AQIDBA==".into()),
            local_meta: Some(json!({"word_count": 18})),
        })
        .unwrap();
    assert_eq!(vault.list_live_projections().unwrap().len(), 3);

    // Re-save omitting `b_temp` -> `b_temp` is removed, keeping `b_intro` (0) and `b_body` (1)
    let draft1 = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_intro".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First paragraph remains invariant across editions.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_body".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph initial draft before revision.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    assert_eq!(draft1.blocks.len(), 2);
    assert_eq!(draft1.blocks[0].block_id, "b_intro");
    assert_eq!(draft1.blocks[0].ordinal, 0);
    assert_eq!(draft1.blocks[1].block_id, "b_body");
    assert_eq!(draft1.blocks[1].ordinal, 1);

    // Ingest keystroke + revision + small paste pulse batch
    let pulse_out = vault
        .ingest_v8_pulse(json!({
            "batch": {
                "schema": "stet.pulse.batch.v1",
                "session_id": "sess_essay_1",
                "doc_id": doc.id,
                "batch_seq": 1,
                "events": [
                    {
                        "seq": 1,
                        "node_id": "b_body",
                        "hw_ts_us": 1_000_000,
                        "kind": "keydown",
                        "payload": {"key": "S", "code": "KeyS", "typing_key": true}
                    },
                    {
                        "seq": 2,
                        "node_id": "b_body",
                        "hw_ts_us": 1_090_000,
                        "kind": "keyup",
                        "payload": {"key": "S", "code": "KeyS", "typing_key": true}
                    },
                    {
                        "seq": 3,
                        "node_id": "b_body",
                        "hw_ts_us": 1_210_000,
                        "kind": "keydown",
                        "payload": {"key": "Backspace", "code": "Backspace", "typing_key": false}
                    },
                    {
                        "seq": 4,
                        "node_id": "b_body",
                        "hw_ts_us": 1_350_000,
                        "kind": "keydown",
                        "payload": {"key": "e", "code": "KeyE", "typing_key": true}
                    },
                    {
                        "seq": 5,
                        "node_id": "b_body",
                        "hw_ts_us": 1_430_000,
                        "kind": "keyup",
                        "payload": {"key": "e", "code": "KeyE", "typing_key": true}
                    },
                    {
                        "seq": 6,
                        "node_id": "b_body",
                        "hw_ts_us": 8_500_000,
                        "kind": "paste",
                        "payload": {"byte_length": 4, "line_count": 1}
                    }
                ]
            }
        }))
        .unwrap();
    assert_eq!(pulse_out.accepted_events, 6);
    assert_eq!(pulse_out.burst_count, 2);
    assert_eq!(pulse_out.trace_summary.schema, "stet.trace.v1");
    assert_eq!(pulse_out.trace_summary.edit_span_ms, 7_500);
    assert_eq!(pulse_out.trace_summary.revision_count, 1);
    assert!(pulse_out.trace_summary.paste_ratio > 0.0 && pulse_out.trace_summary.paste_ratio < 1.0);
    assert_eq!(pulse_out.trace_summary.trace_root_hash.len(), 64);

    // v8 bursts are also readable via get_recent_friction_events
    let friction = vault
        .get_recent_friction_events(FrictionRequest {
            doc_id: doc.id.clone(),
            limit: Some(10),
        })
        .unwrap();
    assert!(friction.available);
    assert_eq!(friction.total, 2);

    // Settle Edition 1 (non-destructive: live_projections stay intact!)
    let ed1 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(ed1.edition, 1);
    assert_eq!(ed1.minted_blocks.len(), 2);
    assert!(ed1.reused_block_ids.is_empty());
    assert!(ed1.superseded_arrow_ids.is_empty());
    assert!(ed1.trace.is_some());
    assert_eq!(
        ed1.trace.as_ref().unwrap()["schema"],
        json!("stet.trace.v1")
    );
    assert_eq!(
        vault.list_live_projections().unwrap().len(),
        2,
        "settle_edition must keep live_projections intact"
    );

    let b_intro_ed1_id = ed1.minted_blocks[0].node_id.clone();
    let b_body_ed1_id = ed1.minted_blocks[1].node_id.clone();
    let snap1 = vault.node(&ed1.snapshot_id).unwrap().unwrap();
    assert_eq!(snap1.kind, NodeKind::Snapshot);
    assert!(verify_node_signature(&snap1));
    assert!(snap1
        .content
        .contains("First paragraph remains invariant across editions.\n\nSecond paragraph"));

    // Attach an active outgoing arrow on `b_body_ed1_id` so we can verify Edition 2's supersedes
    // arrow retires `b_body_ed1_id`'s outgoing assertions!
    let claim_target = vault
        .create_document(CreateDocumentRequest {
            text: "Supporting claim target".into(),
            kind: Some(NodeKind::Meme),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let old_outgoing = vault
        .create_arrow(CreateArrowRequest {
            source_id: b_body_ed1_id.clone(),
            target_id: claim_target.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: Some("initial body supported claim".into()),
            valid_from: Some(snap1.created_at),
        })
        .unwrap();
    assert!(old_outgoing.valid_until.is_none());
    assert!(verify_arrow_signature(&old_outgoing));

    // Edit ONLY `b_body`, leaving `b_intro` byte-identical, then settle Edition 2!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_intro".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First paragraph remains invariant across editions.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_body".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph sharpened after careful editing.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let ed2 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(ed2.edition, 2);
    assert_eq!(
        ed2.reused_block_ids,
        vec![b_intro_ed1_id.clone()],
        "unchanged paragraph node_id must be reused without duplicate minting"
    );
    assert_eq!(ed2.minted_blocks.len(), 1);
    assert_eq!(ed2.minted_blocks[0].block_id, "b_body");
    let b_body_ed2_id = ed2.minted_blocks[0].node_id.clone();
    assert_ne!(b_body_ed2_id, b_body_ed1_id);

    let b_body_ed2 = vault.node(&b_body_ed2_id).unwrap().unwrap();
    assert!(verify_node_signature(&b_body_ed2));
    let b_body_meta: Value = serde_json::from_str(&b_body_ed2.meta_json).unwrap();
    assert_eq!(b_body_meta["settled_from"]["edition"], 2);
    assert_eq!(b_body_meta["trace"]["schema"], "stet.trace.v1");

    // `associative.supersedes` arrow links new block -> old block and retired old_outgoing!
    assert_eq!(ed2.superseded_arrow_ids.len(), 1);
    let sup_arrow = vault
        .arrow(&ed2.superseded_arrow_ids[0])
        .unwrap()
        .expect("supersedes arrow");
    assert_eq!(sup_arrow.source_id, b_body_ed2_id);
    assert_eq!(sup_arrow.target_id, b_body_ed1_id);
    assert_eq!(sup_arrow.role, ArrowRole::Associative);
    assert_eq!(sup_arrow.arrow_type, ArrowType::Supersedes);
    assert_eq!(sup_arrow.status, ArrowStatus::Canon);
    assert!(verify_arrow_signature(&sup_arrow));

    let retired_outgoing = vault.arrow(&old_outgoing.id).unwrap().unwrap();
    assert_eq!(
        retired_outgoing.valid_until,
        Some(sup_arrow.valid_from),
        "supersedes arrow must stamp valid_until on prior block's outgoing arrows"
    );
    assert_eq!(vault.list_live_projections().unwrap().len(), 2);
}

#[test]
fn margin_card_resolution_updates_live_projections_and_records_dpo_pairs() {
    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Margin Card Document".into(),
            kind: None,
            visibility: Some(Visibility::Staged),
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
                kind: Some(ProjectionKind::Paragraph),
                content: "Original human sentence.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    // 1. Propose INLINE_EDIT and resolve with `dismiss` -> creates `ai_rejection` DPO pair
    let anchor1 = vault
        .replay_node_lineage(LineageRequest {
            doc_id: doc.id.clone(),
            block_id: "b1".into(),
        })
        .unwrap()
        .current_anchor
        .value;
    let prop1 = vault
        .propose_margin_card(NewMarginCardProposal {
            node_id: doc.id.clone(),
            target_block_id: "b1".into(),
            anchor_tx_id: anchor1,
            action: MarginCardAction::InlineEdit,
            rationale: "Make tone more corporate".into(),
            body: "Synergize the human sentence.".into(),
        })
        .unwrap();
    let dismissed = vault
        .resolve_margin_card(ResolveMarginCardRequest {
            card_id: prop1.card.card_id.clone(),
            decision: MarginCardDecision::Dismiss,
            modified_text: None,
        })
        .unwrap();
    assert_eq!(dismissed.card.status, "dismissed");
    assert!(dismissed.dpo_pair_id.is_some());
    assert_eq!(
        dismissed.projection.unwrap().content,
        "Original human sentence."
    );

    // 2. Propose INLINE_EDIT and resolve with `modify` -> updates live block + `human_edit_of_ai` DPO pair
    let prop2 = vault
        .propose_margin_card(NewMarginCardProposal {
            node_id: doc.id.clone(),
            target_block_id: "b1".into(),
            anchor_tx_id: anchor1,
            action: MarginCardAction::InlineEdit,
            rationale: "Sharpen the verb".into(),
            body: "AI suggested verbose sentence.".into(),
        })
        .unwrap();
    let modified = vault
        .resolve_margin_card(ResolveMarginCardRequest {
            card_id: prop2.card.card_id.clone(),
            decision: MarginCardDecision::Modify,
            modified_text: Some("Human sharpened sentence.".into()),
        })
        .unwrap();
    assert_eq!(modified.card.status, "accepted");
    assert!(modified.dpo_pair_id.is_some());
    assert_eq!(
        modified.projection.as_ref().unwrap().content,
        "Human sharpened sentence."
    );

    // 3. Propose INLINE_EDIT on the new anchor and resolve with `accept` -> applies `card.body`
    let anchor2 = vault
        .replay_node_lineage(LineageRequest {
            doc_id: doc.id.clone(),
            block_id: "b1".into(),
        })
        .unwrap()
        .current_anchor
        .value;
    let prop3 = vault
        .propose_margin_card(NewMarginCardProposal {
            node_id: doc.id.clone(),
            target_block_id: "b1".into(),
            anchor_tx_id: anchor2,
            action: MarginCardAction::InlineEdit,
            rationale: "Fix punctuation".into(),
            body: "Human sharpened sentence!".into(),
        })
        .unwrap();
    let accepted = vault
        .resolve_margin_card(ResolveMarginCardRequest {
            card_id: prop3.card.card_id,
            decision: MarginCardDecision::Accept,
            modified_text: None,
        })
        .unwrap();
    assert_eq!(accepted.card.status, "accepted");
    assert!(accepted.dpo_pair_id.is_none());
    assert_eq!(
        accepted.projection.unwrap().content,
        "Human sharpened sentence!"
    );

    let dpo = vault.list_dpo_pairs().unwrap();
    assert_eq!(dpo.len(), 2);
    assert_eq!(dpo[0].signal_source, "ai_rejection");
    assert_eq!(dpo[0].preferred_text, "Original human sentence.");
    assert_eq!(dpo[0].rejected_text, "Synergize the human sentence.");
    assert_eq!(dpo[1].signal_source, "human_edit_of_ai");
    assert_eq!(dpo[1].preferred_text, "Human sharpened sentence.");
    assert_eq!(dpo[1].rejected_text, "AI suggested verbose sentence.");
}

#[test]
fn public_export_import_jsonl_round_trips_and_never_leaks_private_or_staged_nodes() {
    let vault = open_vault();
    let pub_a = vault
        .create_document(CreateDocumentRequest {
            text: "Public foundation claim A".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: Some(json!({"census_id": "genesis.census.v1", "census_code": "T1-01", "census_role": "answer"})),
            local_meta: Some(json!({"title": "Local secret title never exported"})),
        })
        .unwrap();
    let pub_b = vault
        .create_document(CreateDocumentRequest {
            text: "Public synthesis claim B".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let staged_node = vault
        .create_document(CreateDocumentRequest {
            text: "Staged draft secret-staged-canary".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let vault_only_node = vault
        .create_document(CreateDocumentRequest {
            text: "Inner chamber secret-vault-only-canary".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // Flip `pub_a` to Public via `set_visibility`
    let pub_a = vault.set_visibility(&pub_a.id, Visibility::Public).unwrap();
    assert_eq!(pub_a.visibility, Visibility::Public);

    // Bot proposes an arrow between pub_b -> pub_a, then human canonizes it via `attest_arrow`!
    let proposed_arrow = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: pub_b.id.clone(),
            target_id: pub_a.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: "B reinforces A".into(),
        })
        .unwrap();
    assert_eq!(proposed_arrow.status, ArrowStatus::Proposed);
    let attested = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: proposed_arrow.id.clone(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(attested.arrow.status, ArrowStatus::Canon);
    assert!(verify_attestation_signature(&attested.attestation));

    // Vote on the arrow (+1)
    let voted = vault.vote_arrow(&proposed_arrow.id, 1).unwrap();
    assert_eq!(voted.votes, 1);
    assert!((voted.weight - 1.05).abs() < 1e-9);

    // Also create arrows touching staged/vault_only nodes (must NOT leak!)
    vault
        .create_arrow(CreateArrowRequest {
            source_id: pub_a.id.clone(),
            target_id: staged_node.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: Some("touches staged".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: pub_a.id.clone(),
            target_id: vault_only_node.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            rationale: Some("touches vault_only".into()),
            valid_from: None,
        })
        .unwrap();

    let exported = vault.export_jsonl().unwrap();
    assert_eq!(exported.public_node_count, 2);
    // 1 delegation (bot author of proposed_arrow) + 2 public nodes + 1 public arrow + 1 attestation = 5 records
    assert_eq!(exported.record_count, 5);
    assert!(!exported.jsonl.contains("secret-staged-canary"));
    assert!(!exported.jsonl.contains("secret-vault-only-canary"));
    assert!(!exported.jsonl.contains(&staged_node.id));
    assert!(!exported.jsonl.contains(&vault_only_node.id));
    assert!(
        !exported.jsonl.contains("Local secret title never exported"),
        "local_meta_json must never cross the wire"
    );
    assert!(
        exported.jsonl.contains("\"census_code\":\"T1-01\""),
        "signed immutable census meta must cross the wire"
    );

    // Verify every line is canonical JCS and round-trips through `import_jsonl` on a separate peer vault!
    for line in exported.jsonl.lines() {
        let val: Value = serde_json::from_str(line).unwrap();
        assert_eq!(line, canonicalize_jcs(&val));
    }

    let peer_vault = Vault::open_in_memory_with_entropy(
        Key::from_bytes([0x99; 32]),
        RootEntropy::from_bytes([0x33; 32]),
    )
    .unwrap();
    let imported = peer_vault
        .import_jsonl(ImportJsonlRequest {
            jsonl: exported.jsonl.clone(),
        })
        .unwrap();
    assert_eq!(imported.trust, "untrusted_peer");
    assert_eq!(
        imported.peer_pubkey.as_deref(),
        Some(exported.author_pubkey.as_str())
    );
    assert_eq!(imported.verified_count, 5);
    assert!(imported.invalid_lines.is_empty());
    assert_eq!(imported.delegations.len(), 1);
    assert_eq!(imported.nodes.len(), 2);
    assert_eq!(imported.arrows.len(), 1);
    assert_eq!(imported.attestations.len(), 1);

    // Tampering with content on one line causes `import_jsonl` to reject that line!
    let tampered_jsonl = exported
        .jsonl
        .replace("Public foundation claim A", "Tampered foundation claim A");
    let tampered_import = peer_vault
        .import_jsonl(ImportJsonlRequest {
            jsonl: tampered_jsonl,
        })
        .unwrap();
    assert_eq!(tampered_import.verified_count, 4);
    assert_eq!(tampered_import.invalid_lines.len(), 1);
}

#[test]
fn import_dsh_turn_is_idempotent_and_builds_traversable_causal_chain() {
    let vault = open_vault();

    let t0 = vault
        .import_dsh_turn(ImportDshTurnRequest {
            session_id: "dsh_sess_42".into(),
            turn: 0,
            prompt_text: "How should editions handle unchanged blocks?".into(),
            response_text: "Reuse the content-addressed block node ID.".into(),
            started_at_ms: 10_000,
            ended_at_ms: 10_500,
            outcome: "completed".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-opus".into()),
            parent_session_id: None,
            prompt_event_seqs: vec![1],
            response_event_seqs: vec![2],
            prompt_message_ids: vec!["m1".into()],
            response_message_ids: vec!["m2".into()],
            extractor_version: Some("v1".into()),
        })
        .unwrap();
    assert!(!t0.already_imported);

    // Idempotent replay of (session_id, turn)
    let t0_replay = vault
        .import_dsh_turn(ImportDshTurnRequest {
            session_id: "dsh_sess_42".into(),
            turn: 0,
            prompt_text: "How should editions handle unchanged blocks?".into(),
            response_text: "Reuse the content-addressed block node ID.".into(),
            started_at_ms: 10_000,
            ended_at_ms: 10_500,
            outcome: "completed".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-opus".into()),
            parent_session_id: None,
            prompt_event_seqs: vec![1],
            response_event_seqs: vec![2],
            prompt_message_ids: vec!["m1".into()],
            response_message_ids: vec!["m2".into()],
            extractor_version: Some("v1".into()),
        })
        .unwrap();
    assert!(t0_replay.already_imported);
    assert_eq!(t0_replay.prompt_node_id, t0.prompt_node_id);
    assert_eq!(t0_replay.response_node_id, t0.response_node_id);

    // Turn 1 links `t1.prompt --causal.replies_to--> t0.response`
    let t1 = vault
        .import_dsh_turn(ImportDshTurnRequest {
            session_id: "dsh_sess_42".into(),
            turn: 1,
            prompt_text: "And what about edited blocks?".into(),
            response_text: "Mint a new block node with an associative.supersedes arrow.".into(),
            started_at_ms: 11_000,
            ended_at_ms: 11_600,
            outcome: "completed".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-opus".into()),
            parent_session_id: None,
            prompt_event_seqs: vec![3],
            response_event_seqs: vec![4],
            prompt_message_ids: vec!["m3".into()],
            response_message_ids: vec!["m4".into()],
            extractor_version: Some("v1".into()),
        })
        .unwrap();
    assert!(!t1.already_imported);

    let prompt0 = vault.node(&t0.prompt_node_id).unwrap().unwrap();
    let resp0 = vault.node(&t0.response_node_id).unwrap().unwrap();
    assert_eq!(prompt0.kind, NodeKind::TurnUser);
    assert_eq!(prompt0.author_role, AuthorRole::Human);
    assert_eq!(resp0.kind, NodeKind::TurnAssistant);
    assert_eq!(resp0.author_role, AuthorRole::Bot);
    assert_eq!(prompt0.local_meta_json, r#"{"board":"dsh"}"#);
    assert_eq!(resp0.local_meta_json, r#"{"board":"dsh"}"#);
    assert!(verify_node_signature(&prompt0));
    assert!(verify_node_signature(&resp0));

    // `walk_arrows` from `t1.response_node_id` over `Causal` role reaches all 4 turn nodes!
    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec![t1.response_node_id.clone()],
            roles: Some(vec![ArrowRole::Causal]),
            types: Some(vec![ArrowType::RepliesTo]),
            as_of: Some(20_000),
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    let walked_ids: Vec<&str> = walk.nodes.iter().map(|n| n.node.id.as_str()).collect();
    assert_eq!(walked_ids.len(), 4);
    for expected in [
        t0.prompt_node_id.as_str(),
        t0.response_node_id.as_str(),
        t1.prompt_node_id.as_str(),
        t1.response_node_id.as_str(),
    ] {
        assert!(walked_ids.contains(&expected), "missing {expected} in walk");
    }
}

#[test]
fn attest_arrow_canonizes_proposed_supersedes_and_settled_traced_editions_export_cleanly() {
    let vault = open_vault();
    let old_claim = vault
        .create_document(CreateDocumentRequest {
            text: "Old hypothesis".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let target_meme = vault
        .create_document(CreateDocumentRequest {
            text: "Shared motif".into(),
            kind: Some(NodeKind::Meme),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let outgoing = vault
        .create_arrow(CreateArrowRequest {
            source_id: old_claim.id.clone(),
            target_id: target_meme.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: Some("old tag".into()),
            valid_from: Some(1_000),
        })
        .unwrap();

    let new_claim = vault
        .create_document(CreateDocumentRequest {
            text: "Refined hypothesis".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let proposed_sup = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: new_claim.id.clone(),
            target_id: old_claim.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            rationale: "new claim replaces old hypothesis".into(),
        })
        .unwrap();
    assert!(vault
        .arrow(&outgoing.id)
        .unwrap()
        .unwrap()
        .valid_until
        .is_none());

    // Human canonizes the proposed `supersedes` arrow -> retires `old_claim`'s outgoing arrow!
    let canonized = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: proposed_sup.id.clone(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(canonized.arrow.status, ArrowStatus::Canon);
    assert_eq!(
        vault.arrow(&outgoing.id).unwrap().unwrap().valid_until,
        Some(proposed_sup.valid_from)
    );

    // Revoking/pruning an arrow sets status=Pruned, weight=-1.0, survived=false
    let revoked = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: outgoing.id.clone(),
            standing: AttestationStanding::Revoked,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(revoked.arrow.status, ArrowStatus::Pruned);
    assert_eq!(revoked.arrow.weight, -1.0);
    assert!(verify_attestation_signature(&revoked.attestation));

    // Settle a traced essay and promote the essay to Public -> export & import verifies all blocks + snapshot!
    let essay = vault
        .create_document(CreateDocumentRequest {
            text: "Traced Public Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: essay.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "p1".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Human-composed paragraph with verified trace.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "session_id": "s_pub",
            "doc_id": essay.id,
            "batch_seq": 1,
            "events": [
                {"seq": 1, "node_id": "p1", "hw_ts_us": 100_000, "kind": "keydown", "payload": {"key": "H", "code": "KeyH", "typing_key": true}},
                {"seq": 2, "node_id": "p1", "hw_ts_us": 180_000, "kind": "keyup", "payload": {"key": "H", "code": "KeyH", "typing_key": true}}
            ]
        }))
        .unwrap();
    let settled = vault
        .settle_edition(SettleEditionRequest {
            doc_id: essay.id.clone(),
            trace: None,
        })
        .unwrap();
    vault.set_visibility(&essay.id, Visibility::Public).unwrap();

    let exported = vault.export_jsonl().unwrap();
    assert!(exported.jsonl.contains(&settled.snapshot_id));
    assert!(exported.jsonl.contains("stet.trace.v1"));

    let imported = vault
        .import_jsonl(ImportJsonlRequest {
            jsonl: exported.jsonl,
        })
        .unwrap();
    assert!(imported.invalid_lines.is_empty());
    assert_eq!(imported.verified_count, exported.record_count);
}
