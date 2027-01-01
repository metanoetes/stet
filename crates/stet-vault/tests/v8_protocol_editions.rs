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
                        "hw_ts_us": 10_500_000,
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
    assert_eq!(pulse_out.trace_summary.edit_span_ms, 9_500);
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
            lens: None,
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

#[test]
fn agent_composition_edits_account_paste_bytes_and_gate_per_block_trace_vs_signed() {
    let vault = open_vault();

    // 1. Purely agent-authored essay (stet_agent:* pulse batch + agent_blocks_patch, zero human keystrokes):
    //    settling must produce `trace: None` and `human_accepted_ai` signed blocks (never `traced`).
    let pure_agent_doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Pure Agent Draft".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: pure_agent_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_0".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Heading),
                    content: "# Pure Agent Draft".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_1".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Written entirely by stet_composition without human keystrokes."
                        .into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: Some(json!({
                "essay": true,
                "agent_blocks_patch": {"b_0": true, "b_1": true}
            })),
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "session_id": "stet_agent:1",
            "doc_id": pure_agent_doc.id,
            "batch_seq": 0,
            "events": [
                {"seq": 1, "node_id": "b_0", "hw_ts_us": 5_000_000, "kind": "paste", "payload": {"byte_length": 18, "line_count": 1}},
                {"seq": 2, "node_id": "b_1", "hw_ts_us": 5_000_000, "kind": "paste", "payload": {"byte_length": 62, "line_count": 1}}
            ]
        }))
        .unwrap();
    let pure_ed = vault
        .settle_edition(SettleEditionRequest {
            doc_id: pure_agent_doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert!(
        pure_ed.trace.is_none(),
        "purely agent-authored essay must settle without stet.trace.v1"
    );
    for sb in &pure_ed.minted_blocks {
        let node = vault.node(&sb.node_id).unwrap().unwrap();
        assert_eq!(
            node.author_role,
            stet_vault::v8::AuthorRole::HumanAcceptedAi
        );
        assert!(verify_node_signature(&node));
        let meta: Value = serde_json::from_str(&node.meta_json).unwrap();
        assert!(
            meta.get("trace").is_none(),
            "agent block must be signed, not traced"
        );
        assert_eq!(meta["settled_from"]["origin"], "agent");
    }

    // 2. Mixed human + agent essay:
    //    Human types b_0 & b_1 (`typed_bytes = 20`), then agent does a small inline name swap on b_1
    //    (5 bytes: "Sally" -> "Susan", keeping b_1 human-traced) AND appends agent block b_2 (100 bytes).
    let mixed_doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Notes on Sally".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: mixed_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_0".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Heading),
                    content: "# Notes on Sally".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_1".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Sally typed this opening paragraph carefully by hand.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "session_id": "human_sess_1",
            "doc_id": mixed_doc.id,
            "batch_seq": 0,
            "events": [
                {"seq": 1, "node_id": "b_1", "hw_ts_us": 1_000_000, "kind": "beforeinput", "payload": {"input_type": "insertText", "data": "Sally typed this opening"}},
                {"seq": 2, "node_id": "b_1", "hw_ts_us": 3_500_000, "kind": "keyup", "payload": {"key": "g", "code": "KeyG", "typing_key": true}}
            ]
        }))
        .unwrap();

    // Agent replaces "Sally" -> "Susan" (5 bytes on b_0 + 5 bytes on b_1, minor inline edit)
    // and appends a brand-new 100-byte agent block b_2!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: mixed_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_0".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Heading),
                    content: "# Notes on Susan".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_1".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Susan typed this opening paragraph carefully by hand.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_2".into(),
                    ordinal: Some(2),
                    kind: Some(ProjectionKind::Paragraph),
                    content:
                        "Agent-generated concluding paragraph added via stet_composition tool."
                            .into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: Some(json!({
                "agent_blocks_patch": {"b_0": false, "b_1": false, "b_2": true}
            })),
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "session_id": "stet_agent:2",
            "doc_id": mixed_doc.id,
            "batch_seq": 0,
            "events": [
                {"seq": 1, "node_id": "b_0", "hw_ts_us": 9_000_000, "kind": "paste", "payload": {"byte_length": 5, "line_count": 1}},
                {"seq": 2, "node_id": "b_1", "hw_ts_us": 9_000_000, "kind": "paste", "payload": {"byte_length": 5, "line_count": 1}},
                {"seq": 3, "node_id": "b_2", "hw_ts_us": 9_000_000, "kind": "paste", "payload": {"byte_length": 69, "line_count": 1}}
            ]
        }))
        .unwrap();

    let mixed_ed1 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: mixed_doc.id.clone(),
            trace: None,
        })
        .unwrap();
    let trace_obj = mixed_ed1
        .trace
        .expect("mixed edition retains human trace summary");
    assert_eq!(
        trace_obj["edit_span_ms"], 2_500,
        "agent batch must not distort human edit_span_ms"
    );
    // typed_bytes = 24, paste_bytes = 79 -> paste_ratio = 79 / 103 = 0.767
    let ratio = trace_obj["paste_ratio"].as_f64().unwrap();
    assert!(
        ratio > 0.75 && ratio < 0.78,
        "paste_ratio ({ratio}) must reflect agent-inserted bytes"
    );

    let n0 = vault
        .node(&mixed_ed1.minted_blocks[0].node_id)
        .unwrap()
        .unwrap();
    let n1 = vault
        .node(&mixed_ed1.minted_blocks[1].node_id)
        .unwrap()
        .unwrap();
    let n2 = vault
        .node(&mixed_ed1.minted_blocks[2].node_id)
        .unwrap()
        .unwrap();
    assert_eq!(n0.author_role, stet_vault::v8::AuthorRole::Human);
    assert_eq!(n1.author_role, stet_vault::v8::AuthorRole::Human);
    assert_eq!(n2.author_role, stet_vault::v8::AuthorRole::HumanAcceptedAi);
    let m1: Value = serde_json::from_str(&n1.meta_json).unwrap();
    let m2: Value = serde_json::from_str(&n2.meta_json).unwrap();
    assert_eq!(
        m1["trace"]["schema"], "stet.trace.v1",
        "human block b_1 settles as traced"
    );
    assert!(
        m2.get("trace").is_none(),
        "agent block b_2 settles as signed (no trace)"
    );
    assert_eq!(m2["settled_from"]["origin"], "agent");

    // 3. Human now types directly into `b_2`, promoting `b_2` to human-traced on Edition 2
    //    even if a stale browser save echoes an old `agent_blocks` array!
    vault
        .ingest_v8_pulse(json!({
            "session_id": "human_sess_1",
            "doc_id": mixed_doc.id,
            "batch_seq": 1,
            "events": [
                {"seq": 3, "node_id": "b_2", "hw_ts_us": 12_000_000, "kind": "beforeinput", "payload": {"input_type": "insertText", "data": " Rewritten by hand."}}
            ]
        }))
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: mixed_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_0".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Heading),
                    content: "# Notes on Susan".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_1".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Susan typed this opening paragraph carefully by hand.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_2".into(),
                    ordinal: Some(2),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Human-edited concluding paragraph rewritten by hand.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            // Simulate stale browser local_meta echoing old `agent_blocks: ["b_2"]`
            local_meta: Some(json!({"title": "Notes on Susan", "agent_blocks": ["b_2"]})),
        })
        .unwrap();

    let mixed_ed2 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: mixed_doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(mixed_ed2.minted_blocks.len(), 1);
    assert_eq!(mixed_ed2.minted_blocks[0].block_id, "b_2");
    let n2_ed2 = vault
        .node(&mixed_ed2.minted_blocks[0].node_id)
        .unwrap()
        .unwrap();
    assert_eq!(n2_ed2.author_role, stet_vault::v8::AuthorRole::Human);
    let m2_ed2: Value = serde_json::from_str(&n2_ed2.meta_json).unwrap();
    assert_eq!(
        m2_ed2["trace"]["schema"], "stet.trace.v1",
        "b_2 earns traced after human typing"
    );

    // Verify full .stet.jsonl export + import cryptographic round-trip with HumanAcceptedAi delegation!
    let exported = vault.export_jsonl().unwrap();
    let imported = vault
        .import_jsonl(ImportJsonlRequest {
            jsonl: exported.jsonl,
        })
        .unwrap();
    assert!(imported.invalid_lines.is_empty());
    assert_eq!(imported.verified_count, exported.record_count);
}

#[test]
fn ensure_meme_converges_ontology_and_collides_disparate_turn_and_essay_via_ppr() {
    use stet_vault::v8::retrieval::{SearchFieldRequest, WalkArrowsRequest};
    use stet_vault::v8::{CreateTraceGlossRequest, EnsureMemeRequest};

    let vault = open_vault();

    // 1. Bot mints a meme hub; subsequent mixed-case / `#`-prefixed calls converge onto the exact same node!
    let m1 = vault
        .ensure_meme(EnsureMemeRequest {
            label: "  #Epistemic Sovereignty  ".into(),
            by_human: false,
            formula: None,
        })
        .unwrap();
    assert!(!m1.reused);
    assert_eq!(m1.node.kind, NodeKind::Meme);
    assert_eq!(m1.node.content, "epistemic sovereignty");
    assert_eq!(m1.node.author_role, stet_vault::v8::AuthorRole::Bot);

    let m2 = vault
        .ensure_meme(EnsureMemeRequest {
            label: "Epistemic   Sovereignty!".into(),
            by_human: true,
            formula: None,
        })
        .unwrap();
    assert!(m2.reused);
    assert_eq!(m2.node.id, m1.node.id);

    // 2. Import a DSH chat turn with NO lexical overlap with a later essay, linked only via the shared meme!
    let turn = vault
        .import_dsh_turn(ImportDshTurnRequest {
            session_id: "sess_old_chat".into(),
            turn: 1,
            prompt_text: "Why keep raw drafts inside an encrypted local SQLCipher file?".into(),
            response_text: "Local custody prevents platform lock-in over unfinished thought."
                .into(),
            started_at_ms: 1_700_000_010_000,
            ended_at_ms: 1_700_000_012_000,
            outcome: "completed".into(),
            provider: Some("zai".into()),
            model: Some("glm-5.4".into()),
            parent_session_id: None,
            prompt_event_seqs: vec![1],
            response_event_seqs: vec![2],
            prompt_message_ids: vec!["m1".into()],
            response_message_ids: vec!["m2".into()],
            extractor_version: Some("dsh-turn-v1".into()),
        })
        .unwrap();

    let a_turn = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: turn.prompt_node_id.clone(),
            target_id: m1.node.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: "Turn discusses local custody of drafts.".into(),
        })
        .unwrap();
    // Duplicate propose_arrow is idempotent
    let a_turn_dup = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: turn.prompt_node_id.clone(),
            target_id: m1.node.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: "Duplicate tag attempt.".into(),
        })
        .unwrap();
    assert_eq!(a_turn.id, a_turn_dup.id);

    // 3. Settle an essay block using completely different surface vocabulary, tagged with the same meme,
    //    plus an idempotent `trace_gloss` for a high-friction burst!
    let essay = vault
        .create_document(CreateDocumentRequest {
            text: "# Against Cloud Rentiers".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: essay.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b_0".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Owning one's cryptographic keys preserves independent judgment.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    let ed = vault
        .settle_edition(SettleEditionRequest {
            doc_id: essay.id.clone(),
            trace: None,
        })
        .unwrap();
    let essay_block_id = ed.minted_blocks[0].node_id.clone();

    vault
        .propose_arrow(ProposeArrowRequest {
            source_id: essay_block_id.clone(),
            target_id: m1.node.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: "Essay paragraph centers on key ownership and independent judgment.".into(),
        })
        .unwrap();

    let gloss1 = vault
        .create_trace_gloss(CreateTraceGlossRequest {
            doc_id: essay.id.clone(),
            block_id: Some("b_0".into()),
            burst_id: Some(7),
            burst_node_id: None,
            gloss_kind: "structural_cut".into(),
            summary: "Cut hedging preamble to foreground key ownership.".into(),
        })
        .unwrap();
    assert!(!gloss1.already_exists);
    let gloss2 = vault
        .create_trace_gloss(CreateTraceGlossRequest {
            doc_id: essay.id.clone(),
            block_id: Some("b_0".into()),
            burst_id: Some(7),
            burst_node_id: None,
            gloss_kind: "structural_cut".into(),
            summary: "Duplicate burst gloss call.".into(),
        })
        .unwrap();
    assert!(gloss2.already_exists);
    assert_eq!(gloss1.node.id, gloss2.node.id);

    // 4. `search_field` via meme route recalls BOTH the essay block and the disparate chat turn,
    //    and `walk_arrows` (PPR) seeded from the essay block collides directly with `turn.prompt_node_id`!
    let search = vault
        .search_field(SearchFieldRequest {
            query: "epistemic sovereignty".into(),
            kinds: None,
            as_of: None,
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    let hit_ids: Vec<String> = search.items.iter().map(|h| h.node.id.clone()).collect();
    assert!(hit_ids.contains(&m1.node.id));
    assert!(hit_ids.contains(&essay_block_id));
    assert!(hit_ids.contains(&turn.prompt_node_id));

    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec![essay_block_id.clone()],
            roles: None,
            types: None,
            lens: None,
            as_of: None,
            min_score: Some(0.01),
            limit: Some(20),
        })
        .unwrap();
    let walked_ids: Vec<String> = walk.nodes.iter().map(|w| w.node.id.clone()).collect();
    assert!(
        walked_ids.contains(&turn.prompt_node_id),
        "PPR walk from essay block must collide with disparate chat turn via shared meme hub"
    );
}

#[test]
fn every_burst_compiles_into_dag_nodes_with_canon_and_ghost_memes_dpo_pairs_and_compiles_from() {
    use stet_vault::v8::BurstGraphRequest;

    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Biometric Thought Graph".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b_1".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Local encrypted vaults preserve epistemic sovereignty.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    // Burst 1 (fluent, zero friction): writes "Centralized cloud platforms mediate memory."
    // Burst 2 (after >8s pause, revision/big_delete): deletes "Centralized cloud platforms" and writes
    //         "Local encrypted vaults preserve epistemic sovereignty."
    let pulse = vault
        .ingest_v8_pulse(json!({
            "batch": {
                "schema": "stet.pulse.batch.v1",
                "session_id": "sess_burst_graph",
                "doc_id": doc.id,
                "batch_seq": 1,
                "close_reason": "manual",
                "events": [
                    {
                        "seq": 1,
                        "node_id": "b_1",
                        "hw_ts_us": 1_000_000,
                        "edit": {
                            "inserted": "Centralized cloud platforms mediate memory.",
                            "deleted": ""
                        },
                        "block_text": "Centralized cloud platforms mediate memory."
                    },
                    {
                        "seq": 2,
                        "node_id": "b_1",
                        "hw_ts_us": 10_000_000,
                        "edit": {
                            "inserted": "Local encrypted vaults preserve epistemic sovereignty.",
                            "deleted": "Centralized cloud platforms mediate memory."
                        },
                        "block_text": "Local encrypted vaults preserve epistemic sovereignty."
                    }
                ]
            }
        }))
        .unwrap();

    assert_eq!(pulse.burst_count, 2);
    assert_eq!(
        pulse.burst_node_ids.len(),
        2,
        "BOTH fluent and revision bursts must mint into graph nodes"
    );
    assert_eq!(pulse.minted_burst_node_ids.len(), 2);
    assert!(
        pulse.meme_node_ids.is_empty(),
        "raw keystroke bursts must NOT mint naive regex bigram #meme nodes without an LLM or existing hub"
    );

    let bg = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    assert_eq!(bg.burst_nodes.len(), 2);
    assert!(bg.open_burst.is_none());

    // Burst 2 branched from Burst 1 via `causal.forks_from`, superseded Burst 1 via `associative.supersedes`,
    // and harvested a `burst_rewrite` DPO pair!
    let b1_id = &bg.burst_nodes[0].id;
    let b2_id = &bg.burst_nodes[1].id;
    assert!(bg.arrows.iter().any(|a| {
        a.source_id == *b2_id
            && a.target_id == *b1_id
            && a.role == ArrowRole::Causal
            && a.arrow_type == ArrowType::ForksFrom
    }));
    assert!(bg.arrows.iter().any(|a| {
        a.source_id == *b2_id
            && a.target_id == *b1_id
            && a.role == ArrowRole::Associative
            && a.arrow_type == ArrowType::Supersedes
    }));
    assert_eq!(bg.dpo_pairs.len(), 1);
    assert_eq!(bg.dpo_pairs[0].signal_source, "burst_rewrite");
    assert_eq!(
        bg.dpo_pairs[0].preferred_text,
        "Local encrypted vaults preserve epistemic sovereignty."
    );
    assert_eq!(
        bg.dpo_pairs[0].rejected_text,
        "Centralized cloud platforms mediate memory."
    );

    // LLM episode compiler ensures real semantic #memes and attaches kept (`survived=true`) +
    // ghost (`survived=false`) witnesses plus `[kept meme] --supersedes--> [deleted ghost meme]`!
    let kept_meme = vault
        .ensure_meme(stet_vault::v8::EnsureMemeRequest {
            label: "epistemic sovereignty".into(),
            by_human: false,
            formula: None,
        })
        .unwrap();
    let ghost_meme = vault
        .ensure_meme(stet_vault::v8::EnsureMemeRequest {
            label: "centralized cloud".into(),
            by_human: false,
            formula: None,
        })
        .unwrap();
    vault
        .propose_arrow_for_model_with_witness(
            ProposeArrowRequest {
                source_id: b2_id.clone(),
                target_id: kept_meme.node.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                rationale: "kept concept".into(),
            },
            Some("deepseek/deepseek-chat"),
            Some(true),
        )
        .unwrap();
    vault
        .propose_arrow_for_model_with_witness(
            ProposeArrowRequest {
                source_id: b2_id.clone(),
                target_id: ghost_meme.node.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                rationale: "negative-space ghost cut".into(),
            },
            Some("deepseek/deepseek-chat"),
            Some(false),
        )
        .unwrap();
    vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: kept_meme.node.id.clone(),
                target_id: ghost_meme.node.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                rationale: "kept #epistemic sovereignty superseded deleted #centralized cloud".into(),
            },
            Some("deepseek/deepseek-chat"),
        )
        .unwrap();

    let bg_compiled = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    assert!(bg_compiled
        .witnesses
        .iter()
        .any(|w| w.content_node_id == *b2_id && w.survived));
    assert!(bg_compiled
        .witnesses
        .iter()
        .any(|w| w.content_node_id == *b2_id && !w.survived));
    assert!(bg_compiled.arrows.iter().any(|a| a.canon_hits >= 1));
    assert!(bg_compiled.arrows.iter().any(|a| a.ghost_hits >= 1));

    let meme_ids: std::collections::BTreeSet<&str> = bg_compiled
        .meme_nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Meme)
        .map(|n| n.id.as_str())
        .collect();
    assert!(
        bg_compiled.arrows.iter().any(|a| {
            a.role == ArrowRole::Associative
                && a.arrow_type == ArrowType::Supersedes
                && meme_ids.contains(a.source_id.as_str())
                && meme_ids.contains(a.target_id.as_str())
        }),
        "burst_graph must include persisted `[kept meme] --supersedes--> [deleted ghost meme]` arrows"
    );

    // Settle Edition 1 -> settled block links back to BOTH L2 burst nodes via `compilation.compiles_from`,
    // while `.stet.jsonl` public export still never leaks raw `staged` keystroke burst snapshots!
    let settled = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    let settled_block_id = &settled.minted_blocks[0].node_id;

    let bg_after = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    let compiles_targets: Vec<&str> = bg_after
        .arrows
        .iter()
        .filter(|a| {
            a.source_id == *settled_block_id
                && a.role == ArrowRole::Compilation
                && a.arrow_type == ArrowType::CompilesFrom
        })
        .map(|a| a.target_id.as_str())
        .collect();
    assert!(compiles_targets.contains(&b1_id.as_str()));
    assert!(compiles_targets.contains(&b2_id.as_str()));

    let exported = vault.export_jsonl().unwrap();
    assert!(!exported.jsonl.contains(b1_id));
    assert!(!exported.jsonl.contains(b2_id));
}

#[test]
fn ghost_memes_ignore_typo_noise_and_wire_supersedes_across_cut_then_replace() {
    use std::collections::BTreeMap;
    use stet_vault::v8::BurstGraphRequest;
    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Ghost Filter Test".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "essay": true })),
        })
        .unwrap();

    // 1. Typo & prefix deletions ("sovreign" -> "sovereign", "encryp" -> "encrypted", short "th")
    //    must NOT yield ghost #meme nodes — only real abandoned concepts count as ghosts.
    vault
        .ingest_v8_pulse(json!({
            "batch": {
                "schema": "stet.pulse.batch.v1",
                "session_id": "sess_typo_filter",
                "doc_id": doc.id,
                "batch_seq": 1,
                "close_reason": "manual",
                "events": [
                    {
                        "seq": 1,
                        "node_id": "b_typo",
                        "hw_ts_us": 1_000_000,
                        "edit": {
                            "inserted": "Local encrypted sovereign vaults.",
                            "deleted": "sovreign encryp th"
                        },
                        "block_text": "Local encrypted sovereign vaults."
                    }
                ]
            }
        }))
        .unwrap();

    let bg_typo = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    let ghost_arrows_typo: Vec<_> = bg_typo
        .arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith && a.ghost_hits > 0 && a.canon_hits == 0)
        .collect();
    assert!(
        ghost_arrows_typo.is_empty(),
        "typo/prefix backspaces must not create ghost #meme nodes, got: {ghost_arrows_typo:?}"
    );

    // 2. Seed two known vault `#meme` hubs; a pure-cut burst deleting one ("centralized cloud")
    //    followed on the same block by a replacement mentioning the other ("local cryptography")
    //    matches existing hubs at $0 and links `[kept meme] --supersedes--> [deleted ghost meme]`.
    vault
        .ensure_meme(stet_vault::v8::EnsureMemeRequest {
            label: "centralized cloud".into(),
            by_human: false,
            formula: None,
        })
        .unwrap();
    vault
        .ensure_meme(stet_vault::v8::EnsureMemeRequest {
            label: "local cryptography".into(),
            by_human: false,
            formula: None,
        })
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "batch": {
                "schema": "stet.pulse.batch.v1",
                "session_id": "sess_typo_filter",
                "doc_id": doc.id,
                "batch_seq": 2,
                "close_reason": "manual",
                "events": [
                    {
                        "seq": 2,
                        "node_id": "b_cut",
                        "hw_ts_us": 20_000_000,
                        "edit": {
                            "inserted": "",
                            "deleted": "Centralized cloud brokers"
                        },
                        "block_text": ""
                    }
                ]
            }
        }))
        .unwrap();
    vault
        .ingest_v8_pulse(json!({
            "batch": {
                "schema": "stet.pulse.batch.v1",
                "session_id": "sess_typo_filter",
                "doc_id": doc.id,
                "batch_seq": 3,
                "close_reason": "manual",
                "events": [
                    {
                        "seq": 3,
                        "node_id": "b_cut",
                        "hw_ts_us": 35_000_000,
                        "edit": {
                            "inserted": "Federated local cryptography",
                            "deleted": ""
                        },
                        "block_text": "Federated local cryptography"
                    }
                ]
            }
        }))
        .unwrap();

    let bg_cut = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    let meme_by_id: BTreeMap<&str, &str> = bg_cut
        .meme_nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Meme)
        .map(|n| (n.id.as_str(), n.content.as_str()))
        .collect();
    let has_cross_burst_supersedes = bg_cut.arrows.iter().any(|a| {
        if a.role != ArrowRole::Associative || a.arrow_type != ArrowType::Supersedes {
            return false;
        }
        let src_lbl = meme_by_id.get(a.source_id.as_str()).copied().unwrap_or("");
        let dst_lbl = meme_by_id.get(a.target_id.as_str()).copied().unwrap_or("");
        (src_lbl.contains("federated") || src_lbl.contains("cryptography"))
            && (dst_lbl.contains("centralized") || dst_lbl.contains("brokers") || dst_lbl.contains("cloud"))
    });
    assert!(
        has_cross_burst_supersedes,
        "pure cut followed by replacement on the same block must wire `[kept meme] --supersedes--> [deleted ghost meme]`"
    );
}

#[test]
fn load_essay_automerge_round_trips_and_block_moves_preserve_edition_lineage() {
    use stet_vault::v8::LoadEssayAutomergeRequest;

    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Move & CRDT Test".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();

    // Save draft with an Automerge binary blob (base64 of [0x85, 0x6f, 0x4a, 0x83, 0x01, 0x02] -> "hW9KgwEC")
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "n_para_one".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First original paragraph.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "n_para_two".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph to cut and move.".into(),
                },
            ],
            head_hash: Some("a".repeat(64)),
            automerge_doc_base64: Some("hW9KgwEC".into()),
            local_meta: None,
        })
        .unwrap();

    let loaded_am = vault
        .load_essay_automerge(LoadEssayAutomergeRequest {
            doc_id: doc.id.clone(),
        })
        .unwrap();
    assert_eq!(loaded_am.automerge_doc_base64.as_deref(), Some("hW9KgwEC"));
    assert_eq!(
        loaded_am.head_hash.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );

    // Settle Edition 1
    let ed1 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(ed1.edition, 1);
    assert_eq!(ed1.minted_blocks.len(), 2);
    let orig_two_node_id = ed1.minted_blocks[1].node_id.clone();

    // Cut `n_para_two` and paste-move it above `n_para_one` as `n_moved_two` without text edits:
    // Edition 2 must REUSE `orig_two_node_id` via `local_meta.block_moves`!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "n_moved_two".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph to cut and move.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "n_para_one".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First original paragraph.".into(),
                },
            ],
            head_hash: Some("b".repeat(64)),
            automerge_doc_base64: Some("hW9KgwED".into()),
            local_meta: Some(json!({
                "block_moves": { "n_moved_two": "n_para_two" }
            })),
        })
        .unwrap();

    // Reordering block 0 clears stale automerge_doc on block 1 so load_essay_automerge returns the newest blob.
    let loaded_am2 = vault
        .load_essay_automerge(LoadEssayAutomergeRequest {
            doc_id: doc.id.clone(),
        })
        .unwrap();
    assert_eq!(loaded_am2.automerge_doc_base64.as_deref(), Some("hW9KgwED"));

    let ed2 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(ed2.edition, 2);
    assert_eq!(
        ed2.minted_blocks.len(),
        0,
        "unchanged moved paragraph must reuse prior settled block node"
    );
    assert!(ed2.reused_block_ids.contains(&orig_two_node_id));

    // Now edit the moved paragraph (`n_moved_two`) and settle Edition 3 -> emits `supersedes` to `orig_two_node_id`!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "n_moved_two".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second paragraph moved to top and sharpened.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "n_para_one".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "First original paragraph.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let ed3 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        })
        .unwrap();
    assert_eq!(ed3.edition, 3);
    assert_eq!(ed3.minted_blocks.len(), 1);
    assert_eq!(ed3.superseded_arrow_ids.len(), 1);
}

#[test]
fn quote_provenance_and_dictation_external_diff_modalities_protect_paste_ratio_and_taste() {
    use stet_vault::v8::{BurstGraphRequest, CiteExternalSourceRequest, ReanalyzeTasteRequest};

    let vault = open_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Reading & Critique".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();

    // 1. Cite an external source with `contradicts` stance -> mints external source node, wires arrow,
    //    and records `quoted` taste evidence without inflating author voice diction with quoted words.
    let cited = vault
        .cite_external_source(CiteExternalSourceRequest {
            doc_id: doc.id.clone(),
            block_id: Some("b_quote".into()),
            quote_text:
                "Xylophonic bureaucracy guarantees perpetual equilibrium in centralized planning."
                    .into(),
            source_title: Some("On Central Planning".into()),
            source_url: Some("https://example.org/planning".into()),
            author_label: Some("A. Theorist".into()),
            stance: Some("contradicts".into()),
        })
        .unwrap();
    assert_eq!(cited.stance_type, "contradicts");
    assert!(!cited.reused);
    assert!(!cited.meme_node_ids.is_empty());

    // 2. Ingest a trace batch combining:
    //    - a pasted Markdown blockquote (`> Xylophonic bureaucracy...`) -> 0 paste_bytes!
    //    - a voice dictation burst (`modality: "dictation"`) -> counts toward typed_bytes!
    //    - an external .md file diff burst (`modality: "external_file_diff"`) -> counts toward typed_bytes!
    let trace_out = vault
        .ingest_trace(json!({
            "seal_open_burst": true,
            "batch": {
                "schema": "stet.trace.batch.v1",
                "session_id": "sess_modalities",
                "doc_id": doc.id,
                "batch_seq": 1,
                "close_reason": "manual",
                "events": [
                    {
                        "seq": 1,
                        "node_id": "b_quote",
                        "hw_ts_us": 1_000_000,
                        "kind": "paste",
                        "payload": {
                            "clock_source": "event_timeStamp",
                            "range": null,
                            "byte_length": 82,
                            "line_count": 1,
                            "text": "> Xylophonic bureaucracy guarantees perpetual equilibrium in centralized planning."
                        }
                    },
                    {
                        "seq": 2,
                        "node_id": "b_critique",
                        "hw_ts_us": 6_000_000,
                        "modality": "dictation",
                        "edit": {
                            "inserted": "Local markets route tacit knowledge faster than rigid committees.",
                            "deleted": ""
                        },
                        "block_text": "Local markets route tacit knowledge faster than rigid committees."
                    },
                    {
                        "seq": 3,
                        "node_id": "b_vim",
                        "hw_ts_us": 12_000_000,
                        "modality": "external_file_diff",
                        "edit": {
                            "inserted": "Edited directly in Vim via mirrored markdown.",
                            "deleted": ""
                        },
                        "block_text": "Edited directly in Vim via mirrored markdown."
                    }
                ]
            }
        }))
        .unwrap();

    assert_eq!(
        trace_out.trace_summary.paste_ratio, 0.0,
        "blockquote quotes, dictation, and external .md diffs must not inflate paste_ratio"
    );

    let bg = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(doc.id.clone()),
        })
        .unwrap();
    let modalities: Vec<String> = bg
        .burst_nodes
        .iter()
        .filter_map(|n| {
            serde_json::from_str::<serde_json::Value>(&n.meta_json)
                .ok()
                .and_then(|m| {
                    m.get("burst")
                        .and_then(|b| b.get("modality"))
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
        })
        .collect();
    assert!(modalities.contains(&"dictation".to_owned()));
    assert!(modalities.contains(&"external_file_diff".to_owned()));

    // 3. Save draft with both the blockquote and human commentary, then reanalyze Author Taste Profile ->
    //    `xylophonic` (only inside the external quote) must NOT contaminate human diction!
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_quote".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "> Xylophonic bureaucracy guarantees perpetual equilibrium.\n> — A. Theorist".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_critique".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Local markets route tacit knowledge faster than rigid committees. Tacit knowledge compounds locally.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let taste = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    assert!(taste.analyzed);
    let profile_str = serde_json::to_string(&taste.snapshot.unwrap().profile).unwrap();
    assert!(
        !profile_str.to_ascii_lowercase().contains("xylophonic"),
        "quoted external source vocabulary must never contaminate Author Taste Profile diction"
    );
}

#[test]
fn trace_stripped_ephemeral_ghost_export_off_the_record_shred_and_encrypted_backup_restore() {
    use stet_vault::v8::{
        parse_keychain_sentinel, restore_encrypted_snapshot, BackupVaultRequest, BurstGraphRequest,
        ImportJsonlRequest, SetOffTheRecordRequest, ShredScratchpadRequest,
    };

    let tmp_dir = tempfile::tempdir().unwrap();
    let live_db = tmp_dir.path().join("live.db");
    let backup_db = tmp_dir.path().join("snapshots").join("vault-snap.db");
    let restored_db = tmp_dir.path().join("restored").join("vault.db");
    let key_bytes = [0x7a; 32];

    let vault = Vault::open(&live_db, Key::from_bytes(key_bytes)).unwrap();
    let root_pubkey = vault.root_actor().unwrap().pubkey;

    // 1. Create an `obfuscated` essay with keystroke trace & settle Edition 1 ->
    //    default `export_jsonl()` blocks it, while `export_jsonl_full(false, true)` emits an
    //    unlinked `ephemeral_ghost`-signed record with ALL `stet.trace.v1` timing stripped,
    //    timestamps coarsened to UTC day floor, ZERO delegation record, and 100% valid JCS/BIP-340!
    let obf_doc = vault
        .create_document(CreateDocumentRequest {
            text: "# Pseudonymous Critique".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Obfuscated),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: obf_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b_obf".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Whistleblower analysis of institutional capture.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .ingest_trace(json!({
            "seal_open_burst": true,
            "batch": {
                "schema": "stet.trace.batch.v1",
                "session_id": "sess_obf",
                "doc_id": obf_doc.id,
                "batch_seq": 1,
                "close_reason": "manual",
                "events": [{
                    "seq": 1,
                    "node_id": "b_obf",
                    "hw_ts_us": 1_500_000,
                    "edit": {
                        "inserted": "Whistleblower analysis of institutional capture.",
                        "deleted": ""
                    },
                    "block_text": "Whistleblower analysis of institutional capture."
                }]
            }
        }))
        .unwrap();
    vault
        .settle_edition(SettleEditionRequest {
            doc_id: obf_doc.id.clone(),
            trace: None,
        })
        .unwrap();

    // Also add a `vault_only` secret note -> must NEVER appear even in ghost export!
    let secret_doc = vault
        .create_document(CreateDocumentRequest {
            text: "TOP SECRET VAULT ONLY NEVER EXPORTED".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let default_export = vault.export_jsonl().unwrap();
    assert!(!default_export.jsonl.contains("Whistleblower analysis"));
    assert!(!default_export.jsonl.contains(&secret_doc.content));

    let ghost_export = vault.export_jsonl_full(false, true).unwrap();
    assert!(ghost_export.jsonl.contains("Whistleblower analysis"));
    assert!(
        !ghost_export.jsonl.contains(&root_pubkey),
        "ephemeral_ghost export must never leak root_pubkey"
    );
    assert!(
        !ghost_export.jsonl.contains("stet.trace.v1")
            && !ghost_export.jsonl.contains("trace_root_hash")
            && !ghost_export.jsonl.contains("stet.delegation.v1"),
        "ephemeral_ghost export must strip all stylometric trace metadata and delegations"
    );
    assert!(
        !ghost_export.jsonl.contains(&secret_doc.content),
        "vault_only content must remain hard-blocked during ghost export"
    );
    for rec in &ghost_export.records {
        let created_at = rec.get("created_at").and_then(|v| v.as_i64()).unwrap_or(0);
        assert_eq!(
            created_at % 86_400_000,
            0,
            "ghost timestamps must be coarsened to UTC day boundaries"
        );
    }

    // Verify all ghost records pass full cryptographic JCS + BIP-340 wire verification!
    let verified_ghost = vault
        .import_jsonl(ImportJsonlRequest {
            jsonl: ghost_export.jsonl.clone(),
        })
        .unwrap();
    assert!(verified_ghost.invalid_lines.is_empty());
    assert!(verified_ghost.verified_count >= 2);

    // 2. Off-the-Record Scratch Mode (`set_off_the_record` + `shred_scratchpad`):
    let scratch = vault
        .create_document(CreateDocumentRequest {
            text: "# Raw Venting Scratchpad".into(),
            kind: Some(NodeKind::Motif),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "pinned": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: scratch.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b_vent".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Disposable off-the-record scratch text.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: Some("hW9KgwEC".into()),
            local_meta: None,
        })
        .unwrap();
    let otr = vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: scratch.id.clone(),
            enabled: true,
        })
        .unwrap();
    assert!(otr.off_the_record);

    // Keystrokes while Off-the-Record produce ZERO persisted trace events or burst nodes!
    let ignored_trace = vault
        .ingest_trace(json!({
            "seal_open_burst": true,
            "batch": {
                "schema": "stet.trace.batch.v1",
                "session_id": "sess_otr",
                "doc_id": scratch.id,
                "batch_seq": 1,
                "close_reason": "manual",
                "events": [{
                    "seq": 1,
                    "node_id": "b_vent",
                    "hw_ts_us": 2_000_000,
                    "edit": { "inserted": "Never logged to bursts!", "deleted": "" },
                    "block_text": "Never logged to bursts!"
                }]
            }
        }))
        .unwrap();
    assert_eq!(ignored_trace.accepted_events, 0);
    let bg_otr = vault
        .burst_graph(BurstGraphRequest {
            doc_id: Some(scratch.id.clone()),
        })
        .unwrap();
    assert!(bg_otr.burst_nodes.is_empty());

    // Committing an edition while Off-the-Record is refused until disabled!
    assert!(vault
        .settle_edition(SettleEditionRequest {
            doc_id: scratch.id.clone(),
            trace: None,
        })
        .is_err());

    // Shredding wipes `live_projections` and Automerge bytes!
    let shredded = vault
        .shred_scratchpad(ShredScratchpadRequest {
            doc_id: scratch.id.clone(),
        })
        .unwrap();
    assert!(shredded.shredded);
    assert_eq!(shredded.wiped_blocks, 1);

    // 3. Encrypted SQLCipher Snapshot Backup (`VACUUM INTO` + SHA-256 manifest) & Verified Restore:
    let backup = vault
        .backup_encrypted_snapshot(BackupVaultRequest {
            dest_path: backup_db.display().to_string(),
            overwrite: false,
        })
        .unwrap();
    assert!(std::path::Path::new(&backup.snapshot_path).is_file());
    assert!(std::path::Path::new(&backup.manifest_path).is_file());
    assert_eq!(backup.manifest.schema_version, 8);

    // Raw backup file bytes must NOT start with plaintext `"SQLite format 3\0"` (proving SQLCipher encryption!).
    let raw_snap_bytes = std::fs::read(&backup.snapshot_path).unwrap();
    assert!(!raw_snap_bytes.starts_with(b"SQLite format 3\0"));

    vault.close().unwrap();

    // Wrong key cannot restore the encrypted snapshot!
    let wrong_key = Key::from_bytes([0x11; 32]);
    assert!(restore_encrypted_snapshot(&backup_db, &restored_db, wrong_key, false).is_err());

    // Correct key verifies manifest SHA-256 + schema and restores atomically!
    let restored =
        restore_encrypted_snapshot(&backup_db, &restored_db, Key::from_bytes(key_bytes), false)
            .unwrap();
    assert_eq!(restored.sha256, backup.manifest.sha256);
    let reopened = Vault::open(&restored_db, Key::from_bytes(key_bytes)).unwrap();
    assert_eq!(reopened.root_actor().unwrap().pubkey, root_pubkey);
    reopened.close().unwrap();

    // Keychain sentinel parser check
    assert_eq!(
        parse_keychain_sentinel("keychain:stet-vault-v8:/Users/alice/.stet/vault.key\n"),
        Some((
            "stet-vault-v8".to_owned(),
            "/Users/alice/.stet/vault.key".to_owned()
        ))
    );
}
