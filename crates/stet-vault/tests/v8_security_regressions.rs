//! Security, privacy-boundary, and correctness regression tests for `stet-vault` v8.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::embedding::{normalize_embedding_model_id, EMBEDDING_DIM};
use stet_vault::v8::mcp_tools::MAX_OPEN_PROPOSALS_PER_NODE;
use stet_vault::v8::signing::{
    canonicalize_jcs, domain_content_id, unsigned_attestation_payload, unsigned_delegation_payload,
    DOMAIN_ATTESTATION_V1, DOMAIN_DELEGATION_V1,
};
use stet_vault::v8::{
    evaluate_sensor_burst, model_matches, normalize_model_id, now_ms, parse_mermaid_credo,
    restore_encrypted_snapshot, strip_stylometric_trace_meta, AlignMemesRequest, ArrowRole,
    ArrowStatus, ArrowType, AttestArrowRequest, AttestationStanding, AuthorRole, BackupManifest,
    BackupVaultRequest, BurstGraphRequest, CiteExternalSourceRequest, CreateArrowRequest,
    CreateDocumentRequest, EnsureMemeRequest, EssayDraftBlockInput, FrictionRequest,
    LineageRequest, ListUnembeddedNodesRequest, LoadEssayAutomergeRequest, MarginCardAction,
    MarginCardDecision, McpToolError, MemeQuoteGloss, MemeWebQueryRequest, MintQuoteSpanRequest,
    ModelRoleSlot, NewArrow, NewLiveProjection, NewMarginCardProposal, NewNode, NodeKind,
    PreparedTurnNode, PreviewSettleRequest, ProjectionKind, ProposeArrowRequest,
    ProposeNodeRequest, ProposedNodeArrowInput, QuoteProvenance, ResolveMarginCardRequest,
    RootEntropy, SaveEssayDraftRequest, SearchFieldRequest, SensorKeyEvent, SensorKeyKind,
    SetModelPosturePolicyRequest, SetModelRoutingRequest, SetOffTheRecordRequest,
    SettleEditionRequest, SettleRequest, ShredScratchpadRequest, StagePromptTraceRequest,
    SuperpositionRequest, TimeWindow, TopicBriefRequest, Vault, Visibility, WalkArrowsRequest,
    MAX_PROPOSED_BOT_NODES_PER_HOUR,
};

const KEY: [u8; 32] = [0x51; 32];
const ENTROPY: [u8; 32] = [0x37; 32];

fn mem_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn mem_vault_with_entropy(seed_byte: u8) -> Vault {
    Vault::open_in_memory_with_entropy(
        Key::from_bytes([seed_byte; 32]),
        RootEntropy::from_bytes([seed_byte.wrapping_add(0x11); 32]),
    )
    .expect("open in-memory v8 vault")
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn signed_attestation_jsonl_line(
    vault: &Vault,
    target_id: &str,
    standing: AttestationStanding,
    valid_until: Option<i64>,
    created_at: i64,
) -> String {
    let root_pk = vault.root_actor().expect("root actor").pubkey;
    let mut payload =
        unsigned_attestation_payload(target_id, &root_pk, standing, valid_until, created_at);
    let digest = domain_content_id(DOMAIN_ATTESTATION_V1, &payload);
    let id = hex::encode(digest);
    let sig = hex::encode(vault.sign_as_root(&digest).expect("sign attestation"));
    if let Value::Object(ref mut map) = payload {
        map.insert("id".into(), Value::String(id));
        map.insert("sig".into(), Value::String(sig));
    }
    canonicalize_jcs(&payload)
}

#[test]
fn routing_rejects_vault_key_env_and_never_echoes_secret_values() {
    let vault = mem_vault();

    let rejected_inputs = [
        "STET_VAULT_KEY_HEX",
        "STET_VAULT_KEY_FILE",
        "STET_VAULT_DB",
        "STET_IPC_SOCKET",
        "openai_api_key",
        "sk-proj-secret12345",
    ];

    for bad in rejected_inputs {
        let err = vault
            .set_model_routing(SetModelRoutingRequest {
                compile: Some(ModelRoleSlot {
                    route: Some("deepseek/deepseek-chat".into()),
                    endpoint: Some("https://api.deepseek.com/v1/chat/completions".into()),
                    api_key_env: Some(bad.into()),
                    enabled: Some(true),
                }),
                ..Default::default()
            })
            .expect_err(&format!("expected api_key_env `{bad}` to be rejected"));

        assert!(
            matches!(err, StoreError::InvalidInput(_)),
            "expected InvalidInput for `{bad}`, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            !msg.contains("sk-proj-secret12345"),
            "error leaked raw secret token: {msg}"
        );
        assert!(
            !msg.contains("STET_VAULT_KEY_HEX"),
            "error echoed internal secret env name: {msg}"
        );
        assert!(
            !msg.contains(bad),
            "error must not echo rejected input `{bad}`: {msg}"
        );
    }

    let ok = vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some("https://api.deepseek.com/v1/chat/completions".into()),
                api_key_env: Some("CUSTOM_LLM_API_KEY".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .expect("valid uppercase POSIX env var must be accepted");

    assert_eq!(
        ok.config.compile.api_key_env.as_deref(),
        Some("CUSTOM_LLM_API_KEY")
    );
    assert_eq!(
        ok.effective.compile.api_key_env.as_deref(),
        Some("CUSTOM_LLM_API_KEY")
    );
}

#[test]
fn propose_arrow_and_propose_node_eliminate_vault_only_oracle_and_prevent_public_suppression() {
    let vault = mem_vault();

    let p = vault
        .create_document(CreateDocumentRequest {
            text: "Public synthesis on protocol invariants.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let v = vault
        .create_document(CreateDocumentRequest {
            text: "Vault-only personal journal note.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let pr = vault
        .create_document(CreateDocumentRequest {
            text: "Discarded public draft later pruned.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault.prune_or_restore_node(&pr.id, false).unwrap();

    // Seed an existing human associative arrow `p -> v` so we also prove `propose_arrow_for_model`
    // fails closed BEFORE any idempotent-replay lookup (never confirming `v` exists).
    vault
        .create_arrow(CreateArrowRequest {
            source_id: p.id.clone(),
            target_id: v.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: Some("private human cross-link".into()),
            valid_from: None,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility(&p.id).unwrap(),
        Some(Visibility::Public)
    );

    let missing_id = "f".repeat(64);
    for (src, dst, label) in [
        (&p.id, &v.id, "p -> v (existing arrow)"),
        (&v.id, &p.id, "v -> p"),
        (&p.id, &pr.id, "p -> pr"),
        (&p.id, &missing_id, "p -> missing"),
    ] {
        let err = vault
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: src.clone(),
                    target_id: dst.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: "oracle probe".into(),
                },
                Some("claude-sonnet"),
            )
            .expect_err(&format!("{label} must be rejected"));
        assert!(
            matches!(err, StoreError::PostNotFound(_)),
            "{label} must fail with PostNotFound (never VaultOnly or Ok), got {err:?}"
        );
    }

    // `propose_node` citing `v` via `[stet_ref ...]` and `stet://...` succeeds silently without
    // wiring any citation arrow to `v` and without leaking `v`'s existence via `VaultOnly`.
    // Simultaneously, wiring a `Proposed` `Causal` arrow from the `Staged` bot node to `p` must
    // NOT suppress `p`'s effective visibility from `Public` down to `Staged`.
    let proposed = vault
        .propose_node(ProposeNodeRequest {
            kind: NodeKind::Block,
            content: format!(
                "[stet_ref doc_id={}]\nBot note referencing stet://{} alongside public work.",
                v.id, v.id
            ),
            parent_id: None,
            model: Some("claude-sonnet".into()),
            proposed_arrows: vec![ProposedNodeArrowInput {
                target_id: p.id.clone(),
                role: ArrowRole::Causal,
                arrow_type: ArrowType::RepliesTo,
                rationale: "follow-up synthesis on public node".into(),
            }],
        })
        .expect("propose_node with embedded vault_only ref must succeed silently");

    assert_eq!(proposed.node.visibility, Visibility::Staged);
    assert_eq!(proposed.node.author_role, AuthorRole::Bot);
    assert_eq!(proposed.proposed_arrows.len(), 1);
    assert_eq!(proposed.proposed_arrows[0].status, ArrowStatus::Proposed);

    let leaked_citation = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .any(|a| a.source_id == proposed.node.id && a.target_id == v.id);
    assert!(
        !leaked_citation,
        "bot propose_node must never wire citation arrows onto vault_only targets"
    );

    assert_eq!(
        vault.effective_visibility(&p.id).unwrap(),
        Some(Visibility::Public),
        "staged bot node with Proposed causal arrow must not suppress Public node to Staged"
    );
}

#[test]
fn propose_node_and_margin_card_enforce_global_cap_across_model_rotation() {
    let vault = mem_vault();

    let p = vault
        .create_document(CreateDocumentRequest {
            text: "Public anchor document for budget rotation tests.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // 1. Rotating distinct model names (`model-0`, `model-1`, ..., `model-25`) on `propose_node`
    //    must hit the global trailing-hour cap of `MAX_PROPOSED_BOT_NODES_PER_HOUR` (20).
    assert_eq!(MAX_PROPOSED_BOT_NODES_PER_HOUR, 20);
    for i in 0..MAX_PROPOSED_BOT_NODES_PER_HOUR {
        vault
            .propose_node(ProposeNodeRequest {
                kind: NodeKind::Block,
                content: format!("Distinct bot observation #{i} on protocol invariants."),
                parent_id: None,
                model: Some(format!("model-{i}")),
                proposed_arrows: vec![ProposedNodeArrowInput {
                    target_id: p.id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("rationale #{i}"),
                }],
            })
            .unwrap_or_else(|err| panic!("proposal {i} within global cap should succeed: {err:?}"));
    }

    for i in MAX_PROPOSED_BOT_NODES_PER_HOUR..=25 {
        let err = vault
            .propose_node(ProposeNodeRequest {
                kind: NodeKind::Block,
                content: format!("Overflow bot observation #{i} attempting rotation bypass."),
                parent_id: None,
                model: Some(format!("model-{i}")),
                proposed_arrows: vec![ProposedNodeArrowInput {
                    target_id: p.id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("overflow rationale #{i}"),
                }],
            })
            .expect_err(&format!("model-{i} must be blocked by global 20/hr cap"));
        assert!(
            matches!(
                err,
                McpToolError::OverBudget { open, max, .. }
                    if open == MAX_PROPOSED_BOT_NODES_PER_HOUR
                        && max == MAX_PROPOSED_BOT_NODES_PER_HOUR
            ),
            "expected OverBudget(20/20) for model-{i}, got {err:?}"
        );
    }

    // 2. Rotating distinct model names on `propose_margin_card_for_model` for the same node
    //    must hit the global open-proposal cap (`MAX_OPEN_PROPOSALS_PER_NODE`).
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: p.id.clone(),
            block_id: "b1".into(),
            kind: ProjectionKind::Paragraph,
            content: "Live draft paragraph awaiting review.".into(),
            head_hash: "head_b1".into(),
            updated_at: 2_500,
        })
        .unwrap();

    for i in 0..MAX_OPEN_PROPOSALS_PER_NODE {
        vault
            .propose_margin_card_for_model(
                NewMarginCardProposal {
                    node_id: p.id.clone(),
                    target_block_id: "b1".into(),
                    anchor_tx_id: 2_500,
                    action: MarginCardAction::Comment,
                    rationale: "distinct grounded critique".into(),
                    body: format!("Rotated margin card body #{i}"),
                },
                "stet-mcp",
                Some(&format!("card-model-{i}")),
            )
            .unwrap_or_else(|err| panic!("card {i} within cap should succeed: {err:?}"));
    }

    let overflow_card = vault
        .propose_margin_card_for_model(
            NewMarginCardProposal {
                node_id: p.id.clone(),
                target_block_id: "b1".into(),
                anchor_tx_id: 2_500,
                action: MarginCardAction::Comment,
                rationale: "overflow critique".into(),
                body: "Rotated margin card body overflow".into(),
            },
            "stet-mcp",
            Some("card-model-overflow"),
        )
        .expect_err("rotated model must hit global MAX_OPEN_PROPOSALS_PER_NODE cap");
    assert!(
        matches!(
            overflow_card,
            McpToolError::OverBudget { open, max, .. }
                if open == MAX_OPEN_PROPOSALS_PER_NODE && max == MAX_OPEN_PROPOSALS_PER_NODE
        ),
        "expected OverBudget({MAX_OPEN_PROPOSALS_PER_NODE}), got {overflow_card:?}"
    );
}

#[test]
fn vault_only_and_off_the_record_never_leak_into_dpo_export_burst_graph_or_memes() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // 1. `VaultOnly` essay + `VaultOnly` turn batch with `#secret-only-tag` must NOT mint public `#meme`s.
    let vo_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Private vault-only essay about #secret-only-tag and [[Confidential Hub]]."
                .into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Private Essay"})),
        })
        .unwrap();
    let vo_auto = vault.autowire_node(&vo_doc.id).unwrap();
    assert_eq!(vo_auto.minted_memes, 0);
    assert_eq!(vo_auto.created_arrows, 0);

    let (_, ingested_turns, _, _, batch_memes, batch_arrows) = vault
        .ingest_turns_batch_atomic(vec![PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Private turn discussing #secret-only-tag and #vault-only-turn-tag."
                    .into(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            },
            local_meta_json: "{}".into(),
            replies_to_prev_in_session: false,
            session_key: "priv_sess".into(),
        }])
        .unwrap();
    assert_eq!(ingested_turns, 1);
    assert_eq!(batch_memes, 0);
    assert_eq!(batch_arrows, 0);
    assert!(
        !vault
            .list_nodes()
            .unwrap()
            .into_iter()
            .any(|n| n.kind == NodeKind::Meme),
        "vault_only content must never mint public #meme hubs"
    );

    // 2. Off-the-Record scratchpad + staged OTR node + l2_burst snapshot + pruned node.
    let otr_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Off-the-record scratchpad secret text.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "OTR Draft"})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: otr_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b_otr".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Transient OTR draft paragraph never meant for ledger.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    let otr_out = vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: otr_doc.id.clone(),
            enabled: true,
        })
        .unwrap();
    assert!(otr_out.off_the_record);

    // Also create a `Staged` node whose `local_meta_json` directly carries `off_the_record: true`
    // so SQL export & burst_graph filters are verified independently of `vault_only`.
    let staged_otr = vault
        .create_document(CreateDocumentRequest {
            text: "Staged OTR marker text xyz_otr_leak_check.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"off_the_record": true})),
        })
        .unwrap();

    // Refuse settle_edition, settle_live_projections, mint_quote_span, and widening visibility on OTR.
    assert!(matches!(
        vault.settle_edition(SettleEditionRequest {
            doc_id: otr_doc.id.clone(),
            trace: None,
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.settle_live_projections(SettleRequest {
            doc_id: otr_doc.id.clone(),
            block_ids: vec![],
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.mint_quote_span(MintQuoteSpanRequest {
            doc_id: otr_doc.id.clone(),
            block_id: Some("b_otr".into()),
            span_start: None,
            span_end: None,
            quote_text: Some("Transient OTR".into()),
            anchor_tx_id: None,
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.set_visibility(&otr_doc.id, Visibility::Public),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.set_visibility(&staged_otr.id, Visibility::Public),
        Err(StoreError::InvalidInput(_))
    ));

    // Seed a Public document, an `l2_burst` snapshot, and a Pruned document.
    let pub_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Public baseline essay visible to export and burst_graph.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Public Baseline"})),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: String::new(),
            kind: NodeKind::Snapshot,
            author_pubkey: root_pk.clone(),
            parent_id: Some(pub_doc.id.clone()),
            span: None,
            content: "raw_l2_burst_keystroke_fragment_never_export".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: Some(
                json!({"snapshot_role": "l2_burst", "burst": {"burst_ord": 0}}).to_string(),
            ),
            created_at: 2_000,
        })
        .unwrap();
    let pruned_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Pruned public draft excluded_from_burst_graph.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault.prune_or_restore_node(&pruned_doc.id, false).unwrap();

    // `export_jsonl_with_options(true)` excludes OTR nodes, `vault_only` nodes, pruned nodes, and `l2_burst` snapshots.
    let exported = vault.export_jsonl_with_options(true).unwrap();
    assert!(exported.jsonl.contains(&pub_doc.id));
    assert!(!exported.jsonl.contains(&otr_doc.id));
    assert!(!exported.jsonl.contains(&staged_otr.id));
    assert!(!exported.jsonl.contains("xyz_otr_leak_check"));
    assert!(!exported.jsonl.contains(&vo_doc.id));
    assert!(!exported.jsonl.contains(&pruned_doc.id));
    assert!(!exported
        .jsonl
        .contains("raw_l2_burst_keystroke_fragment_never_export"));

    // `burst_graph` excludes OTR, `vault_only`, and `pruned` nodes (both global and doc-filtered).
    let bg_all = vault
        .burst_graph(BurstGraphRequest { doc_id: None })
        .unwrap();
    let all_block_ids: Vec<&str> = bg_all.block_nodes.iter().map(|n| n.id.as_str()).collect();
    assert!(all_block_ids.contains(&pub_doc.id.as_str()));
    assert!(!all_block_ids.contains(&otr_doc.id.as_str()));
    assert!(!all_block_ids.contains(&staged_otr.id.as_str()));
    assert!(!all_block_ids.contains(&vo_doc.id.as_str()));
    assert!(!all_block_ids.contains(&pruned_doc.id.as_str()));

    for hidden_id in [&otr_doc.id, &staged_otr.id, &vo_doc.id, &pruned_doc.id] {
        let bg_hidden = vault
            .burst_graph(BurstGraphRequest {
                doc_id: Some(hidden_id.clone()),
            })
            .unwrap();
        assert!(bg_hidden.block_nodes.is_empty());
        assert!(bg_hidden.burst_nodes.is_empty());
        assert!(bg_hidden.arrows.is_empty());
    }

    // 3. `prune_or_restore_node` on a `vault_only` sibling under a `Public` parent does NOT insert a `dpo_pairs` row.
    vault
        .insert_node(NewNode {
            id: "pub_sibling".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(pub_doc.id.clone()),
            span: None,
            content: "Public sibling block text.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 2_100,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "vo_sibling".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some(pub_doc.id.clone()),
            span: None,
            content: "Private vault_only sibling draft text that must never enter DPO.".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 2_101,
        })
        .unwrap();
    vault.prune_or_restore_node("vo_sibling", false).unwrap();
    assert!(
        vault.list_dpo_pairs().unwrap().is_empty(),
        "pruning a vault_only sibling must never harvest a dpo_pairs row"
    );

    // 4. `strip_stylometric_trace_meta` drops arbitrary unknown keys and keeps only allowlisted keys.
    let raw_meta = json!({
        "stet_profile": "core",
        "settled_from": {
            "edition": 4,
            "quoted": true,
            "doc_id": "sensitive_doc_id",
            "projection_updated_at": 1_700_000_000_000_i64
        },
        "custom_secret": "do-not-leak",
        "ip_address": "203.0.113.7",
        "trace": {
            "schema": "stet.trace.v1",
            "trace_root_hash": "a".repeat(64)
        },
        "session_id": "local-session-99",
        "host": "workstation-01"
    })
    .to_string();
    let stripped: Value = serde_json::from_str(&strip_stylometric_trace_meta(&raw_meta)).unwrap();
    assert_eq!(stripped["stet_profile"], json!("core"));
    assert_eq!(stripped["settled_from"]["edition"], json!(4));
    assert_eq!(stripped["settled_from"]["quoted"], json!(true));
    assert!(stripped["settled_from"].get("doc_id").is_none());
    assert!(stripped["settled_from"]
        .get("projection_updated_at")
        .is_none());
    assert!(stripped.get("custom_secret").is_none());
    assert!(stripped.get("ip_address").is_none());
    assert!(stripped.get("trace").is_none());
    assert!(stripped.get("session_id").is_none());
    assert!(stripped.get("host").is_none());
}

#[test]
fn settle_gate_self_exclusion_and_private_tag_hold() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // Private `vault_only` node mentioning `#inner-secret`.
    let priv_note = vault
        .create_document(CreateDocumentRequest {
            text: "Private diary entry anchored under #inner-secret.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault.autowire_node(&priv_note.id).unwrap();

    // `Staged` node with `publish_after` mentioning `#inner-secret`, explicitly autowired so it
    // mints the `#inner-secret` hub and gets a `tagged_with` arrow of its own. It MUST NOT count
    // as its own public witness!
    vault
        .insert_node(NewNode {
            id: "staged_due_node".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Staged draft accidentally echoing #inner-secret.".into(),
            visibility: Visibility::Staged,
            publish_after: Some(5_000),
            heads: vec![],
            meta_json: None,
            created_at: 4_000,
        })
        .unwrap();
    let auto_rep = vault.autowire_node("staged_due_node").unwrap();
    assert_eq!(auto_rep.minted_memes, 1);
    assert_eq!(auto_rep.created_arrows, 1);

    // `promote_due_staged_nodes` must hold `staged_due_node` in `Staged` with `vault_only_collision_hold`.
    let promoted = vault.promote_due_staged_nodes(Some(6_000)).unwrap();
    assert_eq!(
        promoted, 0,
        "autowired staged node must not self-witness #inner-secret to bypass private-tag hold"
    );
    let held = vault.node("staged_due_node").unwrap().unwrap();
    assert_eq!(held.visibility, Visibility::Staged);
    let held_local: Value = serde_json::from_str(&held.local_meta_json).unwrap();
    assert_eq!(held_local["vault_only_collision_hold"], json!(true));

    // `preview_settle_edition` on a `Staged` essay draft referencing `#inner-secret` also flags hold.
    let draft_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Staged Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Staged Essay"})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: draft_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b1".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Draft paragraph touching #inner-secret before publish.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let preview = vault
        .preview_settle_edition(PreviewSettleRequest {
            doc_id: draft_doc.id,
        })
        .unwrap();
    assert!(preview.blocking_public_hold);
    assert!(
        preview
            .vault_only_collisions
            .iter()
            .any(|c| c.anchor_label == "inner-secret"),
        "expected vault_only_collisions for inner-secret, got {:?}",
        preview.vault_only_collisions
    );

    // Explicit human override releases the hold on `staged_due_node`.
    vault
        .approve_public_promotion_override("staged_due_node")
        .unwrap();
    assert_eq!(vault.promote_due_staged_nodes(Some(6_000)).unwrap(), 1);
    assert_eq!(
        vault.node("staged_due_node").unwrap().unwrap().visibility,
        Visibility::Public
    );
}

#[test]
fn settle_edition_quoted_block_has_no_human_trace_and_resolves_external_provenance() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    let valid_trace = json!({
        "schema": "stet.trace.v1",
        "edit_span_ms": 14_000,
        "burst_count": 3,
        "revision_count": 1,
        "paste_ratio": 0.0,
        "trace_root_hash": "a".repeat(64),
    });

    // 1. Settle a Public essay containing a human paragraph, a Markdown blockquote, and an editable block.
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Map and Territory".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({"essay": true, "title": "Map and Territory"})),
        })
        .unwrap();
    let draft1 = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_human".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Epistemic territory separates original reasoning from citations."
                        .into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_quote".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "> The map is not the territory — Alfred Korzybski".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_target".into(),
                    ordinal: Some(2),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Initial human phrasing before inline edit.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();

    let ed1 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: Some(valid_trace.clone()),
        })
        .unwrap();

    let b_human_settled_id = ed1
        .minted_blocks
        .iter()
        .find(|b| b.block_id == "b_human")
        .unwrap()
        .node_id
        .clone();
    let b_quote_settled_id = ed1
        .minted_blocks
        .iter()
        .find(|b| b.block_id == "b_quote")
        .unwrap()
        .node_id
        .clone();

    let human_node = vault.node(&b_human_settled_id).unwrap().unwrap();
    let human_meta: Value = serde_json::from_str(&human_node.meta_json).unwrap();
    assert!(
        human_meta.get("trace").is_some(),
        "human prose block should retain trace commitment"
    );

    let quote_node = vault.node(&b_quote_settled_id).unwrap().unwrap();
    let quote_meta: Value = serde_json::from_str(&quote_node.meta_json).unwrap();
    assert!(
        quote_meta.get("trace").is_none(),
        "blockquote settled block must NOT receive human trace: {quote_meta}"
    );
    assert_eq!(quote_meta["settled_from"]["quoted"], json!(true));

    // 2. `cite_external_source` on a `VaultOnly` doc mints local `#meme`s and arrows with `root_pubkey`
    //    (never a bot key), and on a `Public` doc produces a JSON-object `external_source` that
    //    resolves as `external` (`traced == false`), never `human`.
    let vo_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Private reading notes.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let vo_cite =
        vault
            .cite_external_source(CiteExternalSourceRequest {
                doc_id: vo_doc.id.clone(),
                block_id: Some("b_vo_ext".into()),
                quote_text:
                    "Sovereign cryptography safeguards durable epistemology across institutions."
                        .into(),
                source_title: Some("Epistemic Infrastructure".into()),
                source_url: Some("https://example.org/epistemic".into()),
                author_label: Some("Ada Lovelace".into()),
                stance: Some("supports".into()),
            })
            .unwrap();
    assert_eq!(vo_cite.source_node.visibility, Visibility::VaultOnly);
    assert_eq!(vo_cite.source_node.author_pubkey, root_pk);
    assert!(
        !vo_cite.meme_node_ids.is_empty(),
        "vault_only citation must extract local concept memes"
    );
    for mid in &vo_cite.meme_node_ids {
        let meme_node = vault.node(mid).unwrap().unwrap();
        assert_eq!(meme_node.visibility, Visibility::VaultOnly);
        assert_eq!(
            meme_node.author_pubkey, root_pk,
            "vault_only cited #meme must be signed by root_pubkey, not a bot"
        );
    }
    let vo_tag_arrows: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.source_id == vo_cite.source_node.id && a.arrow_type == ArrowType::TaggedWith)
        .collect();
    assert!(!vo_tag_arrows.is_empty());
    for a in &vo_tag_arrows {
        assert_eq!(
            a.author_pubkey, root_pk,
            "vault_only citation tagged_with arrow must be signed by root_pubkey"
        );
    }

    let pub_cite = vault
        .cite_external_source(CiteExternalSourceRequest {
            doc_id: doc.id.clone(),
            block_id: Some("b_pub_ext".into()),
            quote_text: "Action requires a public realm of plurality and epistemic territory."
                .into(),
            source_title: Some("The Human Condition".into()),
            source_url: Some("https://example.org/human-condition".into()),
            author_label: Some("Hannah Arendt".into()),
            stance: Some("supports".into()),
        })
        .unwrap();
    let pub_cite_meta: Value = serde_json::from_str(&pub_cite.source_node.meta_json).unwrap();
    assert!(
        pub_cite_meta["external_source"].is_object(),
        "cite_external_source writes external_source as a JSON object"
    );

    // Wire both `b_quote_settled_id` and `pub_cite.source_node.id` as `quote_glosses` on a shared
    // `#epistemic territory` meme, then inspect `get_topic_brief` to verify `resolve_block_provenance`:
    // - `live_canon` includes `b_human_settled_id` (`human`, `traced == true`) and EXCLUDES both
    //   external blocks (`b_quote_settled_id` and `pub_cite.source_node.id`).
    // - `active_memes` resolves BOTH `quote_glosses` as `author_role == "external"`, `traced == false`
    //   and classifies the meme as `grounding == "external_only"`.
    let meme = vault
        .ensure_meme(EnsureMemeRequest {
            label: "epistemic territory".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    for src_id in [
        &b_human_settled_id,
        &b_quote_settled_id,
        &pub_cite.source_node.id,
    ] {
        vault
            .create_arrow(CreateArrowRequest {
                source_id: src_id.clone(),
                target_id: meme.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                rationale: None,
                valid_from: None,
            })
            .unwrap();
    }
    let glosses = vec![
        MemeQuoteGloss {
            block_id: b_quote_settled_id.clone(),
            essay: Some("Map and Territory".into()),
            authored_at: None,
            author_role: None,
            author_label: None,
            traced: None,
            provenance_source: None,
            quote: "> The map is not the territory — Alfred Korzybski".into(),
            translation: "External blockquote distinguishing map from territory.".into(),
        },
        MemeQuoteGloss {
            block_id: pub_cite.source_node.id.clone(),
            essay: Some("Map and Territory".into()),
            authored_at: None,
            author_role: None,
            author_label: None,
            traced: None,
            provenance_source: None,
            quote: pub_cite.source_node.content.clone(),
            translation: "External citation from Hannah Arendt.".into(),
        },
    ];
    vault
        .update_local_meta(
            &meme.id,
            json!({
                "definition": "Distinction between original speech and external citations.",
                "quote_glosses": glosses,
            }),
        )
        .unwrap();

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "epistemic territory".into(),
            slice_id: None,
            peer_slice_id: None,
            lens: None,
            as_of: Some(now_ms() + 10_000),
            max_canon: Some(10),
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(
        brief
            .live_canon
            .iter()
            .any(|c| c.node_id == b_human_settled_id
                && c.provenance_role.as_deref() == Some("human")
                && c.traced),
        "traced human block must appear in live_canon: {:?}",
        brief.live_canon
    );
    assert!(
        !brief
            .live_canon
            .iter()
            .any(|c| c.node_id == b_quote_settled_id || c.node_id == pub_cite.source_node.id),
        "external blockquote and cited source must never enter human live_canon"
    );
    let brief_meme = brief
        .active_memes
        .iter()
        .find(|m| m.meme_id == meme.id)
        .expect("epistemic territory meme must appear in brief.active_memes");
    assert_eq!(brief_meme.grounding, "external_only");

    let q_gloss = brief_meme
        .quote_glosses
        .iter()
        .find(|g| g.block_id == b_quote_settled_id)
        .expect("blockquote gloss present");
    assert_eq!(q_gloss.author_role.as_deref(), Some("external"));
    assert_eq!(q_gloss.traced, Some(false));

    let ext_gloss = brief_meme
        .quote_glosses
        .iter()
        .find(|g| g.block_id == pub_cite.source_node.id)
        .expect("cited external source gloss present");
    assert_eq!(ext_gloss.author_role.as_deref(), Some("external"));
    assert_eq!(ext_gloss.author_label.as_deref(), Some("Hannah Arendt"));
    assert_eq!(ext_gloss.traced, Some(false));

    // 3. Accepting an `INLINE_EDIT` margin card via `resolve_margin_card` marks the target block in
    //    `agent_blocks`, so subsequent `settle_edition` omits human trace and attributes it as
    //    `AuthorRole::HumanAcceptedAi`.
    let card_out = vault
        .propose_margin_card_for_model(
            NewMarginCardProposal {
                node_id: doc.id.clone(),
                target_block_id: "b_target".into(),
                anchor_tx_id: draft1.updated_at,
                action: MarginCardAction::InlineEdit,
                rationale: "sharpen sentence clarity".into(),
                body: "AI-sharpened sentence accepted by human operator.".into(),
            },
            "stet-mcp",
            Some("claude-sonnet"),
        )
        .unwrap();

    let resolved = vault
        .resolve_margin_card(ResolveMarginCardRequest {
            card_id: card_out.card.card_id,
            decision: MarginCardDecision::Accept,
            modified_text: None,
        })
        .unwrap();
    assert_eq!(resolved.card.status, "accepted");

    let doc_after_accept = vault.node(&doc.id).unwrap().unwrap();
    let doc_local: Value = serde_json::from_str(&doc_after_accept.local_meta_json).unwrap();
    let agent_blocks = doc_local["agent_blocks"]
        .as_array()
        .expect("agent_blocks array must be populated on INLINE_EDIT accept");
    assert!(agent_blocks.iter().any(|v| v == "b_target"));

    let ed2 = vault
        .settle_edition(SettleEditionRequest {
            doc_id: doc.id,
            trace: Some(valid_trace),
        })
        .unwrap();
    let edited_settled = ed2
        .minted_blocks
        .iter()
        .find(|b| b.block_id == "b_target")
        .expect("b_target must mint a new settled block in edition 2");
    let edited_node = vault.node(&edited_settled.node_id).unwrap().unwrap();
    assert_eq!(edited_node.author_role, AuthorRole::HumanAcceptedAi);
    assert_ne!(edited_node.author_pubkey, root_pk);
    let edited_meta: Value = serde_json::from_str(&edited_node.meta_json).unwrap();
    assert!(
        edited_meta.get("trace").is_none(),
        "accepted INLINE_EDIT block must omit human trace: {edited_meta}"
    );
    assert_eq!(edited_meta["settled_from"]["origin"], json!("agent"));
}

#[test]
fn save_essay_draft_refuses_shredded_preserves_automerge_on_block0_change_and_clears_empty() {
    let vault = mem_vault();

    // 1. Shredding a scratchpad then calling `save_essay_draft` returns `Err`.
    let shred_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Ephemeral scratchpad".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true})),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: shred_doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b0".into(),
                ordinal: Some(0),
                kind: Some(ProjectionKind::Paragraph),
                content: "Draft text to be shredded.".into(),
            }],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    let shred_out = vault
        .shred_scratchpad(ShredScratchpadRequest {
            doc_id: shred_doc.id.clone(),
        })
        .unwrap();
    assert!(shred_out.shredded);

    let save_after_shred = vault.save_essay_draft(SaveEssayDraftRequest {
        doc_id: shred_doc.id,
        blocks: vec![EssayDraftBlockInput {
            block_id: "b_new".into(),
            ordinal: Some(0),
            kind: Some(ProjectionKind::Paragraph),
            content: "Attempted resurrection.".into(),
        }],
        head_hash: None,
        automerge_doc_base64: None,
        local_meta: None,
    });
    assert!(
        matches!(save_after_shred, Err(StoreError::InvalidInput(_))),
        "save_essay_draft must refuse shredded scratchpad, got {save_after_shred:?}"
    );

    // 2. Saving with `automerge_doc`, then saving without `automerge_doc` while removing/renaming
    //    block 0 preserves the `automerge_doc` blob on the new first block.
    let am_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Automerge Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({"essay": true})),
        })
        .unwrap();
    let am_b64 = "AQIDBAUGBwg=";
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: am_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b0_old".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Original opening block.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b1".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Second block.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: Some(am_b64.into()),
            local_meta: None,
        })
        .unwrap();
    assert_eq!(
        vault
            .load_essay_automerge(LoadEssayAutomergeRequest {
                doc_id: am_doc.id.clone(),
            })
            .unwrap()
            .automerge_doc_base64
            .as_deref(),
        Some(am_b64)
    );

    // Remove/rename `b0_old` -> new block 0 is `b0_renamed`, passing `automerge_doc_base64: None`.
    let renamed = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: am_doc.id.clone(),
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b0_renamed".into(),
                    ordinal: Some(0),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Replacement opening block.".into(),
                },
                EssayDraftBlockInput {
                    block_id: "b2".into(),
                    ordinal: Some(1),
                    kind: Some(ProjectionKind::Paragraph),
                    content: "Fresh second block.".into(),
                },
            ],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    assert_eq!(renamed.blocks.len(), 2);
    assert_eq!(renamed.blocks[0].block_id, "b0_renamed");
    assert_eq!(
        vault
            .load_essay_automerge(LoadEssayAutomergeRequest {
                doc_id: am_doc.id.clone(),
            })
            .unwrap()
            .automerge_doc_base64
            .as_deref(),
        Some(am_b64),
        "automerge_doc blob must survive removing/renaming block 0"
    );

    // 3. Calling `save_essay_draft` with empty `blocks: vec![]` clears `live_projections`.
    let cleared = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: am_doc.id.clone(),
            blocks: vec![],
            head_hash: None,
            automerge_doc_base64: None,
            local_meta: None,
        })
        .unwrap();
    assert!(cleared.blocks.is_empty());
    assert!(
        !vault
            .list_live_projections()
            .unwrap()
            .into_iter()
            .any(|p| p.doc_id == am_doc.id),
        "empty save_essay_draft must clear all live_projections for doc_id"
    );
}

#[test]
fn paste_ratio_enforced_across_all_branches_in_prompt_and_sensor_trace() {
    let vault = mem_vault();

    // 1. `stage_prompt_trace` with high paste ratio (> 0.50) PLUS typed_bytes >= 160,
    //    deleted_chars >= 20, undo_count >= 1, and high_friction_bursts >= 1 must NOT stage.
    let mut high_paste_events = vec![
        json!({
            "seq": 1,
            "node_id": "p0",
            "hw_ts_us": 1_000_000,
            "kind": "beforeinput",
            "payload": {
                "input_type": "insertText",
                "data": "t".repeat(170)
            }
        }),
        json!({
            "seq": 2,
            "node_id": "p0",
            "hw_ts_us": 1_100_000,
            "kind": "paste",
            "payload": {
                "byte_length": 230,
                "line_count": 1
            }
        }),
    ];
    for step in 0..15_u64 {
        high_paste_events.push(json!({
            "seq": 3 + step,
            "node_id": "p0",
            "hw_ts_us": 1_200_000 + step * 50_000,
            "kind": "beforeinput",
            "payload": {
                "input_type": "deleteContentBackward",
                "range": {
                    "anchor": { "node_id": "p0", "offset": 0 },
                    "head": { "node_id": "p0", "offset": 15 }
                }
            }
        }));
    }
    high_paste_events.push(json!({
        "seq": 99,
        "node_id": "p0",
        "hw_ts_us": 2_000_000,
        "kind": "undo",
        "payload": {}
    }));

    let rejected_prompt = vault
        .stage_prompt_trace(StagePromptTraceRequest {
            draft_id: Some("d_reject".into()),
            prompt_text: "Mostly pasted prompt with edits and undo.".into(),
            events: high_paste_events,
            batches: vec![],
        })
        .unwrap();
    assert!(rejected_prompt.paste_ratio > 0.50);
    assert!(rejected_prompt.deleted_chars >= 20);
    assert!(rejected_prompt.undo_count >= 1);
    assert!(rejected_prompt.high_friction_bursts >= 1);
    assert!(!rejected_prompt.qualifies_for_trace);
    assert!(!rejected_prompt.staged);
    assert!(rejected_prompt.trace_commitment.is_none());

    // 2. Mixed typed + pasted input below threshold (180 typed + 60 pasted => paste_ratio = 0.25)
    //    stages cleanly with accurate `commitment.paste_ratio` (> 0.0) and valid Merkle root.
    let mut mixed_prompt_events = Vec::new();
    for i in 0..6_u64 {
        mixed_prompt_events.push(json!({
            "seq": i + 1,
            "node_id": "p1",
            "hw_ts_us": 1_000_000 + i * 120_000,
            "kind": "beforeinput",
            "payload": {
                "input_type": "insertText",
                "data": "w".repeat(30)
            }
        }));
    }
    mixed_prompt_events.push(json!({
        "seq": 7,
        "node_id": "p1",
        "hw_ts_us": 1_900_000,
        "kind": "paste",
        "payload": {
            "byte_length": 60,
            "line_count": 1
        }
    }));

    let staged_prompt = vault
        .stage_prompt_trace(StagePromptTraceRequest {
            draft_id: Some("d_mixed".into()),
            prompt_text: "Carefully authored prompt with a brief quoted snippet.".into(),
            events: mixed_prompt_events,
            batches: vec![],
        })
        .unwrap();
    assert!(staged_prompt.staged);
    assert!(staged_prompt.qualifies_for_trace);
    assert!((staged_prompt.paste_ratio - 0.25).abs() < 1e-4);
    let prompt_commitment = staged_prompt
        .trace_commitment
        .expect("mixed prompt below threshold must produce TraceCommitment");
    assert!(prompt_commitment.is_valid());
    assert!(prompt_commitment.paste_ratio > 0.0);
    assert!(
        (prompt_commitment.paste_ratio - 0.25).abs() < 1e-4,
        "expected commitment.paste_ratio ~0.25, got {}",
        prompt_commitment.paste_ratio
    );

    // 3. `evaluate_sensor_burst` with high paste ratio (> 0.50) PLUS deleted_chars > 0 and
    //    undo_count > 0 must NOT qualify.
    let sensor_rejected = evaluate_sensor_burst(
        "antigravity",
        10_000,
        &[
            SensorKeyEvent {
                t_us: 1_000_000,
                kind: SensorKeyKind::Insert,
                chars: 20,
                app: "Antigravity".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_100_000,
                kind: SensorKeyKind::Paste,
                chars: 60,
                app: "Antigravity".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_200_000,
                kind: SensorKeyKind::Delete,
                chars: 10,
                app: "Antigravity".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_300_000,
                kind: SensorKeyKind::Undo,
                chars: 1,
                app: "Antigravity".into(),
                slot: None,
            },
        ],
    )
    .unwrap();
    assert!(sensor_rejected.paste_ratio > 0.50);
    assert_eq!(sensor_rejected.deleted_chars, 10);
    assert_eq!(sensor_rejected.undo_count, 1);
    assert!(sensor_rejected.high_friction_bursts >= 1);
    assert!(!sensor_rejected.qualifies_for_trace);
    assert!(sensor_rejected.trace_commitment.is_none());

    // 4. `evaluate_sensor_burst` with mixed typed + pasted below threshold (30 typed + 10 pasted => 0.25).
    let sensor_mixed = evaluate_sensor_burst(
        "antigravity",
        20_000,
        &[
            SensorKeyEvent {
                t_us: 1_000_000,
                kind: SensorKeyKind::Insert,
                chars: 30,
                app: "Antigravity".into(),
                slot: None,
            },
            SensorKeyEvent {
                t_us: 1_150_000,
                kind: SensorKeyKind::Paste,
                chars: 10,
                app: "Antigravity".into(),
                slot: None,
            },
        ],
    )
    .unwrap();
    assert!(sensor_mixed.qualifies_for_trace);
    assert!((sensor_mixed.paste_ratio - 0.25).abs() < 1e-4);
    let sensor_commitment = sensor_mixed
        .trace_commitment
        .expect("mixed sensor burst below threshold must produce TraceCommitment");
    assert!(sensor_commitment.is_valid());
    assert!(
        (sensor_commitment.paste_ratio - 0.25).abs() < 1e-4,
        "expected sensor commitment.paste_ratio == 10/(30+10) == 0.25, got {}",
        sensor_commitment.paste_ratio
    );
}

#[test]
fn backup_and_restore_safety_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let live_db = dir.path().join("live.db");
    let vault = Vault::open_with_entropy(
        &live_db,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();

    vault
        .create_document(CreateDocumentRequest {
            text: "First backed-up document.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // 1. Refuse backing up onto the live database path itself.
    let self_backup = vault.backup_encrypted_snapshot(BackupVaultRequest {
        dest_path: live_db.display().to_string(),
        overwrite: true,
    });
    assert!(
        matches!(self_backup, Err(StoreError::InvalidInput(_))),
        "backup onto live db path must be refused, got {self_backup:?}"
    );

    // 2. Backup to a fresh path, then atomically overwrite the existing backup with updated content.
    let backup_path = dir.path().join("snap.db");
    let first_backup = vault
        .backup_encrypted_snapshot(BackupVaultRequest {
            dest_path: backup_path.display().to_string(),
            overwrite: false,
        })
        .unwrap();
    assert_eq!(first_backup.manifest.schema, "stet.backup.manifest.v1");

    let no_overwrite = vault.backup_encrypted_snapshot(BackupVaultRequest {
        dest_path: backup_path.display().to_string(),
        overwrite: false,
    });
    assert!(matches!(no_overwrite, Err(StoreError::InvalidInput(_))));

    vault
        .create_document(CreateDocumentRequest {
            text: "Second backed-up document before atomic overwrite.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let second_backup = vault
        .backup_encrypted_snapshot(BackupVaultRequest {
            dest_path: backup_path.display().to_string(),
            overwrite: true,
        })
        .unwrap();
    assert_eq!(
        second_backup.manifest.node_count,
        first_backup.manifest.node_count + 1
    );
    let manifest_raw = fs::read_to_string(&second_backup.manifest_path).unwrap();
    let parsed_manifest: BackupManifest = serde_json::from_str(&manifest_raw).unwrap();
    assert_eq!(parsed_manifest, second_backup.manifest);

    // 3. `restore_encrypted_snapshot` leaves the snapshot file's bytes and SHA-256 completely
    //    unchanged across two consecutive restores, even when the snapshot is `0400` read-only.
    let orig_bytes = fs::read(&backup_path).unwrap();
    let orig_sha = sha256_hex_bytes(&orig_bytes);
    assert_eq!(orig_sha, second_backup.manifest.sha256);

    fs::set_permissions(&backup_path, fs::Permissions::from_mode(0o400)).unwrap();

    let restore_target_1 = dir.path().join("r1").join("vault.db");
    let restore_target_2 = dir.path().join("r2").join("vault.db");
    let r1 =
        restore_encrypted_snapshot(&backup_path, &restore_target_1, Key::from_bytes(KEY), false)
            .unwrap();
    let r2 =
        restore_encrypted_snapshot(&backup_path, &restore_target_2, Key::from_bytes(KEY), false)
            .unwrap();
    assert_eq!(r1.sha256, orig_sha);
    assert_eq!(r2.sha256, orig_sha);
    assert_eq!(r1.node_count, second_backup.manifest.node_count);
    assert_eq!(r2.node_count, second_backup.manifest.node_count);

    let after_bytes = fs::read(&backup_path).unwrap();
    assert_eq!(after_bytes, orig_bytes, "snapshot bytes must be untouched");
    assert_eq!(sha256_hex_bytes(&after_bytes), orig_sha);

    // 4. `restore_encrypted_snapshot` refuses if a live listener is bound on `<target_dir>/vault.sock`.
    let sock_dir = dir.path().join("s");
    fs::create_dir_all(&sock_dir).unwrap();
    let _listener = UnixListener::bind(sock_dir.join("vault.sock")).unwrap();
    let blocked_restore = restore_encrypted_snapshot(
        &backup_path,
        &sock_dir.join("vault.db"),
        Key::from_bytes(KEY),
        true,
    );
    assert!(
        matches!(blocked_restore, Err(StoreError::InvalidInput(_))),
        "restore while vault.sock has live listener must be refused, got {blocked_restore:?}"
    );

    vault.close().unwrap();
}

#[test]
fn align_memes_skips_vault_only_and_handles_three_way_fold_without_stranding() {
    // Part A: 3-way transitive fold (`m_c -> m_b` then `m_b -> m_a`), vault_only exclusion,
    // bot-signed rehomed `Proposed` arrows, and same-millisecond `valid_until > valid_from`.
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet:autowire")
        .unwrap();

    let base_t = now_ms();

    // Order memes by `created_at` so `(m_b, m_c)` executes FIRST (`m_c -> m_b`), then `(m_b, m_a)`
    // executes SECOND (`m_b -> m_a`), exercising true 3-way transitive alias repointing & tag rehoming.
    for (id, label, vis, ts) in [
        ("m_b", "causal trace", Visibility::Public, base_t),
        ("m_c", "causal traces", Visibility::Public, base_t + 1),
        ("m_a", "causal-trace", Visibility::Public, base_t + 2),
        ("m_priv", "causal-traces", Visibility::VaultOnly, base_t + 3),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Meme,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: label.into(),
                visibility: vis,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: ts,
            })
            .unwrap();
    }

    for (id, vis, ts) in [
        ("doc_a1", Visibility::Public, base_t),
        ("doc_a2", Visibility::Public, base_t),
        ("doc_b1", Visibility::Public, base_t),
        ("doc_b2", Visibility::Public, base_t),
        ("doc_c1", Visibility::Public, base_t),
        ("priv_doc", Visibility::VaultOnly, base_t),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: format!("Content for {id}"),
                visibility: vis,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: ts,
            })
            .unwrap();
    }

    // `m_a`: 2 canon tags (wins final hub rank); `m_b`: 1 canon + 1 proposed bot + 1 vault_only;
    // `m_c`: 1 proposed bot tag. Use `base_t` (same ms as `now_ms()`) for `valid_from`/`created_at`.
    for (aid, src, dst, author, status) in [
        ("tag_a1", "doc_a1", "m_a", &root_pk, ArrowStatus::Canon),
        ("tag_a2", "doc_a2", "m_a", &root_pk, ArrowStatus::Canon),
        ("tag_b1", "doc_b1", "m_b", &root_pk, ArrowStatus::Canon),
        (
            "tag_b2",
            "doc_b2",
            "m_b",
            &bot.pubkey,
            ArrowStatus::Proposed,
        ),
        (
            "tag_c1",
            "doc_c1",
            "m_c",
            &bot.pubkey,
            ArrowStatus::Proposed,
        ),
        ("tag_priv", "priv_doc", "m_b", &root_pk, ArrowStatus::Canon),
    ] {
        vault
            .insert_arrow(NewArrow {
                id: aid.into(),
                source_id: src.into(),
                target_id: dst.into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: author.clone(),
                status,
                rationale: Some("seed tag".into()),
                meta_json: None,
                valid_from: base_t,
                valid_until: None,
                created_at: base_t,
            })
            .unwrap();
    }

    let outcome = vault
        .align_memes(AlignMemesRequest {
            similarity_threshold: Some(0.68),
            noise_min_age_ms: None,
            auto_fold: Some(true),
            dry_run: false,
        })
        .unwrap();

    // `m_priv` (VaultOnly) must never be scanned or folded.
    assert!(
        !outcome
            .aligned_pairs
            .iter()
            .any(|p| p.duplicate_meme_id == "m_priv" || p.canonical_meme_id == "m_priv"),
        "align_memes must skip vault_only memes"
    );

    let arrows = vault.list_arrows().unwrap();

    // Every retired arrow must strictly satisfy `valid_until > valid_from` (same-ms safety).
    for a in &arrows {
        if let Some(vu) = a.valid_until {
            assert!(
                vu > a.valid_from,
                "retired arrow {} has valid_until ({vu}) <= valid_from ({})",
                a.id,
                a.valid_from
            );
        }
    }

    // 3-way fold must compress aliases without stranding `m_c` on intermediate duplicate `m_b`.
    let active_aliases_for_c: Vec<&str> = arrows
        .iter()
        .filter(|a| {
            a.source_id == "m_c"
                && a.arrow_type == ArrowType::Aliases
                && a.status != ArrowStatus::Pruned
                && a.valid_until.is_none()
        })
        .map(|a| a.target_id.as_str())
        .collect();
    assert_eq!(
        active_aliases_for_c,
        vec!["m_a"],
        "m_c must alias directly to final canonical hub m_a without stranding on m_b"
    );

    let active_aliases_for_b: Vec<&str> = arrows
        .iter()
        .filter(|a| {
            a.source_id == "m_b"
                && a.arrow_type == ArrowType::Aliases
                && a.status != ArrowStatus::Pruned
                && a.valid_until.is_none()
        })
        .map(|a| a.target_id.as_str())
        .collect();
    assert_eq!(active_aliases_for_b, vec!["m_a"]);

    // `doc_b1`, `doc_b2`, and `doc_c1` must all be rehomed onto `m_a`, and rehomed `Proposed` tags
    // must be signed by a derived bot key (never `root_pubkey`).
    for src in ["doc_b2", "doc_c1"] {
        let rehomed = arrows
            .iter()
            .find(|a| {
                a.source_id == src
                    && a.target_id == "m_a"
                    && a.arrow_type == ArrowType::TaggedWith
                    && a.valid_until.is_none()
            })
            .unwrap_or_else(|| panic!("expected rehomed tag {src} -> m_a"));
        assert_eq!(rehomed.status, ArrowStatus::Proposed);
        assert_ne!(
            rehomed.author_pubkey, root_pk,
            "rehomed Proposed arrow must never be signed with root_pubkey"
        );
        let actor = vault.actor(&rehomed.author_pubkey).unwrap().unwrap();
        assert_eq!(actor.author_role, AuthorRole::Bot);
    }

    // `vault_only` tag `priv_doc -> m_b` must remain completely untouched and never rehomed to `m_a`.
    let priv_tag = arrows.iter().find(|a| a.id == "tag_priv").unwrap();
    assert!(
        priv_tag.valid_until.is_none(),
        "align_memes must not retire vault_only incoming tag"
    );
    assert!(
        !arrows
            .iter()
            .any(|a| a.source_id == "priv_doc" && a.target_id == "m_a"),
        "align_memes must not rehome vault_only tag onto public canonical hub"
    );

    // Part B: With `auto_fold: Some(false)`, `Proposed` alias arrows are signed by a bot key.
    let vault_prop = mem_vault();
    let root_prop = vault_prop.root_actor().unwrap().pubkey;
    vault_prop
        .ensure_meme(EnsureMemeRequest {
            label: "latent space".into(),
            by_human: true,
            formula: None,
        })
        .unwrap();
    vault_prop
        .ensure_meme(EnsureMemeRequest {
            label: "latent-spaces".into(),
            by_human: true,
            formula: None,
        })
        .unwrap();

    let prop_out = vault_prop
        .align_memes(AlignMemesRequest {
            similarity_threshold: Some(0.68),
            noise_min_age_ms: None,
            auto_fold: Some(false),
            dry_run: false,
        })
        .unwrap();
    assert_eq!(prop_out.aligned_pairs.len(), 1);
    let alias_id = prop_out.aligned_pairs[0]
        .alias_arrow_id
        .as_ref()
        .expect("alias arrow created");
    let alias_arrow = vault_prop.arrow(alias_id).unwrap().unwrap();
    assert_eq!(alias_arrow.status, ArrowStatus::Proposed);
    assert_ne!(
        alias_arrow.author_pubkey, root_prop,
        "Proposed alias arrow must be signed by a derived bot key, not root_pubkey"
    );
    assert_eq!(
        vault_prop
            .actor(&alias_arrow.author_pubkey)
            .unwrap()
            .unwrap()
            .author_role,
        AuthorRole::Bot
    );
}

#[test]
fn peer_import_and_superposition_enforce_delegation_and_attestation_standing() {
    let local = mem_vault_with_entropy(0x10);
    let peer_a = mem_vault_with_entropy(0x20);
    let peer_b = mem_vault_with_entropy(0x30);
    let peer_c = mem_vault_with_entropy(0x40);

    // Seed local solo node at t = 1_000.
    let local_root = local.root_actor().unwrap().pubkey;
    local
        .insert_node(NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: local_root,
            parent_id: None,
            span: None,
            content: "Local solo note at baseline.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();

    // Seed peer_a with two public nodes + one bot-proposed arrow (so export includes a Delegation).
    let pa_1 = peer_a
        .create_document(CreateDocumentRequest {
            text: "Peer A thesis one.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let pa_2 = peer_a
        .create_document(CreateDocumentRequest {
            text: "Peer A thesis two.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    peer_a
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: pa_1.id,
                target_id: pa_2.id,
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "peer bot support link".into(),
            },
            Some("peer-bot"),
        )
        .unwrap();
    let peer_a_export = peer_a.export_jsonl().unwrap();

    // 1. Strip the `delegation` line -> `import_peer_jsonl` MUST reject the undelegated bot arrow.
    let without_delegation: String = peer_a_export
        .jsonl
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("record").and_then(Value::as_str).map(str::to_owned))
                .as_deref()
                != Some("delegation")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let undelegated_err = local.import_peer_jsonl("peer-undelegated", &without_delegation);
    assert!(
        matches!(undelegated_err, Err(StoreError::InvalidInput(_))),
        "undelegated bot/derived arrow must be rejected, got {undelegated_err:?}"
    );

    // 2. Import valid peer_a stream into `peer-alpha`, then verify a second unlinked root pubkey
    //    (`peer_b`) is rejected for the same `slice_id`.
    let imp_a = local
        .import_peer_jsonl("peer-alpha", &peer_a_export.jsonl)
        .unwrap();
    assert_eq!(imp_a.imported_delegations, 1);
    assert_eq!(imp_a.imported_arrows, 1);

    peer_b
        .create_document(CreateDocumentRequest {
            text: "Peer B unrelated root claim.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let peer_b_export = peer_b.export_jsonl().unwrap();
    let mixed_root_err = local.import_peer_jsonl("peer-alpha", &peer_b_export.jsonl);
    assert!(
        matches!(mixed_root_err, Err(StoreError::InvalidInput(_))),
        "second unlinked root pubkey in same slice_id must be rejected, got {mixed_root_err:?}"
    );

    // 3. Chronological `Attestation` replay + `time_window.until` on `peer-chronology`:
    //    - `n_restored`: pruned at t=2_000, restored to canon at t=3_000.
    //    - `n_pruned`:   canon at t=2_000, pruned at t=4_000.
    let pc_root = peer_c.root_actor().unwrap().pubkey;
    let restored_text = "Peer C claim pruned at 2000 then restored at 3000.";
    let pruned_text = "Peer C claim canon at 2000 then pruned at 4000.";
    for text in [restored_text, pruned_text] {
        peer_c
            .insert_node(NewNode {
                id: String::new(),
                kind: NodeKind::Block,
                author_pubkey: pc_root.clone(),
                parent_id: None,
                span: None,
                content: text.into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            })
            .unwrap();
    }
    let pc_nodes = peer_c.list_nodes().unwrap();
    let n_restored_id = pc_nodes
        .iter()
        .find(|n| n.content == restored_text)
        .unwrap()
        .id
        .clone();
    let n_pruned_id = pc_nodes
        .iter()
        .find(|n| n.content == pruned_text)
        .unwrap()
        .id
        .clone();

    let pc_base = peer_c.export_jsonl().unwrap();
    let att_lines = [
        signed_attestation_jsonl_line(
            &peer_c,
            &n_restored_id,
            AttestationStanding::Pruned,
            None,
            2_000,
        ),
        signed_attestation_jsonl_line(
            &peer_c,
            &n_restored_id,
            AttestationStanding::Canon,
            None,
            3_000,
        ),
        signed_attestation_jsonl_line(
            &peer_c,
            &n_pruned_id,
            AttestationStanding::Canon,
            None,
            2_000,
        ),
        signed_attestation_jsonl_line(
            &peer_c,
            &n_pruned_id,
            AttestationStanding::Pruned,
            None,
            4_000,
        ),
    ];
    let combined_pc_jsonl = format!("{}\n{}", pc_base.jsonl, att_lines.join("\n"));
    let imp_c = local
        .import_peer_jsonl("peer-chronology", &combined_pc_jsonl)
        .unwrap();
    assert_eq!(imp_c.imported_nodes, 2);
    assert_eq!(imp_c.imported_attestations, 4);

    // At t = 2_500: `n_restored` is pruned (hidden), `n_pruned` is canon (visible).
    let sup_2500 = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-chronology".into()),
            seed_meme: None,
            time_window: Some(TimeWindow {
                since: Some(0),
                until: Some(2_500),
            }),
        })
        .unwrap();
    assert!(!sup_2500.only_b.nodes.contains(&n_restored_id));
    assert!(sup_2500.only_b.nodes.contains(&n_pruned_id));

    // At t = 3_500: `n_restored` is restored by t=3_000 canon, AND `n_pruned` is STILL visible
    // because its future pruning at t=4_000 is after `time_window.until`!
    let sup_3500 = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-chronology".into()),
            seed_meme: None,
            time_window: Some(TimeWindow {
                since: Some(0),
                until: Some(3_500),
            }),
        })
        .unwrap();
    assert!(
        sup_3500.only_b.nodes.contains(&n_restored_id),
        "later canon attestation at 3_000 must restore earlier pruned standing"
    );
    assert!(
        sup_3500.only_b.nodes.contains(&n_pruned_id),
        "future pruning at 4_000 must not hide historical node at until=3_500"
    );

    // At t = 5_000: `n_restored` remains visible, `n_pruned` is hidden by t=4_000 pruned.
    let sup_5000 = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-chronology".into()),
            seed_meme: None,
            time_window: Some(TimeWindow {
                since: Some(0),
                until: Some(5_000),
            }),
        })
        .unwrap();
    assert!(sup_5000.only_b.nodes.contains(&n_restored_id));
    assert!(
        !sup_5000.only_b.nodes.contains(&n_pruned_id),
        "later pruned attestation at 4_000 must hide earlier canon standing"
    );
}

#[test]
fn attest_arrow_rejects_cycle_and_preserves_valid_until_and_embedding_model_normalizes() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet:cycle-tester")
        .unwrap();

    for id in ["node_a", "node_b"] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: format!("Cycle check content {id}"),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            })
            .unwrap();
    }

    // 1. Canonizing a causal/structural arrow that would create a cycle returns `EdgeConflict`.
    vault
        .insert_arrow(NewArrow {
            id: "arr_a_to_b".into(),
            source_id: "node_a".into(),
            target_id: "node_b".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("initial proposed causal edge".into()),
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    // Prune `arr_a_to_b`, add active reverse edge `node_b -> node_a`, then attempt to canonize `arr_a_to_b`.
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: "arr_a_to_b".into(),
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_b_to_a".into(),
            source_id: "node_b".into(),
            target_id: "node_a".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("canon reverse causal edge".into()),
            meta_json: None,
            valid_from: 1_100,
            valid_until: None,
            created_at: 1_100,
        })
        .unwrap();
    let cycle_err = vault.attest_arrow(AttestArrowRequest {
        arrow_id: "arr_a_to_b".into(),
        standing: AttestationStanding::Canon,
        valid_until: None,
    });
    assert!(
        matches!(cycle_err, Err(StoreError::EdgeConflict(_))),
        "canonizing arrow forming causal cycle must return EdgeConflict, got {cycle_err:?}"
    );

    // 2. Canonizing an arrow with `valid_until: None` preserves its existing `valid_until`.
    vault
        .insert_arrow(NewArrow {
            id: "arr_bounded".into(),
            source_id: "node_a".into(),
            target_id: "node_b".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: bot.pubkey,
            status: ArrowStatus::Proposed,
            rationale: Some("time-bounded assertion".into()),
            meta_json: None,
            valid_from: 1_000,
            valid_until: Some(5_000),
            created_at: 1_000,
        })
        .unwrap();
    let attested = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: "arr_bounded".into(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(attested.arrow.status, ArrowStatus::Canon);
    assert_eq!(
        attested.arrow.valid_until,
        Some(5_000),
        "canonizing with valid_until: None must preserve existing valid_until"
    );

    // 3. `normalize_embedding_model_id` strips `ollama/` and `local/` prefixes case-insensitively.
    assert_eq!(
        normalize_embedding_model_id("ollama/nomic-embed-text"),
        "nomic-embed-text"
    );
    assert_eq!(normalize_embedding_model_id("LOCAL/bge-m3"), "bge-m3");
    assert_eq!(
        normalize_embedding_model_id("openai/text-embedding-3-small"),
        "openai/text-embedding-3-small"
    );

    // 4. Mermaid Credo parsing + ingestion handles multi-byte UTF-8 (`—`, CJK, emoji) without
    //    panicking, and `VaultOnly` Credo scopes all its minted `#meme`s as `VaultOnly`.
    let utf8_credo_md = r#"```mermaid
flowchart TD
    R["第一原理 — 真理🔥\n约 14:6"] -->|推导出 — 因果✨| B["第二命题 — 自由与责任"]
```"#;
    let parsed = parse_mermaid_credo(utf8_credo_md).expect("parse multi-byte UTF-8 Mermaid Credo");
    assert_eq!(parsed.nodes.len(), 2);
    assert_eq!(parsed.edges.len(), 1);
    assert_eq!(parsed.edges[0].label.as_deref(), Some("推导出 — 因果✨"));

    let credo_out = vault
        .ingest_mermaid_credo_atomic(
            "file:private_credo.md".into(),
            "Private UTF-8 Credo".into(),
            utf8_credo_md.into(),
            2_000,
            "file_mtime".into(),
            Visibility::VaultOnly,
            root_pk.clone(),
            QuoteProvenance {
                author_role: "human".into(),
                author_label: "root".into(),
                traced: false,
                provenance_source: "mermaid_credo".into(),
            },
            parsed,
        )
        .unwrap();
    assert_eq!(credo_out.minted_memes, 2);
    assert_eq!(credo_out.entailment_arrows, 1);

    let credo_memes: Vec<_> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::Meme)
        .collect();
    assert_eq!(credo_memes.len(), 2);
    for m in &credo_memes {
        assert_eq!(
            m.visibility,
            Visibility::VaultOnly,
            "VaultOnly Credo meme `{}` must be scoped VaultOnly",
            m.content
        );
        assert_eq!(
            vault.effective_visibility(&m.id).unwrap(),
            Some(Visibility::VaultOnly)
        );
    }

    // 5. `query_matching_prompt_quotes` (via `query_meme_web`) with a 2-char query ("AI")
    //    matches ONLY prompts containing "ai", never every prompt.
    vault
        .insert_node(NewNode {
            id: "prompt_ai".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "How does AI tooling shape human thinking?".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 3_000,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "prompt_non_matching".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Walking by the river on quiet winter mornings.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 3_001,
        })
        .unwrap();

    let web_resp = vault
        .query_meme_web(MemeWebQueryRequest {
            query: Some("AI".into()),
            include_prompt_quotes: Some(true),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        web_resp.prompt_quotes.len(),
        1,
        "2-char query `AI` must match only prompts containing `ai`, got {:?}",
        web_resp.prompt_quotes
    );
    assert_eq!(web_resp.prompt_quotes[0].node_id, "prompt_ai");
}

#[test]
fn peer_slice_revoked_and_expired_delegations_rejected_on_import_and_excluded_from_superposition() {
    let local = mem_vault_with_entropy(0x61);
    let peer = mem_vault_with_entropy(0x62);
    let peer_exp = mem_vault_with_entropy(0x63);

    // Seed local solo node with a shared `#meme` so superposition checks consensus/fault lines.
    local
        .create_document(CreateDocumentRequest {
            text: "Local baseline sovereignty claim.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let local_meme = local
        .ensure_meme(EnsureMemeRequest {
            label: "shared-revoked-meme".into(),
            by_human: true,
            formula: None,
        })
        .unwrap();

    // Seed peer with a human node + a bot-signed node + a bot-signed `#meme` + a bot-signed arrow.
    let peer_human = peer
        .create_document(CreateDocumentRequest {
            text: "Peer root human thesis.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let bot_actor = peer
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:revokable-bot")
        .unwrap();
    let created_ts = now_ms() - 5_000;
    peer.insert_node(NewNode {
        id: String::new(),
        kind: NodeKind::Block,
        author_pubkey: bot_actor.pubkey.clone(),
        parent_id: None,
        span: None,
        content: "Bot-authored peer claim with census stance.".into(),
        visibility: Visibility::Public,
        publish_after: None,
        heads: vec![],
        meta_json: Some(
            json!({
                "census_prompt_jcs_id": "prompt_revoked_test",
                "census_target_id": "opt_bot",
                "census_preference": "state"
            })
            .to_string(),
        ),
        created_at: created_ts,
    })
    .unwrap();
    peer.insert_node(NewNode {
        id: String::new(),
        kind: NodeKind::Meme,
        author_pubkey: bot_actor.pubkey.clone(),
        parent_id: None,
        span: None,
        content: "shared-revoked-meme".into(),
        visibility: Visibility::Public,
        publish_after: None,
        heads: vec![],
        meta_json: None,
        created_at: created_ts + 1,
    })
    .unwrap();
    let peer_nodes = peer.list_nodes().unwrap();
    let bot_node_id = peer_nodes
        .iter()
        .find(|n| n.content == "Bot-authored peer claim with census stance.")
        .expect("bot node")
        .id
        .clone();
    let bot_meme_id = peer_nodes
        .iter()
        .find(|n| n.kind == NodeKind::Meme && n.content == "shared-revoked-meme")
        .expect("bot meme")
        .id
        .clone();
    let bot_arrow = peer
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: bot_node_id.clone(),
                target_id: peer_human.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "bot supports peer human".into(),
            },
            Some("revokable-bot"),
        )
        .unwrap();

    // Export full peer stream and locate the delegation record ID for `bot_actor`.
    let peer_export = peer.export_jsonl().unwrap();
    let del_id = peer
        .list_delegations()
        .unwrap()
        .into_iter()
        .find(|d| d.child_pubkey == bot_actor.pubkey)
        .expect("bot delegation exists")
        .id;

    let revoke_line = signed_attestation_jsonl_line(
        &peer,
        &del_id,
        AttestationStanding::Revoked,
        None,
        created_ts + 100,
    );

    // 1. Importing a batch containing BOTH the delegation, its revocation, and the revoked child's
    //    nodes/arrows MUST be rejected by `import_peer_jsonl`.
    let combined_revoked = format!("{}\n{}", peer_export.jsonl, revoke_line);
    let reject_combined = local.import_peer_jsonl("peer-revoked-inline", &combined_revoked);
    assert!(
        matches!(reject_combined, Err(StoreError::InvalidInput(_))),
        "import_peer_jsonl must reject child nodes/arrows whose delegation is revoked in batch, got {reject_combined:?}"
    );

    // 2. Import valid batch 1 into `peer-revoked-later`: child node & meme appear before revocation.
    let imp_before = local
        .import_peer_jsonl("peer-revoked-later", &peer_export.jsonl)
        .unwrap();
    assert!(imp_before.imported_nodes >= 3);
    let sup_before = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-revoked-later".into()),
            seed_meme: None,
            time_window: None,
        })
        .unwrap();
    assert!(
        sup_before.only_b.nodes.contains(&bot_node_id)
            || sup_before.nodes.iter().any(|n| n.id == bot_node_id),
        "valid delegated bot node must be present before revocation"
    );
    assert!(
        sup_before
            .cross_slice_diff
            .as_ref()
            .is_some_and(|d| d.constructive_memes.contains(&local_meme.node.content)),
        "bot meme contributes to constructive_memes before revocation"
    );

    // Import batch 2 containing ONLY the root-signed revocation attestation for `del_id`.
    let imp_revoke = local
        .import_peer_jsonl("peer-revoked-later", &revoke_line)
        .unwrap();
    assert_eq!(imp_revoke.imported_attestations, 1);

    // After revocation, `load_peer_slice_graph` / `compute_superposition` MUST exclude ALL nodes,
    // `#meme` labels, census stances, and arrows authored by the revoked child key, while keeping
    // the peer root human's own node!
    let sup_after = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-revoked-later".into()),
            seed_meme: None,
            time_window: None,
        })
        .unwrap();
    assert!(
        sup_after.only_b.nodes.contains(&peer_human.id),
        "peer root human node remains visible after child revocation"
    );
    assert!(
        !sup_after.only_b.nodes.contains(&bot_node_id)
            && !sup_after.nodes.iter().any(|n| n.id == bot_node_id),
        "revoked child node must be excluded from compute_superposition"
    );
    assert!(
        !sup_after.only_b.nodes.contains(&bot_meme_id)
            && !sup_after.cross_slice_diff.as_ref().is_some_and(|d| d
                .constructive_memes
                .iter()
                .any(|m| m == "shared-revoked-meme")),
        "revoked child #meme must be excluded from constructive_memes"
    );
    assert!(
        !sup_after.only_b.arrows.contains(&bot_arrow.id),
        "revoked child arrow must be excluded"
    );

    // Batch 3: attempting to import a subsequent node signed by that already-revoked child key
    // into `peer-revoked-later` MUST be rejected by `import_peer_jsonl`!
    let bot_node_only_lines: String = peer_export
        .jsonl
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned))
                .as_deref()
                == Some(bot_node_id.as_str())
        })
        .collect::<Vec<_>>()
        .join("\n");
    let reject_after = local.import_peer_jsonl("peer-revoked-later", &bot_node_only_lines);
    assert!(
        matches!(reject_after, Err(StoreError::InvalidInput(_))),
        "import_peer_jsonl must reject nodes from a previously revoked delegation, got {reject_after:?}"
    );

    // 3. Expired delegation: build a root-signed Delegation whose `expires_at` is already in the
    //    past, pair it with a child-signed node, and verify `import_peer_jsonl` rejects it.
    let exp_root = peer_exp.root_actor().unwrap().pubkey;
    let exp_bot = peer_exp
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:expired-bot")
        .unwrap();
    peer_exp
        .insert_node(NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: exp_bot.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "Node signed by an expired delegation key.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_500,
        })
        .unwrap();
    let exp_raw = peer_exp.export_jsonl().unwrap();
    let mut exp_del_payload = unsigned_delegation_payload(
        &exp_root,
        &exp_bot.pubkey,
        AuthorRole::Bot,
        "stet-mcp:expired-bot",
        1_000,
        Some(2_000), // expired well before `now_ms()`
    );
    let exp_del_digest = domain_content_id(DOMAIN_DELEGATION_V1, &exp_del_payload);
    let exp_del_id = hex::encode(exp_del_digest);
    let exp_del_sig = hex::encode(peer_exp.sign_as_root(&exp_del_digest).unwrap());
    if let Value::Object(ref mut m) = exp_del_payload {
        m.insert("id".into(), Value::String(exp_del_id));
        m.insert("sig".into(), Value::String(exp_del_sig));
    }
    let exp_del_line = canonicalize_jcs(&exp_del_payload);
    let exp_node_line: String = exp_raw
        .jsonl
        .lines()
        .filter(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|v| v.get("record").and_then(Value::as_str).map(str::to_owned))
                .as_deref()
                == Some("node")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let expired_stream = format!("{exp_del_line}\n{exp_node_line}");
    let expired_err = local.import_peer_jsonl("peer-expired", &expired_stream);
    assert!(
        matches!(expired_err, Err(StoreError::InvalidInput(_))),
        "expired delegation child node must be rejected on import, got {expired_err:?}"
    );
}

#[test]
fn propose_arrow_hardening_caps_structural_rejection_cycle_immunity_and_propose_node_auto_adapt() {
    let vault = mem_vault();
    let mut docs = Vec::new();
    for i in 0..40 {
        docs.push(
            vault
                .create_document(CreateDocumentRequest {
                    text: format!("Hardening target document #{i}."),
                    kind: Some(NodeKind::Block),
                    visibility: Some(Visibility::Public),
                    meta: None,
                    local_meta: None,
                })
                .unwrap(),
        );
    }

    // 1. `propose_arrow` MUST reject `ArrowRole::Structural` and `ArrowType::RepliesTo`.
    let struct_err = vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: docs[0].id.clone(),
                target_id: docs[1].id.clone(),
                role: ArrowRole::Structural,
                arrow_type: ArrowType::Contains,
                rationale: "bot attempting structural containment".into(),
            },
            Some("claude-sonnet"),
        )
        .expect_err("structural role must be forbidden in propose_arrow");
    assert!(matches!(struct_err, StoreError::InvalidInput(_)));

    let replies_err = vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: docs[0].id.clone(),
                target_id: docs[1].id.clone(),
                role: ArrowRole::Causal,
                arrow_type: ArrowType::RepliesTo,
                rationale: "bot attempting causal.replies_to on human node".into(),
            },
            Some("claude-sonnet"),
        )
        .expect_err("replies_to must be forbidden in propose_arrow");
    assert!(matches!(replies_err, StoreError::InvalidInput(_)));

    // 2. Bot-proposed acyclic arrow MUST NOT DoS a human `canon` write in the opposite direction!
    let bot_causal = vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: docs[0].id.clone(),
                target_id: docs[1].id.clone(),
                role: ArrowRole::Causal,
                arrow_type: ArrowType::ForksFrom,
                rationale: "bot proposes A -> B".into(),
            },
            Some("noisy-bot"),
        )
        .unwrap();
    assert_eq!(bot_causal.status, ArrowStatus::Proposed);

    // Human creates opposing canon causal arrow `B -> A`: MUST succeed and auto-prune bot proposal!
    let human_causal = vault
        .create_arrow(CreateArrowRequest {
            source_id: docs[1].id.clone(),
            target_id: docs[0].id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            rationale: Some("human canon B -> A overrides bot proposal".into()),
            valid_from: None,
        })
        .expect("human canon create_arrow must succeed despite opposing bot-proposed arrow");
    assert_eq!(human_causal.status, ArrowStatus::Canon);
    assert_eq!(
        vault.arrow(&bot_causal.id).unwrap().unwrap().status,
        ArrowStatus::Pruned,
        "conflicting bot-proposed arrow must be auto-pruned on human canon write"
    );

    // True human-to-human canon cycle `A -> B` MUST still be rejected with `EdgeConflict`.
    let true_cycle = vault.create_arrow(CreateArrowRequest {
        source_id: docs[0].id.clone(),
        target_id: docs[1].id.clone(),
        role: ArrowRole::Causal,
        arrow_type: ArrowType::RepliesTo,
        rationale: Some("true canon cycle".into()),
        valid_from: None,
    });
    assert!(matches!(true_cycle, Err(StoreError::EdgeConflict(_))));

    // 3. Empirical `auto_adapted` skeptical model (NO explicit `model_posture_policies` row!)
    //    tightens BOTH `propose_arrow_for_model` AND `propose_node` — including `model: None`!
    let v_emp = mem_vault();
    let mut emp_docs = Vec::new();
    for i in 0..15 {
        emp_docs.push(
            v_emp
                .create_document(CreateDocumentRequest {
                    text: format!("Empirical posture doc #{i}."),
                    kind: Some(NodeKind::Block),
                    visibility: Some(Visibility::Public),
                    meta: None,
                    local_meta: None,
                })
                .unwrap(),
        );
    }
    // Prune 3 proposed arrows from `"skeptic-empirical"` -> sample_size=3, score=+1.0 -> auto_adapted!
    for i in 0..3 {
        let a = v_emp
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: emp_docs[i].id.clone(),
                    target_id: emp_docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("pruned seed {i}"),
                },
                Some("skeptic-empirical"),
            )
            .unwrap();
        v_emp
            .attest_arrow(AttestArrowRequest {
                arrow_id: a.id,
                standing: AttestationStanding::Pruned,
                valid_until: None,
            })
            .unwrap();
    }
    // Verify `propose_arrow_for_model(..., Some("skeptic-empirical"))` is now capped at 5!
    for i in 0..5 {
        v_emp
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: emp_docs[i].id.clone(),
                    target_id: emp_docs[10].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("allowed under auto-adapt {i}"),
                },
                Some("skeptic-empirical"),
            )
            .unwrap();
    }
    let arrow_cap_err = v_emp
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: emp_docs[5].id.clone(),
                target_id: emp_docs[10].id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "6th arrow exceeds auto_adapted cap".into(),
            },
            Some("skeptic-empirical"),
        )
        .expect_err("6th proposed arrow under empirical auto_adapt must fail");
    assert!(
        matches!(arrow_cap_err, StoreError::InvalidInput(ref msg) if msg.contains("proposal budget exhausted")),
        "expected budget error, got {arrow_cap_err:?}"
    );

    // Verify `propose_node` with `model: None` ALSO honors the empirically `auto_adapted` cap (5),
    // even with zero explicit rows in `model_posture_policies`!
    for i in 0..5 {
        v_emp
            .propose_node(ProposeNodeRequest {
                kind: NodeKind::Block,
                content: format!("Unlabelled model:None bot observation #{i}."),
                parent_id: None,
                model: None,
                proposed_arrows: vec![ProposedNodeArrowInput {
                    target_id: emp_docs[0].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("obs {i}"),
                }],
            })
            .unwrap();
    }
    let node_cap_err = v_emp
        .propose_node(ProposeNodeRequest {
            kind: NodeKind::Block,
            content: "6th unlabelled bot observation must hit empirical auto-adapt cap.".into(),
            parent_id: None,
            model: None,
            proposed_arrows: vec![ProposedNodeArrowInput {
                target_id: emp_docs[0].id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "obs 6".into(),
            }],
        })
        .expect_err("model:None propose_node must enforce empirical auto_adapted cap of 5");
    assert!(matches!(
        node_cap_err,
        McpToolError::OverBudget { max: 5, .. }
    ));

    // 4. Explicit `model_posture_policies` (`max_profile = "summoned"`) + global trailing-hour cap
    //    across arbitrary rotating model names (32/hr).
    let v_rot = mem_vault();
    let mut rot_docs = Vec::new();
    for i in 0..36 {
        rot_docs.push(
            v_rot
                .create_document(CreateDocumentRequest {
                    text: format!("Rotation test doc #{i}."),
                    kind: Some(NodeKind::Block),
                    visibility: Some(Visibility::Public),
                    meta: None,
                    local_meta: None,
                })
                .unwrap(),
        );
    }
    v_rot
        .set_model_posture_policy(SetModelPosturePolicyRequest {
            model: "summoned-only-bot".into(),
            max_profile: Some("summoned".into()),
            comment_only: None,
            max_open_cards: None,
            cooldown_ms: None,
            auto_adapt: Some(false),
        })
        .unwrap();
    for i in 0..5 {
        v_rot
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: rot_docs[i].id.clone(),
                    target_id: rot_docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("summoned {i}"),
                },
                Some("summoned-only-bot"),
            )
            .unwrap();
    }
    let summoned_err = v_rot
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: rot_docs[5].id.clone(),
                target_id: rot_docs[6].id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "6th summoned arrow".into(),
            },
            Some("summoned-only-bot"),
        )
        .expect_err("max_profile=summoned caps propose_arrow at 5/hr");
    assert!(matches!(summoned_err, StoreError::InvalidInput(_)));

    // Rotate 27 more distinct model names to reach the 32/hr global MCP ceiling (5 + 27 = 32),
    // then the 33rd call with a fresh rotated model name MUST fail!
    for i in 5..32 {
        v_rot
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: rot_docs[i].id.clone(),
                    target_id: rot_docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("rot {i}"),
                },
                Some(&format!("rotating-model-{i}")),
            )
            .unwrap();
    }
    let rot_err = v_rot
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: rot_docs[32].id.clone(),
                target_id: rot_docs[33].id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "33rd rotating arrow".into(),
            },
            Some("rotating-model-33"),
        )
        .expect_err("global trailing-hour cap must block model-name rotation");
    assert!(
        matches!(rot_err, StoreError::InvalidInput(ref msg) if msg.contains("proposal budget exhausted")),
        "expected global budget error, got {rot_err:?}"
    );
}

#[test]
fn off_the_record_consistency_update_local_meta_guard_and_shred_semantic_vector_purge() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // 1. `create_document` with `local_meta: { off_the_record: true }` enforces `VaultOnly`
    //    even if caller requested `Visibility::Public`, and hides it from search/brief/unembedded.
    let otr_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Secret otr_enforcement_needle private reflection.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "off_the_record": true, "title": "OTR Scratch" })),
        })
        .unwrap();
    assert_eq!(
        otr_doc.visibility,
        Visibility::VaultOnly,
        "create_document with off_the_record: true must enforce Visibility::VaultOnly"
    );
    let search_otr = vault
        .search_field(SearchFieldRequest {
            query: "otr_enforcement_needle".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(search_otr.abstained && search_otr.items.is_empty());

    // 2. `update_local_meta` MUST reject direct mutations to `off_the_record` or `shredded`.
    let pub_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Normal public essay subject to shred test.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "essay": true, "title": "Shred Target" })),
        })
        .unwrap();
    for bad_patch in [
        json!({"off_the_record": true}),
        json!({"off_the_record": false}),
        json!({"shredded": true}),
        json!({"title": "ok", "shredded": false}),
    ] {
        let err = vault
            .update_local_meta(&pub_doc.id, bad_patch.clone())
            .expect_err(&format!("update_local_meta must reject {bad_patch}"));
        assert!(matches!(err, StoreError::InvalidInput(_)));
    }

    // 3. `shred_scratchpad` purges BOTH `nodes_semantic_vec` and `v8_embedding_meta` for the
    //    shredded document AND its descendant child blocks!
    let child_id = "c".repeat(64);
    vault
        .insert_node(NewNode {
            id: child_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some(pub_doc.id.clone()),
            span: None,
            content: "Descendant paragraph inside shred target essay.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: now_ms(),
        })
        .unwrap();
    let keep_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Unrelated public essay that survives shredding.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let mut vec_shred = [0.0_f32; EMBEDDING_DIM];
    vec_shred[0] = 1.0;
    let mut vec_child = [0.0_f32; EMBEDDING_DIM];
    vec_child[1] = 1.0;
    let mut vec_keep = [0.0_f32; EMBEDDING_DIM];
    vec_keep[2] = 1.0;
    vault
        .upsert_semantic_embedding(&pub_doc.id, &vec_shred, "test-shred-384")
        .unwrap();
    vault
        .upsert_semantic_embedding(&child_id, &vec_child, "test-shred-384")
        .unwrap();
    vault
        .upsert_semantic_embedding(&keep_doc.id, &vec_keep, "test-shred-384")
        .unwrap();

    // Before shred, semantic queries find both `pub_doc` and `child_id`.
    let before = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(10),
            query_embedding: Some(vec_child.to_vec()),
        })
        .unwrap();
    assert!(before.items.iter().any(|h| h.node.id == child_id));

    vault
        .shred_scratchpad(ShredScratchpadRequest {
            doc_id: pub_doc.id.clone(),
        })
        .unwrap();

    // After shred: semantic queries for `vec_shred` and `vec_child` find NOTHING, while `keep_doc`
    // remains indexed, AND `list_unembedded_nodes` does not expose shredded doc or its child!
    for qv in [&vec_shred, &vec_child] {
        let after = vault
            .search_field(SearchFieldRequest {
                query: "zzznomatch".into(),
                kinds: None,
                as_of: Some(now_ms() + 10_000),
                min_score: Some(0.1),
                limit: Some(10),
                query_embedding: Some(qv.to_vec()),
            })
            .unwrap();
        assert!(
            after.items.is_empty(),
            "shredded doc and descendants must have zero semantic vectors left: {:?}",
            after.items
        );
    }
    let surviving = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(10),
            query_embedding: Some(vec_keep.to_vec()),
        })
        .unwrap();
    assert_eq!(surviving.items.len(), 1);
    assert_eq!(surviving.items[0].node.id, keep_doc.id);

    let pending = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "test-shred-384".into(),
            limit: Some(32),
        })
        .unwrap();
    assert!(pending
        .items
        .iter()
        .all(|i| i.node_id != pub_doc.id && i.node_id != child_id && i.node_id != otr_doc.id));
}

fn open_raw_sqlcipher(path: &std::path::Path) -> rusqlite::Connection {
    stet_vault::v8::schema::register_sqlite_vec();
    let conn = rusqlite::Connection::open(path).expect("open raw sqlcipher");
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(KEY)))
        .expect("unlock raw sqlcipher");
    conn
}

const REFERENCE_EFFECTIVE_VISIBILITY_CTE: &str = r#"
WITH RECURSIVE
structural_links(u, v, is_canon) AS (
  SELECT parent_id, id, 1 FROM nodes WHERE parent_id IS NOT NULL
  UNION ALL
  SELECT source_id, target_id, CASE WHEN status = 'canon' THEN 1 ELSE 0 END
  FROM arrows WHERE role IN ('causal','structural')
  UNION ALL
  SELECT target_id, source_id, CASE WHEN status = 'canon' THEN 1 ELSE 0 END
  FROM arrows WHERE role IN ('causal','structural')
),
elevated(node_id, rank) AS (
  SELECT id,
         CASE visibility WHEN 'vault_only' THEN 4
                         WHEN 'obfuscated' THEN 3
                         ELSE 2 END
  FROM nodes
  WHERE visibility IN ('staged','obfuscated','vault_only')
  UNION
  SELECT l.v, e.rank
  FROM elevated e
  JOIN structural_links l ON l.u = e.node_id
  WHERE e.rank = 4 OR l.is_canon = 1
)
SELECT n.id AS node_id,
       CASE COALESCE(e.max_rank, 1)
         WHEN 4 THEN 'vault_only'
         WHEN 3 THEN 'obfuscated'
         WHEN 2 THEN 'staged'
         ELSE 'public'
       END AS effective_visibility
FROM nodes n
LEFT JOIN (
  SELECT node_id, max(rank) AS max_rank
  FROM elevated
  GROUP BY node_id
) e ON e.node_id = n.id
ORDER BY n.id;
"#;

fn assert_materialized_visibility_matches_reference_cte(db_path: &std::path::Path, stage: &str) {
    let conn = open_raw_sqlcipher(db_path);
    let materialized: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT node_id, effective_visibility FROM node_effective_visibility ORDER BY node_id",
            )
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let reference: Vec<(String, String)> = {
        let mut stmt = conn.prepare(REFERENCE_EFFECTIVE_VISIBILITY_CTE).unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(
        materialized, reference,
        "materialized v8_node_effective_visibility drifted from reference CTE at stage `{stage}`"
    );
}

#[test]
fn materialized_effective_visibility_matches_reference_cte_across_all_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("vis_diff.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:vis-diff-bot")
        .unwrap();

    let add = |id: &str, parent: Option<&str>, vis: Visibility, publish_after: Option<i64>| {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: root_pk.clone(),
                parent_id: parent.map(str::to_owned),
                span: None,
                content: format!("node {id}"),
                visibility: vis,
                publish_after,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            })
            .unwrap();
    };

    // 1. `vault_only` root + `public` child (parent_id) + `public` peers via pruned causal &
    //    proposed structural arrows.
    add("vo_root", None, Visibility::VaultOnly, None);
    add("vo_child", Some("vo_root"), Visibility::Public, None);
    add("vo_pruned_peer", None, Visibility::Public, None);
    add("vo_proposed_peer", None, Visibility::Public, None);
    vault
        .insert_arrow(NewArrow {
            id: "a_vo_pruned".into(),
            source_id: "vo_root".into(),
            target_id: "vo_pruned_peer".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Pruned,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a_vo_prop".into(),
            source_id: "vo_proposed_peer".into(),
            target_id: "vo_root".into(),
            role: ArrowRole::Structural,
            arrow_type: ArrowType::Contains,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Proposed,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("vo_child").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility("vo_pruned_peer").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility("vo_proposed_peer").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "1_vault_only_propagation");

    // 2. `staged` + pruned/proposed causal arrows must NOT suppress `public`, whereas `canon`
    //    causal arrow MUST elevate `public` -> `staged`.
    add("st_src", None, Visibility::Staged, None);
    add("pub_pruned_peer", None, Visibility::Public, None);
    add("pub_prop_peer", None, Visibility::Public, None);
    add("pub_canon_peer", None, Visibility::Public, None);
    vault
        .insert_arrow(NewArrow {
            id: "a_st_pruned".into(),
            source_id: "st_src".into(),
            target_id: "pub_pruned_peer".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Pruned,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a_st_prop".into(),
            source_id: "st_src".into(),
            target_id: "pub_prop_peer".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a_st_canon".into(),
            source_id: "st_src".into(),
            target_id: "pub_canon_peer".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("pub_pruned_peer").unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility("pub_prop_peer").unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility("pub_canon_peer").unwrap(),
        Some(Visibility::Staged)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "2_staged_canon_vs_non_canon");

    // 3. `obfuscated` parent + public child + `attest_arrow` transitions (proposed -> canon -> pruned).
    add("obf_parent", None, Visibility::Obfuscated, None);
    add("obf_child", Some("obf_parent"), Visibility::Public, None);
    assert_eq!(
        vault.effective_visibility("obf_child").unwrap(),
        Some(Visibility::Obfuscated)
    );
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: "a_st_prop".into(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("pub_prop_peer").unwrap(),
        Some(Visibility::Staged)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "3a_attest_canon");

    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: "a_st_prop".into(),
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("pub_prop_peer").unwrap(),
        Some(Visibility::Public)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "3b_attest_pruned");

    // 4. `promote_due_staged_nodes`: standalone due staged node promotes to public, while a due
    //    staged node under `vo_root` MUST remain `vault_only`.
    add("due_standalone", None, Visibility::Staged, Some(1_500));
    add(
        "due_under_vo",
        Some("vo_root"),
        Visibility::Staged,
        Some(1_500),
    );
    let promoted = vault.promote_due_staged_nodes(Some(2_000)).unwrap();
    assert_eq!(promoted, 1);
    assert_eq!(
        vault.effective_visibility("due_standalone").unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility("due_under_vo").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "4_promote_due_staged");

    // 5. `set_visibility` up & down, `set_off_the_record`, and `shred_scratchpad`.
    add("vis_swing", None, Visibility::Public, None);
    add(
        "vis_swing_child",
        Some("vis_swing"),
        Visibility::Public,
        None,
    );
    vault
        .set_visibility("vis_swing", Visibility::Obfuscated)
        .unwrap();
    assert_eq!(
        vault.effective_visibility("vis_swing_child").unwrap(),
        Some(Visibility::Obfuscated)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "5a_set_vis_up_obfuscated");

    vault
        .set_visibility("vis_swing", Visibility::VaultOnly)
        .unwrap();
    assert_eq!(
        vault.effective_visibility("vis_swing_child").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "5b_set_vis_up_vault_only");

    vault
        .set_visibility("vis_swing", Visibility::Public)
        .unwrap();
    assert_eq!(
        vault.effective_visibility("vis_swing_child").unwrap(),
        Some(Visibility::Public)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "5c_set_vis_down_public");

    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: "vis_swing".into(),
            enabled: true,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("vis_swing_child").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "5d_set_off_the_record");

    // 6. `ingest_turns_batch_atomic` with mixed `vault_only` + `staged` sequential turns.
    let batch_items = vec![
        PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Secret turn zero in session A.".into(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 3_000,
            },
            local_meta_json: "{}".into(),
            replies_to_prev_in_session: true,
            session_key: "sess_secret".into(),
        },
        PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: "Follow-up staged turn inheriting vault_only.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 3_001,
            },
            local_meta_json: "{}".into(),
            replies_to_prev_in_session: true,
            session_key: "sess_secret".into(),
        },
        PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk,
                parent_id: None,
                span: None,
                content: "Clean public session turn.".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 3_002,
            },
            local_meta_json: "{}".into(),
            replies_to_prev_in_session: true,
            session_key: "sess_public".into(),
        },
    ];
    let (_, n_ins, a_ins, _, _, _) = vault.ingest_turns_batch_atomic(batch_items).unwrap();
    assert_eq!(n_ins, 3);
    assert_eq!(a_ins, 1);
    assert_materialized_visibility_matches_reference_cte(&db_path, "6_ingest_turns_batch_atomic");

    vault.close().unwrap();

    // 7. Existing-vault upgrade path: drop `v8_node_effective_visibility` and restore legacy CTE
    //    view, then reopen via `Vault::open` and verify automatic migration & 100% equivalence!
    {
        let conn = open_raw_sqlcipher(&db_path);
        conn.execute_batch(
            "DROP VIEW node_effective_visibility;
             DROP TABLE v8_node_effective_visibility;
             CREATE VIEW node_effective_visibility AS
             SELECT id AS node_id, visibility AS effective_visibility FROM nodes;",
        )
        .unwrap();
    }
    let reopened = Vault::open(&db_path, Key::from_bytes(KEY)).unwrap();
    assert_eq!(
        reopened.effective_visibility("vo_pruned_peer").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "7_reopen_upgrade");
    {
        let conn = open_raw_sqlcipher(&db_path);
        let plan: Vec<String> = conn
            .prepare(
                "EXPLAIN QUERY PLAN \
                 SELECT effective_visibility FROM node_effective_visibility WHERE node_id = ?1",
            )
            .unwrap()
            .query_map(rusqlite::params!["vo_pruned_peer"], |r| {
                r.get::<_, String>(3)
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let joined = plan.join(" | ");
        assert!(
            joined.contains("SEARCH v8_node_effective_visibility USING INDEX"),
            "node_effective_visibility lookup must use O(1) PK index on v8_node_effective_visibility, got: {joined}"
        );
    }
    reopened.close().unwrap();
}

#[test]
fn ingest_turns_batch_atomic_500_turns_scales_linearly_with_materialized_visibility() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    let mut items = Vec::with_capacity(500);
    for i in 0..500usize {
        let sess = format!("scale_session_{}", i % 10);
        items.push(PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: format!(
                    "Scaling benchmark prompt number {i} exploring local graph indexing latency."
                ),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 10_000 + i as i64,
            },
            local_meta_json: "{}".into(),
            replies_to_prev_in_session: true,
            session_key: sess,
        });
    }

    let t0 = std::time::Instant::now();
    let (roots, n_ins, a_ins, skipped, _, _) = vault.ingest_turns_batch_atomic(items).unwrap();
    let elapsed = t0.elapsed();

    assert_eq!(n_ins, 500);
    assert_eq!(a_ins, 490);
    assert_eq!(skipped, 0);
    assert!(!roots.is_empty());
    // In unoptimized debug builds under parallel `cargo test` / concurrent build contention,
    // 990 k256 BIP-340 Schnorr signatures take ~3.3s isolated and up to ~20s under extreme host
    // CPU load; the old O(N^2) recursive CTE blew past minutes.
    assert!(
        elapsed < std::time::Duration::from_secs(45),
        "500-turn batch ingest must complete in O(N) time (<45s in debug under load), took {elapsed:?}"
    );
    assert_eq!(
        vault.effective_visibility(&roots[0]).unwrap(),
        Some(Visibility::Staged)
    );
}

#[test]
fn bot_pruned_replies_to_cannot_censor_human_node_and_propose_arrow_forbids_replies_to() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:reply-censor-probe")
        .unwrap();

    let human_target = vault
        .create_document(CreateDocumentRequest {
            text: "Sovereign human alabaster reflection that no bot may censor.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let other_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Companion human note for causal link.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let self_pruned_human = vault
        .create_document(CreateDocumentRequest {
            text: "Human cobalt branch deliberately pruned by human root.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // 1. MCP `propose_arrow` MUST reject `causal.replies_to`.
    let reject = vault.propose_arrow_for_model(
        ProposeArrowRequest {
            source_id: human_target.id.clone(),
            target_id: other_doc.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: "attempt to attach bot replies_to to human node".into(),
        },
        Some("reply-censor-probe"),
    );
    assert!(matches!(reject, Err(StoreError::InvalidInput(_))));

    // 2. Even if a bot-authored `causal.replies_to` arrow exists directly in `arrows` and is
    //    dismissed/pruned, `human_target` MUST remain readable everywhere!
    let bot_reply_id = "b".repeat(64);
    vault
        .insert_arrow(NewArrow {
            id: bot_reply_id.clone(),
            source_id: human_target.id.clone(),
            target_id: other_doc.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: bot.pubkey,
            status: ArrowStatus::Proposed,
            rationale: Some("bot proposed reply".into()),
            meta_json: None,
            valid_from: now_ms(),
            valid_until: None,
            created_at: now_ms(),
        })
        .unwrap();
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: bot_reply_id,
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();

    // 3. Contrast: a human-authored `causal.replies_to` pruned tombstone STILL hides `self_pruned_human`.
    let human_reply = vault
        .create_arrow(CreateArrowRequest {
            source_id: self_pruned_human.id.clone(),
            target_id: other_doc.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: Some("human reply".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: human_reply.id,
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();

    let search = vault
        .search_field(SearchFieldRequest {
            query: "alabaster".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        search.items.iter().any(|h| h.node.id == human_target.id),
        "pruned bot replies_to must NOT censor human node in search_field"
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "alabaster reflection".into(),
            slice_id: None,
            peer_slice_id: None,
            lens: None,
            as_of: Some(now_ms() + 10_000),
            max_canon: Some(5),
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(
        brief
            .live_canon
            .iter()
            .any(|c| c.node_id == human_target.id),
        "pruned bot replies_to must NOT censor human node in get_topic_brief"
    );

    let exported = vault.export_jsonl().unwrap();
    assert!(
        exported.jsonl.contains(&human_target.id),
        "pruned bot replies_to must NOT censor human node in export_jsonl"
    );
    assert!(
        !exported.jsonl.contains(&self_pruned_human.id),
        "human-authored pruned replies_to tombstone must still hide pruned human branch"
    );
    let _ = root_pk;
}

#[test]
fn propose_node_cannot_dilute_skeptical_auto_adapted_posture() {
    let vault = mem_vault();
    let mut docs = Vec::new();
    for i in 0..8 {
        docs.push(
            vault
                .create_document(CreateDocumentRequest {
                    text: format!("Posture dilution test doc #{i}."),
                    kind: Some(NodeKind::Block),
                    visibility: Some(Visibility::Public),
                    meta: None,
                    local_meta: None,
                })
                .unwrap(),
        );
    }

    // Seed 3 pruned arrows for `"skeptic-node-bot"` -> `sovereign_skeptical` (`auto_adapted = true`).
    for i in 0..3 {
        let a = vault
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: docs[i].id.clone(),
                    target_id: docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("pruned arrow {i}"),
                },
                Some("skeptic-node-bot"),
            )
            .unwrap();
        vault
            .attest_arrow(AttestArrowRequest {
                arrow_id: a.id,
                standing: AttestationStanding::Pruned,
                valid_until: None,
            })
            .unwrap();
    }
    let before = vault.effective_model_policy("skeptic-node-bot").unwrap();
    assert!(before.auto_adapted);

    // Call `propose_node` 5 times (mixing Block and TurnAssistant!) under `"skeptic-node-bot"`.
    // Must NEVER dilute `auto_adapted` or allow a 6th call past the cap of 5!
    for i in 0..5 {
        let kind = if i % 2 == 0 {
            NodeKind::Block
        } else {
            NodeKind::TurnAssistant
        };
        vault
            .propose_node(ProposeNodeRequest {
                kind,
                content: format!("Attempt to self-dilute posture via propose_node #{i}."),
                parent_id: None,
                model: Some("skeptic-node-bot".into()),
                proposed_arrows: vec![ProposedNodeArrowInput {
                    target_id: docs[0].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("obs {i}"),
                }],
            })
            .unwrap();
    }
    let after = vault.effective_model_policy("skeptic-node-bot").unwrap();
    assert!(
        after.auto_adapted,
        "propose_node calls must NOT dilute empirical auto_adapted posture"
    );
    assert_eq!(
        after.empirical_posture.as_ref().map(|p| p.turns_or_blocks),
        Some(0),
        "unreviewed stet-mcp propose_node rows must not increment turns_or_blocks"
    );
    let sixth = vault.propose_node(ProposeNodeRequest {
        kind: NodeKind::Block,
        content: "6th call must be rejected under intact auto_adapted cap of 5.".into(),
        parent_id: None,
        model: Some("skeptic-node-bot".into()),
        proposed_arrows: vec![ProposedNodeArrowInput {
            target_id: docs[0].id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: "obs 6".into(),
        }],
    });
    assert!(matches!(
        sixth,
        Err(McpToolError::OverBudget { max: 5, .. })
    ));
}

#[test]
fn bare_explicit_policy_preserves_provider_prefixed_skeptical_empirical_posture() {
    let vault = mem_vault();
    let mut docs = Vec::new();
    for i in 0..10 {
        docs.push(
            vault
                .create_document(CreateDocumentRequest {
                    text: format!("Multi-provider posture test doc #{i}."),
                    kind: Some(NodeKind::Block),
                    visibility: Some(Visibility::Public),
                    meta: None,
                    local_meta: None,
                })
                .unwrap(),
        );
    }

    // Bare explicit policy `"claude-opus-4"` matches BOTH `"anthropic/claude-opus-4"` and
    // `"openrouter/claude-opus-4"`.
    vault
        .set_model_posture_policy(SetModelPosturePolicyRequest {
            model: "claude-opus-4".into(),
            max_profile: Some("revising".into()),
            comment_only: Some(false),
            max_open_cards: None,
            cooldown_ms: None,
            auto_adapt: Some(true),
        })
        .unwrap();

    // `"anthropic/claude-opus-4"`: 3 pruned arrows -> empirical `sovereign_skeptical` (`auto_adapted`).
    for i in 0..3 {
        let a = vault
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: docs[i].id.clone(),
                    target_id: docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("anth pruned {i}"),
                },
                Some("anthropic/claude-opus-4"),
            )
            .unwrap();
        vault
            .attest_arrow(AttestArrowRequest {
                arrow_id: a.id,
                standing: AttestationStanding::Pruned,
                valid_until: None,
            })
            .unwrap();
    }
    // `"openrouter/claude-opus-4"`: 3 canonized arrows -> empirical `collaborative_delegator`.
    for i in 3..6 {
        let a = vault
            .propose_arrow_for_model(
                ProposeArrowRequest {
                    source_id: docs[i].id.clone(),
                    target_id: docs[i + 1].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("or canon {i}"),
                },
                Some("openrouter/claude-opus-4"),
            )
            .unwrap();
        vault
            .attest_arrow(AttestArrowRequest {
                arrow_id: a.id,
                standing: AttestationStanding::Canon,
                valid_until: None,
            })
            .unwrap();
    }

    let overview = vault.get_model_posture_policies().unwrap();
    let anth = overview
        .models
        .iter()
        .find(|m| m.model == "anthropic/claude-opus-4")
        .expect("anthropic/claude-opus-4 must be preserved alongside bare policy");
    assert!(
        anth.auto_adapted,
        "provider-prefixed skeptical model must retain auto_adapted=true"
    );

    // Unlabelled `model: None` `propose_node` must be capped at 5 due to `"anthropic/claude-opus-4"`.
    for i in 0..5 {
        vault
            .propose_node(ProposeNodeRequest {
                kind: NodeKind::Block,
                content: format!("Unlabelled node under multi-provider bare policy #{i}."),
                parent_id: None,
                model: None,
                proposed_arrows: vec![ProposedNodeArrowInput {
                    target_id: docs[0].id.clone(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Supports,
                    rationale: format!("mp {i}"),
                }],
            })
            .unwrap();
    }
    let sixth = vault.propose_node(ProposeNodeRequest {
        kind: NodeKind::Block,
        content: "6th unlabelled node must hit skeptical cap of 5.".into(),
        parent_id: None,
        model: None,
        proposed_arrows: vec![ProposedNodeArrowInput {
            target_id: docs[0].id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: "mp 6".into(),
        }],
    });
    assert!(matches!(
        sixth,
        Err(McpToolError::OverBudget { max: 5, .. })
    ));
}

#[test]
fn peer_slice_delegation_attestation_valid_until_rejects_backdated_arrow() {
    let local = mem_vault_with_entropy(0x71);
    let peer = mem_vault_with_entropy(0x72);

    local
        .create_document(CreateDocumentRequest {
            text: "Local baseline node for valid_until delegation test.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let peer_root = peer.root_actor().unwrap().pubkey;
    let peer_bot = peer
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:bounded-delegation-bot")
        .unwrap();

    // Two human nodes created at t=1_000.
    for text in ["Peer alpha node.", "Peer beta node."] {
        peer.insert_node(NewNode {
            id: String::new(),
            kind: NodeKind::Block,
            author_pubkey: peer_root.clone(),
            parent_id: None,
            span: None,
            content: text.into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    }
    let pnodes = peer.list_nodes().unwrap();
    let n_a = pnodes
        .iter()
        .find(|n| n.content == "Peer alpha node.")
        .unwrap()
        .id
        .clone();
    let n_b = pnodes
        .iter()
        .find(|n| n.content == "Peer beta node.")
        .unwrap()
        .id
        .clone();

    // Bot arrow 1 (VALID): valid_from=2_000, created_at=3_000 (BEFORE attestation valid_until=5_000).
    peer.insert_arrow(NewArrow {
        id: String::new(),
        source_id: n_a.clone(),
        target_id: n_b.clone(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Supports,
        author_pubkey: peer_bot.pubkey.clone(),
        status: ArrowStatus::Proposed,
        rationale: Some("valid before attestation valid_until".into()),
        meta_json: None,
        valid_from: 2_000,
        valid_until: None,
        created_at: 3_000,
    })
    .unwrap();
    // Bot arrow 2 (BACKDATED): valid_from=2_000 <= until=4_000, yet created_at=6_000 > valid_until=5_000!
    peer.insert_arrow(NewArrow {
        id: String::new(),
        source_id: n_b.clone(),
        target_id: n_a.clone(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Contradicts,
        author_pubkey: peer_bot.pubkey.clone(),
        status: ArrowStatus::Proposed,
        rationale: Some("backdated arrow created after standing valid_until".into()),
        meta_json: None,
        valid_from: 2_000,
        valid_until: None,
        created_at: 6_000,
    })
    .unwrap();

    let arrows = peer.list_arrows().unwrap();
    let valid_arrow_id = arrows
        .iter()
        .find(|a| a.arrow_type == ArrowType::Supports)
        .unwrap()
        .id
        .clone();
    let backdated_arrow_id = arrows
        .iter()
        .find(|a| a.arrow_type == ArrowType::Contradicts)
        .unwrap()
        .id
        .clone();

    let del_id = peer
        .list_delegations()
        .unwrap()
        .into_iter()
        .find(|d| d.child_pubkey == peer_bot.pubkey)
        .unwrap()
        .id;

    // Import the peer export FIRST (while delegation has no expiry), THEN import a root-signed
    // `canon` attestation setting `valid_until = Some(5_000)` on `del_id`.
    let peer_export = peer.export_jsonl().unwrap();
    local
        .import_peer_jsonl("peer-valid-until", &peer_export.jsonl)
        .unwrap();
    let att_line = signed_attestation_jsonl_line(
        &peer,
        &del_id,
        AttestationStanding::Canon,
        Some(5_000),
        1_500,
    );
    local
        .import_peer_jsonl("peer-valid-until", &att_line)
        .unwrap();

    // Query at `time_window.until = 4_000` (so `standing.valid_until (5_000) > until (4_000)`):
    // - `valid_arrow_id` (`created_at = 3_000 < 5_000`) MUST be included.
    // - `backdated_arrow_id` (`valid_from = 2_000 <= 4_000`, `created_at = 6_000 > 5_000`) MUST be excluded!
    let sup = local
        .compute_superposition(SuperpositionRequest {
            slice_a: "solo".into(),
            slice_b: Some("peer-valid-until".into()),
            seed_meme: None,
            time_window: Some(TimeWindow {
                since: Some(0),
                until: Some(4_000),
            }),
        })
        .unwrap();
    assert!(
        sup.only_b.arrows.contains(&valid_arrow_id),
        "arrow created before attestation valid_until must be included"
    );
    assert!(
        !sup.only_b.arrows.contains(&backdated_arrow_id),
        "backdated arrow with created_at > standing.valid_until must be excluded"
    );
}

#[test]
fn set_off_the_record_and_autowire_purge_inherited_vault_only_semantic_vectors() {
    let vault = mem_vault();

    // Case 1: `set_off_the_record` purges semantic vectors on causal-arrow neighbors (not just `parent_id` children).
    let otr_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Draft essay about to become off the record.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let causal_peer = vault
        .create_document(CreateDocumentRequest {
            text: "Separate root block linked causally to draft.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: causal_peer.id.clone(),
            target_id: otr_doc.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: Some("causal link".into()),
            valid_from: None,
        })
        .unwrap();

    let mut vec_peer = [0.0_f32; EMBEDDING_DIM];
    vec_peer[3] = 1.0;
    vault
        .upsert_semantic_embedding(&causal_peer.id, &vec_peer, "test-inherit-purge")
        .unwrap();

    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: otr_doc.id.clone(),
            enabled: true,
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility(&causal_peer.id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    let search_peer = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(10),
            query_embedding: Some(vec_peer.to_vec()),
        })
        .unwrap();
    assert!(
        search_peer.items.is_empty(),
        "causal neighbor inheriting vault_only via set_off_the_record must have its semantic vector purged"
    );

    // Case 2: `autowire_node` elevating a node citing a `vault_only` target also purges semantic
    // vectors on its inherited `vault_only` causal neighbors!
    let vo_target = vault
        .create_document(CreateDocumentRequest {
            text: "Private vault_only source material.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let citer = vault
        .create_document(CreateDocumentRequest {
            text: format!("Public draft citing stet://{}.", vo_target.id),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let citer_neighbor = vault
        .create_document(CreateDocumentRequest {
            text: "Public neighbor causally linked to citer.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: citer_neighbor.id.clone(),
            target_id: citer.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: Some("causal neighbor of citer".into()),
            valid_from: None,
        })
        .unwrap();

    let mut vec_citer = [0.0_f32; EMBEDDING_DIM];
    vec_citer[4] = 1.0;
    let mut vec_nbr = [0.0_f32; EMBEDDING_DIM];
    vec_nbr[5] = 1.0;
    vault
        .upsert_semantic_embedding(&citer.id, &vec_citer, "test-inherit-purge")
        .unwrap();
    vault
        .upsert_semantic_embedding(&citer_neighbor.id, &vec_nbr, "test-inherit-purge")
        .unwrap();

    let report = vault.autowire_node(&citer.id).unwrap();
    assert!(report.elevated_to_vault_only);
    assert_eq!(
        vault.effective_visibility(&citer_neighbor.id).unwrap(),
        Some(Visibility::VaultOnly)
    );
    for qv in [&vec_citer, &vec_nbr] {
        let hit = vault
            .search_field(SearchFieldRequest {
                query: "zzznomatch".into(),
                kinds: None,
                as_of: Some(now_ms() + 10_000),
                min_score: Some(0.1),
                limit: Some(10),
                query_embedding: Some(qv.to_vec()),
            })
            .unwrap();
        assert!(
            hit.items.is_empty(),
            "autowire elevation must purge semantic vectors on both citer and inherited vault_only neighbors"
        );
    }
}

#[test]
fn atomic_effective_visibility_upgrade_and_rollback_safety() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("atomic_upgrade.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root_pk = vault.root_actor().unwrap().pubkey;
    vault
        .insert_node(NewNode {
            id: "u_vo".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Secret node".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "u_child".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some("u_vo".into()),
            span: None,
            content: "Child inheriting vault_only".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_001,
        })
        .unwrap();
    vault.close().unwrap();

    // 1. Simulate a pre-materialization vault AND install a fault-injection trigger that aborts
    //    inserts into `v8_node_effective_visibility` -> `Vault::open` must roll back cleanly so
    //    the legacy `node_effective_visibility` view stays intact (never left empty or dropped!).
    {
        let conn = open_raw_sqlcipher(&db_path);
        conn.execute_batch(
            "DROP VIEW node_effective_visibility;
             DELETE FROM v8_node_effective_visibility;
             CREATE VIEW node_effective_visibility AS
             SELECT id AS node_id, visibility AS effective_visibility FROM nodes;
             CREATE TRIGGER test_abort_ev_insert
             BEFORE INSERT ON v8_node_effective_visibility
             BEGIN SELECT RAISE(ABORT, 'simulated mid-upgrade failure'); END;",
        )
        .unwrap();
    }
    let failed_open = Vault::open(&db_path, Key::from_bytes(KEY));
    assert!(
        failed_open.is_err(),
        "fault-injected upgrade must fail and roll back"
    );
    {
        let conn = open_raw_sqlcipher(&db_path);
        let view_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = 'node_effective_visibility'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            !view_sql.contains("v8_node_effective_visibility"),
            "rolled-back upgrade must leave previous view intact (not pointing at empty table): {view_sql}"
        );
        // Remove the fault trigger and drop the table completely to test fresh atomic creation.
        conn.execute_batch(
            "DROP TRIGGER test_abort_ev_insert;
             DROP TABLE v8_node_effective_visibility;",
        )
        .unwrap();
    }

    // 2. Reopen cleanly -> atomic upgrade creates table, populates rows, and swaps view in one tx.
    let upgraded = Vault::open(&db_path, Key::from_bytes(KEY)).unwrap();
    assert_eq!(
        upgraded.effective_visibility("u_child").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_materialized_visibility_matches_reference_cte(&db_path, "atomic_upgrade_complete");
    upgraded.close().unwrap();
}

#[test]
fn bot_proposed_supersedes_never_erases_human_live_canon_or_pollutes_pivots() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let now = now_ms();

    let human_claim = vault
        .create_document(CreateDocumentRequest {
            text: "Sovereign epistemic ledger guarantees human canon remains intact.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let other_human = vault
        .create_document(CreateDocumentRequest {
            text: "Alternative note on sovereign epistemic ledger proposals.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // 1. Bot calls `propose_node` with an `associative.supersedes` arrow targeting `human_claim`.
    let proposed = vault
        .propose_node(ProposeNodeRequest {
            kind: NodeKind::Block,
            content: "Bot attempt to supersede sovereign epistemic ledger claim.".into(),
            parent_id: None,
            proposed_arrows: vec![ProposedNodeArrowInput {
                target_id: human_claim.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                rationale: "bot proposed supersession".into(),
            }],
            model: Some("test-bot-superseder".into()),
        })
        .unwrap();
    assert!(!proposed.node.id.is_empty());

    // 2. Bot also calls `propose_arrow_for_model` proposing `other_human supersedes human_claim`.
    let prop_arrow = vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: other_human.id.clone(),
                target_id: human_claim.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                rationale: "bot proposed cross-human supersession".into(),
            },
            Some("test-bot-superseder"),
        )
        .unwrap();
    assert_eq!(prop_arrow.status, ArrowStatus::Proposed);

    // Neither bot-proposed supersedes arrow may erase `human_claim` from `live_canon` or inject
    // fake pivots into `pivot_trail`.
    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "sovereign epistemic ledger".into(),
            slice_id: None,
            as_of: Some(now + 10_000),
            lens: None,
            max_canon: Some(10),
            peer_slice_id: None,
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(
        brief.live_canon.iter().any(|c| c.node_id == human_claim.id),
        "human canon node must never be erased or substituted by bot-proposed supersedes arrows; got: {:?}",
        brief.live_canon
    );
    assert!(
        !brief
            .live_canon
            .iter()
            .any(|c| c.node_id == proposed.node.id),
        "bot proposed node must not enter live_canon"
    );
    assert!(
        brief.pivot_trail.is_empty(),
        "proposed supersedes arrows must not pollute pivot_trail; got: {:?}",
        brief.pivot_trail
    );

    // 3. Even if an ineligible `Bot` node somehow has a `canon` supersedes arrow pointing at a
    //    human node, the eligibility guard must run BEFORE recording `pivot_pairs` so no fake
    //    pivot leaks into `pivot_trail`.
    let bot_actor = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:ineligible-terminal")
        .unwrap();
    let bot_terminal = "bot_ineligible_terminal_node".to_owned();
    vault
        .insert_node(NewNode {
            id: bot_terminal.clone(),
            kind: NodeKind::Block,
            author_pubkey: bot_actor.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "Bot terminal claiming sovereign epistemic ledger update.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: now + 100,
        })
        .unwrap();
    let _canon_bot_sup = vault
        .insert_arrow(NewArrow {
            id: String::new(),
            source_id: bot_terminal.clone(),
            target_id: other_human.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            author_pubkey: root_pk,
            status: ArrowStatus::Canon,
            rationale: Some("canon supersedes pointing to ineligible bot node".into()),
            meta_json: None,
            valid_from: now + 100,
            valid_until: None,
            created_at: now + 100,
        })
        .unwrap();
    let brief_after = vault
        .get_topic_brief(TopicBriefRequest {
            query: "sovereign epistemic ledger".into(),
            slice_id: None,
            as_of: Some(now + 10_000),
            lens: None,
            max_canon: Some(10),
            peer_slice_id: None,
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(
        !brief_after
            .pivot_trail
            .iter()
            .any(|p| p.newer_node_id == bot_terminal),
        "ineligible bot terminal must never pollute pivot_trail; got: {:?}",
        brief_after.pivot_trail
    );
}

#[test]
fn reply_pruned_and_off_the_record_nodes_excluded_from_prompts_proposals_and_witnesses() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("reply_pruned_and_witnesses.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let now = now_ms();

    let u_keep = "turn_user_keep_node".to_owned();
    vault
        .insert_node(NewNode {
            id: u_keep.clone(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Kept prompt discussing quantum lattice architecture #lattice.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: now,
        })
        .unwrap();
    let u_pruned = "turn_user_pruned_node".to_owned();
    vault
        .insert_node(NewNode {
            id: u_pruned.clone(),
            kind: NodeKind::TurnUser,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Pruned prompt discussing quantum lattice architecture #lattice.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: now + 1,
        })
        .unwrap();
    let reply_arrow = vault
        .create_arrow(CreateArrowRequest {
            source_id: u_pruned.clone(),
            target_id: u_keep.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: Some("human turn reply".into()),
            valid_from: None,
        })
        .unwrap();
    // Human prunes the `causal.replies_to` arrow -> `u_pruned` is tombstoned.
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: reply_arrow.id.clone(),
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();

    // 1. `get_topic_brief.prompt_quotes` must include `u_keep` and exclude `u_pruned`.
    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "quantum lattice architecture".into(),
            slice_id: None,
            as_of: Some(now + 10_000),
            lens: None,
            max_canon: Some(10),
            peer_slice_id: None,
            model: None,
            exclude_session_id: None,
        })
        .unwrap();
    assert!(
        brief.prompt_quotes.iter().any(|q| q.node_id == u_keep),
        "kept turn_user must appear in prompt_quotes"
    );
    assert!(
        !brief.prompt_quotes.iter().any(|q| q.node_id == u_pruned),
        "reply-pruned turn_user must be excluded from get_topic_brief.prompt_quotes"
    );

    // 2. `query_meme_web.prompt_quotes` must also exclude `u_pruned`.
    let web = vault
        .query_meme_web(MemeWebQueryRequest {
            essay_filters: vec![],
            grounding: None,
            query: Some("quantum lattice architecture".into()),
            include_prompt_quotes: Some(true),
            limit: Some(10),
        })
        .unwrap();
    assert!(
        web.prompt_quotes.iter().any(|q| q.node_id == u_keep),
        "kept turn_user must appear in query_meme_web.prompt_quotes"
    );
    assert!(
        !web.prompt_quotes.iter().any(|q| q.node_id == u_pruned),
        "reply-pruned turn_user must be excluded from query_meme_web.prompt_quotes"
    );

    // 3. `propose_arrow_for_model` targeting `u_pruned` must fail with `PostNotFound`.
    let prop_err = vault
        .propose_arrow_for_model(
            ProposeArrowRequest {
                source_id: u_keep.clone(),
                target_id: u_pruned.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "probe reply-pruned endpoint".into(),
            },
            Some("probe-model"),
        )
        .unwrap_err();
    assert!(
        matches!(prop_err, StoreError::PostNotFound(_)),
        "expected PostNotFound on reply-pruned target, got: {prop_err:?}"
    );

    // 4. `load_witnesses_indexed` (via `walk_arrows`) must exclude BOTH reply-pruned witnesses
    //    AND `off_the_record` witnesses even if their `visibility` column is `public`.
    let src_a = vault
        .create_document(CreateDocumentRequest {
            text: "Witness source claim A.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let dst_b = vault
        .create_document(CreateDocumentRequest {
            text: "Witness target claim B.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let w_otr = vault
        .create_document(CreateDocumentRequest {
            text: "Off-the-record witness candidate.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let arrow_ab = vault
        .create_arrow(CreateArrowRequest {
            source_id: src_a.id.clone(),
            target_id: dst_b.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: Some("witness test edge".into()),
            valid_from: None,
        })
        .unwrap();
    {
        let conn = open_raw_sqlcipher(&db_path);
        // Simulate a legacy/tampered `off_the_record: true` node that still has `visibility = 'public'`
        // and attach both `u_pruned` and `w_otr` as witnesses on `arrow_ab`.
        conn.execute(
            "UPDATE nodes SET local_meta_json = '{\"off_the_record\":true}' WHERE id = ?1",
            rusqlite::params![w_otr.id],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
             VALUES (?1, ?2, 1, '2026-01-01', ?3)",
            rusqlite::params![u_pruned, arrow_ab.id, now + 5],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO arrow_witnesses(content_node_id, arrow_id, survived, session_day, created_at) \
             VALUES (?1, ?2, 1, '2026-01-01', ?3)",
            rusqlite::params![w_otr.id, arrow_ab.id, now + 6],
        )
        .unwrap();
    }

    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec![src_a.id.clone()],
            as_of: Some(now + 10_000),
            min_score: Some(0.01),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert!(
        walk.witnesses.iter().any(|w| w.content_node_id == src_a.id),
        "readable witness src_a must be present"
    );
    assert!(
        !walk.witnesses.iter().any(|w| w.content_node_id == u_pruned),
        "reply-pruned node must be excluded from load_witnesses_indexed"
    );
    assert!(
        !walk.witnesses.iter().any(|w| w.content_node_id == w_otr.id),
        "off_the_record node must be excluded from load_witnesses_indexed"
    );
    vault.close().unwrap();
}

#[test]
fn causal_or_structural_arrow_to_vault_only_immediately_purges_inherited_semantic_vectors() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("central_vec_purge.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();

    let vo_root = vault
        .create_document(CreateDocumentRequest {
            text: "Private vault_only root secret.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let pub_hop1 = vault
        .create_document(CreateDocumentRequest {
            text: "Public note 1 initially embedded.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let pub_hop2 = vault
        .create_document(CreateDocumentRequest {
            text: "Public note 2 causally linked to note 1.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let pub_struct = vault
        .create_document(CreateDocumentRequest {
            text: "Public note 3 later linked structurally to vault_only.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: pub_hop2.id.clone(),
            target_id: pub_hop1.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            rationale: Some("public causal chain".into()),
            valid_from: None,
        })
        .unwrap();

    let mut v1 = [0.0_f32; EMBEDDING_DIM];
    v1[0] = 1.0;
    let mut v2 = [0.0_f32; EMBEDDING_DIM];
    v2[1] = 1.0;
    let mut v3 = [0.0_f32; EMBEDDING_DIM];
    v3[2] = 1.0;
    vault
        .upsert_semantic_embedding(&pub_hop1.id, &v1, "test-central-purge")
        .unwrap();
    vault
        .upsert_semantic_embedding(&pub_hop2.id, &v2, "test-central-purge")
        .unwrap();
    vault
        .upsert_semantic_embedding(&pub_struct.id, &v3, "test-central-purge")
        .unwrap();

    // Verify embeddings exist and recall before linking to `vault_only`.
    let pre = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(10),
            query_embedding: Some(v1.to_vec()),
        })
        .unwrap();
    assert!(pre.items.iter().any(|i| i.node.id == pub_hop1.id));

    // Link `vo_root -> pub_hop1` via Causal arrow AND `vo_root -> pub_struct` via Structural arrow.
    vault
        .create_arrow(CreateArrowRequest {
            source_id: vo_root.id.clone(),
            target_id: pub_hop1.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            rationale: Some("inherit vault_only across causal edge".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: vo_root.id.clone(),
            target_id: pub_struct.id.clone(),
            role: ArrowRole::Structural,
            arrow_type: ArrowType::Contains,
            rationale: Some("inherit vault_only across structural edge".into()),
            valid_from: None,
        })
        .unwrap();

    for nid in [&pub_hop1.id, &pub_hop2.id, &pub_struct.id] {
        assert_eq!(
            vault.effective_visibility(nid).unwrap(),
            Some(Visibility::VaultOnly)
        );
    }

    // Verify `v8_embedding_meta` and `nodes_semantic_vec` rows are completely purged on disk.
    {
        let conn = open_raw_sqlcipher(&db_path);
        let meta_left: i64 = conn
            .query_row("SELECT count(*) FROM v8_embedding_meta", [], |r| r.get(0))
            .unwrap();
        let vec_left: i64 = conn
            .query_row("SELECT count(*) FROM nodes_semantic_vec", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            meta_left, 0,
            "inherited vault_only nodes must be purged from v8_embedding_meta"
        );
        assert_eq!(
            vec_left, 0,
            "inherited vault_only nodes must be purged from nodes_semantic_vec"
        );
    }

    for qv in [&v1, &v2, &v3] {
        let hit = vault
            .search_field(SearchFieldRequest {
                query: "zzznomatch".into(),
                kinds: None,
                as_of: Some(now_ms() + 10_000),
                min_score: Some(0.1),
                limit: Some(10),
                query_embedding: Some(qv.to_vec()),
            })
            .unwrap();
        assert!(hit.items.is_empty());
    }
    vault.close().unwrap();
}

#[test]
fn save_essay_draft_rejects_off_the_record_and_shredded_in_local_meta() {
    let vault = mem_vault();
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Draft essay root".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    for forbidden in [
        json!({ "off_the_record": true }),
        json!({ "off_the_record": false }),
        json!({ "shredded": true }),
        json!({ "title": "Sneaky", "shredded": false }),
    ] {
        let err = vault
            .save_essay_draft(SaveEssayDraftRequest {
                doc_id: doc.id.clone(),
                blocks: vec![EssayDraftBlockInput {
                    block_id: "b0".into(),
                    ordinal: Some(0),
                    content: "Paragraph one".into(),
                    kind: None,
                }],
                automerge_doc_base64: None,
                head_hash: None,
                local_meta: Some(forbidden.clone()),
            })
            .unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidInput(_)),
            "save_essay_draft must reject {forbidden}, got: {err:?}"
        );
    }

    // Benign `local_meta` succeeds cleanly.
    let ok = vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: doc.id.clone(),
            blocks: vec![EssayDraftBlockInput {
                block_id: "b0".into(),
                ordinal: Some(0),
                content: "Clean paragraph".into(),
                kind: None,
            }],
            automerge_doc_base64: None,
            head_hash: None,
            local_meta: Some(json!({ "title": "Clean Essay" })),
        })
        .unwrap();
    assert_eq!(ok.doc_id, doc.id);
}

#[test]
fn provider_prefixed_model_aliases_share_per_model_cap_for_propose_node_and_propose_arrow() {
    let providers = [
        "anthropic/claude-sonnet-5-5",
        "openrouter/claude-sonnet-5-5",
        "anthropic/claude-sonnet-5-5",
        "openrouter/claude-sonnet-5-5",
        "anthropic/claude-sonnet-5-5",
    ];

    // 1. `propose_node`: 5 alternating provider-prefixed calls succeed; 6th under either provider
    //    (or bare name) MUST fail with `OverBudget { open: 5, max: 5 }`.
    {
        let vault = mem_vault();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "claude-sonnet-5-5".into(),
                max_profile: Some("summoned".into()),
                comment_only: None,
                max_open_cards: None,
                cooldown_ms: None,
                auto_adapt: Some(false),
            })
            .unwrap();
        let anchor = vault
            .create_document(CreateDocumentRequest {
                text: "Anchor document for aliased propose_node cap test.".into(),
                kind: Some(NodeKind::Block),
                visibility: Some(Visibility::Public),
                meta: None,
                local_meta: None,
            })
            .unwrap();

        for (i, model) in providers.iter().enumerate() {
            vault
                .propose_node(ProposeNodeRequest {
                    kind: NodeKind::Block,
                    content: format!("Aliased model proposal node #{i}"),
                    parent_id: None,
                    proposed_arrows: vec![ProposedNodeArrowInput {
                        target_id: anchor.id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("aliased node link #{i}"),
                    }],
                    model: Some((*model).into()),
                })
                .unwrap();
        }
        for blocked_model in [
            "openrouter/claude-sonnet-5-5",
            "anthropic/claude-sonnet-5-5",
            "claude-sonnet-5-5",
        ] {
            let err = vault
                .propose_node(ProposeNodeRequest {
                    kind: NodeKind::Block,
                    content: format!("6th aliased proposal via {blocked_model}"),
                    parent_id: None,
                    proposed_arrows: vec![ProposedNodeArrowInput {
                        target_id: anchor.id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: "should hit shared 5/hr cap".into(),
                    }],
                    model: Some(blocked_model.into()),
                })
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    McpToolError::OverBudget {
                        open: 5,
                        max: 5,
                        ..
                    }
                ),
                "expected OverBudget(5/5) for {blocked_model}, got: {err:?}"
            );
        }
    }

    // 2. `propose_arrow_for_model`: 5 alternating provider-prefixed arrows succeed; 6th under
    //    either provider (or bare name) MUST hit the shared `5/hr` cap.
    {
        let vault = mem_vault();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "claude-sonnet-5-5".into(),
                max_profile: Some("summoned".into()),
                comment_only: None,
                max_open_cards: None,
                cooldown_ms: None,
                auto_adapt: Some(false),
            })
            .unwrap();
        let mut docs = Vec::new();
        for i in 0..8usize {
            docs.push(
                vault
                    .create_document(CreateDocumentRequest {
                        text: format!("Anchor document #{i} for alias arrow cap test."),
                        kind: Some(NodeKind::Block),
                        visibility: Some(Visibility::Public),
                        meta: None,
                        local_meta: None,
                    })
                    .unwrap(),
            );
        }
        for (i, model) in providers.iter().enumerate() {
            vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id: docs[i].id.clone(),
                        target_id: docs[i + 1].id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("aliased arrow #{i}"),
                    },
                    Some(model),
                )
                .unwrap();
        }
        for (j, blocked_model) in [
            "openrouter/claude-sonnet-5-5",
            "anthropic/claude-sonnet-5-5",
            "claude-sonnet-5-5",
        ]
        .iter()
        .enumerate()
        {
            let err = vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id: docs[5].id.clone(),
                        target_id: docs[6 + (j % 2)].id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("6th aliased arrow via {blocked_model}"),
                    },
                    Some(blocked_model),
                )
                .unwrap_err();
            assert!(
                matches!(&err, StoreError::InvalidInput(msg) if msg.contains("proposal budget exhausted")),
                "expected shared 5/hr arrow budget error for {blocked_model}, got: {err:?}"
            );
        }
    }
}

#[test]
fn model_none_multi_slash_and_multi_alias_posture_policy_fail_closed() {
    // 1. Multi-slash gateway IDs and trailing/empty slash normalization.
    assert_eq!(
        normalize_model_id("claude-sonnet-5-5/").unwrap(),
        "claude-sonnet-5-5"
    );
    assert_eq!(
        normalize_model_id("/OpenRouter//Anthropic/Claude-Sonnet-5-5/").unwrap(),
        "openrouter/anthropic/claude-sonnet-5-5"
    );
    assert!(normalize_model_id("///").is_err());
    assert!(model_matches(
        "openrouter/anthropic/claude-sonnet-5-5",
        "claude-sonnet-5-5"
    ));
    assert!(model_matches(
        "openrouter/anthropic/claude-sonnet-5-5",
        "anthropic/claude-sonnet-5-5"
    ));

    // 2a. `Some(model) -> None` cannot double-spend a throttled model's `5/hr` cap in `propose_node`.
    {
        let vault = mem_vault();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "claude-sonnet-5-5".into(),
                max_profile: Some("summoned".into()),
                comment_only: None,
                max_open_cards: None,
                cooldown_ms: None,
                auto_adapt: Some(false),
            })
            .unwrap();
        let eff_gw = vault
            .effective_model_policy("openrouter/anthropic/claude-sonnet-5-5")
            .unwrap();
        assert_eq!(eff_gw.effective_profile, "summoned");

        let anchor = vault
            .create_document(CreateDocumentRequest {
                text: "Anchor for Some->None propose_node cap.".into(),
                kind: Some(NodeKind::Block),
                visibility: Some(Visibility::Public),
                meta: None,
                local_meta: None,
            })
            .unwrap();

        let sequence: [Option<&str>; 5] = [
            Some("anthropic/claude-sonnet-5-5"),
            Some("openrouter/anthropic/claude-sonnet-5-5"),
            Some("claude-sonnet-5-5/"),
            None,
            None,
        ];
        for (i, m) in sequence.iter().enumerate() {
            vault
                .propose_node(ProposeNodeRequest {
                    kind: NodeKind::Block,
                    content: format!("Mixed Some/None node #{i}"),
                    parent_id: None,
                    proposed_arrows: vec![ProposedNodeArrowInput {
                        target_id: anchor.id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("mixed node {i}"),
                    }],
                    model: m.map(str::to_owned),
                })
                .unwrap();
        }
        for blocked in [
            None,
            Some("anthropic/claude-sonnet-5-5"),
            Some("openrouter/anthropic/claude-sonnet-5-5/"),
        ] {
            let err = vault
                .propose_node(ProposeNodeRequest {
                    kind: NodeKind::Block,
                    content: format!("6th mixed proposal via {blocked:?}"),
                    parent_id: None,
                    proposed_arrows: vec![ProposedNodeArrowInput {
                        target_id: anchor.id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: "must hit 5/hr".into(),
                    }],
                    model: blocked.map(str::to_owned),
                })
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    McpToolError::OverBudget {
                        open: 5,
                        max: 5,
                        ..
                    }
                ),
                "Some->None 6th propose_node ({blocked:?}) must hit OverBudget(5/5), got: {err:?}"
            );
        }
    }

    // 2b. `None -> Some(model)` cannot double-spend in `propose_node` or `propose_arrow_for_model`.
    {
        let vault = mem_vault();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "claude-sonnet-5-5".into(),
                max_profile: Some("summoned".into()),
                comment_only: None,
                max_open_cards: None,
                cooldown_ms: None,
                auto_adapt: Some(false),
            })
            .unwrap();
        let mut docs = Vec::new();
        for i in 0..8usize {
            docs.push(
                vault
                    .create_document(CreateDocumentRequest {
                        text: format!("Anchor #{i} for None->Some arrow cap."),
                        kind: Some(NodeKind::Block),
                        visibility: Some(Visibility::Public),
                        meta: None,
                        local_meta: None,
                    })
                    .unwrap(),
            );
        }

        // First 3 arrows unlabelled (`None`), next 2 via multi-slash gateway & trailing-slash alias.
        let arrow_seq: [Option<&str>; 5] = [
            None,
            None,
            None,
            Some("openrouter/anthropic/claude-sonnet-5-5"),
            Some("claude-sonnet-5-5/"),
        ];
        for (i, m) in arrow_seq.iter().enumerate() {
            vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id: docs[i].id.clone(),
                        target_id: docs[i + 1].id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("none-to-some arrow #{i}"),
                    },
                    *m,
                )
                .unwrap();
        }
        for (j, blocked) in [
            None,
            Some("anthropic/claude-sonnet-5-5"),
            Some("openrouter/anthropic/claude-sonnet-5-5/"),
        ]
        .iter()
        .enumerate()
        {
            let err = vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id: docs[5].id.clone(),
                        target_id: docs[6 + (j % 2)].id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("6th arrow via {blocked:?}"),
                    },
                    *blocked,
                )
                .unwrap_err();
            assert!(
                matches!(&err, StoreError::InvalidInput(msg) if msg.contains("proposal budget exhausted")),
                "None->Some 6th propose_arrow ({blocked:?}) must hit shared 5/hr cap, got: {err:?}"
            );
        }
    }

    // 3. Multi-alias explicit policies AND split empirical postures fail closed to the strictest
    //    throttle across all provider prefixes (`bedrock/X`, `openrouter/X`, `anthropic/X`, `X`).
    {
        let vault = mem_vault();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "anthropic/claude-haiku-4".into(),
                max_profile: Some("summoned".into()),
                comment_only: Some(true),
                max_open_cards: Some(1),
                cooldown_ms: Some(300_000),
                auto_adapt: Some(true),
            })
            .unwrap();
        vault
            .set_model_posture_policy(SetModelPosturePolicyRequest {
                model: "openrouter/claude-haiku-4".into(),
                max_profile: Some("revising".into()),
                comment_only: Some(false),
                max_open_cards: Some(3),
                cooldown_ms: Some(1_000),
                auto_adapt: Some(false),
            })
            .unwrap();

        for probe in [
            "bedrock/claude-haiku-4",
            "claude-haiku-4",
            "openrouter/anthropic/claude-haiku-4",
            "openrouter/claude-haiku-4",
        ] {
            let eff = vault.effective_model_policy(probe).unwrap();
            assert_eq!(
                eff.effective_profile, "summoned",
                "multi-alias policy for {probe} must fail closed to strictest max_profile"
            );
            assert!(
                eff.comment_only,
                "multi-alias policy for {probe} must fail closed to comment_only=true"
            );
            assert_eq!(
                eff.max_open_cards, 1,
                "multi-alias policy for {probe} must fail closed to min max_open_cards"
            );
            assert!(
                eff.auto_adapt,
                "multi-alias policy for {probe} must preserve auto_adapt=true"
            );
        }

        // Split rejections across two provider prefixes: 2 pruned under `anthropic/deepseek-r2` +
        // 2 pruned under `openrouter/deepseek-r2` (individually sample_size=2 < 3, summed=4 >= 3!).
        let mut docs = Vec::new();
        for i in 0..6usize {
            docs.push(
                vault
                    .create_document(CreateDocumentRequest {
                        text: format!("Split-rejection test doc #{i}."),
                        kind: Some(NodeKind::Block),
                        visibility: Some(Visibility::Public),
                        meta: None,
                        local_meta: None,
                    })
                    .unwrap(),
            );
        }
        for (i, m) in [
            "anthropic/deepseek-r2",
            "anthropic/deepseek-r2",
            "openrouter/deepseek-r2",
            "openrouter/deepseek-r2",
        ]
        .iter()
        .enumerate()
        {
            let a = vault
                .propose_arrow_for_model(
                    ProposeArrowRequest {
                        source_id: docs[i].id.clone(),
                        target_id: docs[i + 1].id.clone(),
                        role: ArrowRole::Associative,
                        arrow_type: ArrowType::Supports,
                        rationale: format!("split rejection #{i}"),
                    },
                    Some(m),
                )
                .unwrap();
            vault
                .attest_arrow(AttestArrowRequest {
                    arrow_id: a.id,
                    standing: AttestationStanding::Pruned,
                    valid_until: None,
                })
                .unwrap();
        }

        for probe in [
            "bedrock/deepseek-r2",
            "openrouter/deepseek-r2",
            "anthropic/deepseek-r2",
            "deepseek-r2",
            "openrouter/anthropic/deepseek-r2",
        ] {
            let eff = vault.effective_model_policy(probe).unwrap();
            assert!(
                eff.auto_adapted,
                "split rejections across providers must trigger auto_adapted throttling for {probe}; got: {eff:?}"
            );
            assert!(
                eff.comment_only,
                "split rejections must enforce comment_only=true for {probe}"
            );
        }
    }
}

#[test]
fn reply_pruned_and_off_the_record_excluded_from_meme_web_lineage_friction_and_active() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("pass4_readability_surfaces.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let now = now_ms();

    // 1. `query_meme_web`: reply-pruned root essay and reply-pruned `#meme` are excluded.
    let essay_keep = vault
        .create_document(CreateDocumentRequest {
            text: "Kept essay root on #hypergraph topologies.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Kept Hypergraph Essay" })),
        })
        .unwrap();
    let essay_pruned = vault
        .create_document(CreateDocumentRequest {
            text: "Pruned essay root on #hypergraph topologies.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Reply-Pruned Essay" })),
        })
        .unwrap();
    let meme_keep = vault
        .ensure_meme(EnsureMemeRequest {
            label: "hypergraph".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let meme_pruned = vault
        .ensure_meme(EnsureMemeRequest {
            label: "secret_pruned_meme".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    vault
        .create_arrow(CreateArrowRequest {
            source_id: meme_keep.id.clone(),
            target_id: essay_keep.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:thesis_of".into()),
            rationale: Some("hypergraph is thesis of kept essay".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: meme_keep.id.clone(),
            target_id: essay_pruned.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:thesis_of".into()),
            rationale: Some("hypergraph is thesis of pruned essay".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: meme_pruned.id.clone(),
            target_id: essay_keep.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("stet:thesis_of".into()),
            rationale: Some("soon-pruned meme is thesis of kept essay".into()),
            valid_from: None,
        })
        .unwrap();

    // Tombstone `essay_pruned` AND `meme_pruned` via human-pruned `causal.replies_to` arrows.
    for target in [&essay_pruned.id, &meme_pruned.id] {
        let ra = vault
            .create_arrow(CreateArrowRequest {
                source_id: target.clone(),
                target_id: essay_keep.id.clone(),
                role: ArrowRole::Causal,
                arrow_type: ArrowType::RepliesTo,
                rationale: Some("human reply tombstone".into()),
                valid_from: None,
            })
            .unwrap();
        vault
            .attest_arrow(AttestArrowRequest {
                arrow_id: ra.id,
                standing: AttestationStanding::Pruned,
                valid_until: None,
            })
            .unwrap();
    }

    let web = vault
        .query_meme_web(MemeWebQueryRequest {
            essay_filters: vec!["Kept Hypergraph Essay".into(), "Reply-Pruned Essay".into()],
            grounding: None,
            query: None,
            include_prompt_quotes: Some(false),
            limit: Some(50),
        })
        .unwrap();
    assert!(
        web.essays
            .iter()
            .any(|e| e.title == "Kept Hypergraph Essay"),
        "kept essay must appear in meme web"
    );
    assert!(
        !web.essays.iter().any(|e| e.title == "Reply-Pruned Essay"),
        "reply-pruned essay must be excluded from meme web"
    );
    assert!(
        web.memes.iter().any(|m| m.id == meme_keep.id),
        "kept meme must appear in meme web"
    );
    assert!(
        !web.memes.iter().any(|m| m.id == meme_pruned.id),
        "reply-pruned meme must be excluded from meme web"
    );

    // 2. `replay_node_lineage` and `get_recent_friction_events`: reply-pruned `trace_gloss` and
    //    numeric `off_the_record: 1` `l2_burst` snapshot children must be excluded!
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: essay_keep.id.clone(),
            block_id: "blk-1".into(),
            kind: ProjectionKind::Paragraph,
            content: "Live draft paragraph.".into(),
            head_hash: "h1".into(),
            updated_at: now,
        })
        .unwrap();

    let gloss_keep = "gloss_keep_pass4".to_owned();
    let gloss_pruned = "gloss_pruned_pass4".to_owned();
    let burst_keep = "burst_keep_pass4".to_owned();
    let burst_otr = "burst_otr_pass4".to_owned();
    for (nid, kind, content, meta) in [
        (
            &gloss_keep,
            NodeKind::TraceGloss,
            "Kept revision gloss",
            json!({ "block_id": "blk-1", "gloss_kind": "refinement", "burst_id": 7 }),
        ),
        (
            &gloss_pruned,
            NodeKind::TraceGloss,
            "Reply-pruned secret gloss",
            json!({ "block_id": "blk-1", "gloss_kind": "refinement", "burst_id": 7 }),
        ),
        (
            &burst_keep,
            NodeKind::Snapshot,
            "Kept burst snapshot",
            json!({
                "snapshot_role": "l2_burst",
                "burst": { "block_id": "blk-1", "burst_ord": 1, "high_friction": true, "posture": "revision" }
            }),
        ),
        (
            &burst_otr,
            NodeKind::Snapshot,
            "Off-the-record burst snapshot",
            json!({
                "snapshot_role": "l2_burst",
                "burst": { "block_id": "blk-1", "burst_ord": 2, "high_friction": true, "posture": "revision" }
            }),
        ),
    ] {
        vault
            .insert_node(NewNode {
                id: nid.clone(),
                kind,
                author_pubkey: root_pk.clone(),
                parent_id: Some(essay_keep.id.clone()),
                span: None,
                content: content.into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(meta.to_string()),
                created_at: now + 10,
            })
            .unwrap();
    }
    let gp_arrow = vault
        .create_arrow(CreateArrowRequest {
            source_id: gloss_pruned.clone(),
            target_id: gloss_keep.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            rationale: Some("prune gloss via reply tombstone".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: gp_arrow.id,
            standing: AttestationStanding::Pruned,
            valid_until: None,
        })
        .unwrap();

    // Mark `burst_otr` with numeric `{"off_the_record": 1}` (testing SQLite/Rust parity) and
    // create a `doc_otr_num` with `{"off_the_record": 1}` plus a `v8_bursts` row for friction events.
    let doc_otr_num = vault
        .create_document(CreateDocumentRequest {
            text: "Numeric off_the_record doc.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    {
        let conn = open_raw_sqlcipher(&db_path);
        conn.execute(
            "UPDATE nodes SET local_meta_json = '{\"off_the_record\":1}' WHERE id IN (?1, ?2)",
            rusqlite::params![burst_otr, doc_otr_num.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO v8_bursts(burst_id, doc_id, block_id, tx_first, tx_last, \
                                   t_start_hw_us, t_end_hw_us, close_reason, high_friction, \
                                   is_revision, paste_bytes, snapshot_json, created_at) \
             VALUES (7, ?1, 'blk-1', 1, 2, 100, 200, 'pause', 1, 1, 0, '{}', ?2)",
            rusqlite::params![essay_keep.id, now + 20],
        )
        .unwrap();
    }

    let lineage = vault
        .replay_node_lineage(LineageRequest {
            doc_id: essay_keep.id.clone(),
            block_id: "blk-1".into(),
        })
        .unwrap();
    let lineage_ids: Vec<&str> = lineage
        .lineage
        .iter()
        .map(|l| l.lineage_id.as_str())
        .collect();
    assert!(lineage_ids.contains(&gloss_keep.as_str()));
    assert!(lineage_ids.contains(&burst_keep.as_str()));
    assert!(
        !lineage_ids.contains(&gloss_pruned.as_str()),
        "reply-pruned trace_gloss must be excluded from replay_node_lineage"
    );
    assert!(
        !lineage_ids.contains(&burst_otr.as_str()),
        "off_the_record l2_burst must be excluded from replay_node_lineage"
    );

    let friction = vault
        .get_recent_friction_events(FrictionRequest {
            doc_id: essay_keep.id.clone(),
            limit: Some(10),
        })
        .unwrap();
    assert_eq!(friction.events.len(), 1);
    let fric_ids: Vec<&str> = friction.events[0]
        .lineage
        .iter()
        .map(|l| l.lineage_id.as_str())
        .collect();
    assert!(fric_ids.contains(&gloss_keep.as_str()));
    assert!(
        !fric_ids.contains(&gloss_pruned.as_str()),
        "reply-pruned trace_gloss must be excluded from get_recent_friction_events"
    );

    // 3. Active Mode `ensure_doc_readable_in_conn` (via `active_prepare`) rejects BOTH reply-pruned
    //    AND `off_the_record: 1` documents with `StoreError::PostNotFound`.
    for hidden_doc in [&essay_pruned.id, &doc_otr_num.id] {
        let err = vault.active_prepare(hidden_doc, 1).unwrap_err();
        assert!(
            matches!(err, StoreError::PostNotFound(_)),
            "active_prepare must reject hidden/reply-pruned/off_the_record doc {hidden_doc} with PostNotFound, got: {err:?}"
        );
    }
    vault.close().unwrap();
}

#[test]
fn shredded_document_blocked_across_all_write_paths_and_create_document_guards() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shredded_write_guards.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let now = now_ms();

    // 1. `create_document` rejects `shredded` and non-boolean `off_the_record` (e.g. `1`, `"true"`).
    for bad_lm in [
        json!({ "shredded": true }),
        json!({ "shredded": false }),
        json!({ "off_the_record": 1 }),
        json!({ "off_the_record": "true" }),
    ] {
        let err = vault
            .create_document(CreateDocumentRequest {
                text: "Invalid local_meta doc".into(),
                kind: Some(NodeKind::Block),
                visibility: Some(Visibility::Public),
                meta: None,
                local_meta: Some(bad_lm.clone()),
            })
            .unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidInput(_)),
            "create_document must reject local_meta={bad_lm}, got: {err:?}"
        );
    }

    // 2. `upsert_live_projection` populates `live_projections.visibility` from `effective_visibility`
    //    (never leaving `visibility` NULL on a `vault_only` / `off_the_record` document).
    let vo_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Private scratchpad".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: vo_doc.id.clone(),
            block_id: "b0".into(),
            kind: ProjectionKind::Paragraph,
            content: "Private text".into(),
            head_hash: "h0".into(),
            updated_at: now,
        })
        .unwrap();
    {
        let conn = open_raw_sqlcipher(&db_path);
        let lp_vis: Option<String> = conn
            .query_row(
                "SELECT visibility FROM live_projections WHERE doc_id = ?1 AND block_id = 'b0'",
                rusqlite::params![vo_doc.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(lp_vis.as_deref(), Some("vault_only"));
    }

    // 3. Shred a document and assert EVERY sibling write path refuses mutation/resurrection.
    let doc = vault
        .create_document(CreateDocumentRequest {
            text: "Ephemeral scratchpad to be shredded".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: doc.id.clone(),
            block_id: "b0".into(),
            kind: ProjectionKind::Paragraph,
            content: "Sensitive draft text".into(),
            head_hash: "hs".into(),
            updated_at: now,
        })
        .unwrap();
    vault
        .shred_scratchpad(ShredScratchpadRequest {
            doc_id: doc.id.clone(),
        })
        .unwrap();

    assert!(matches!(
        vault.set_visibility(&doc.id, Visibility::Public),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.prune_or_restore_node(&doc.id, true),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.prune_or_restore_node(&doc.id, false),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.update_local_meta(&doc.id, json!({ "title": "Resurrected" })),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.set_off_the_record(SetOffTheRecordRequest {
            doc_id: doc.id.clone(),
            enabled: false,
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.upsert_live_projection(NewLiveProjection {
            doc_id: doc.id.clone(),
            block_id: "b1".into(),
            kind: ProjectionKind::Paragraph,
            content: "Resurrected block".into(),
            head_hash: "hr".into(),
            updated_at: now + 1,
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.settle_live_projections(SettleRequest {
            doc_id: doc.id.clone(),
            block_ids: vec![],
        }),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.settle_edition(SettleEditionRequest {
            doc_id: doc.id.clone(),
            trace: None,
        }),
        Err(StoreError::InvalidInput(_))
    ));
    let trace_err = vault
        .ingest_trace(json!({
            "doc_id": doc.id,
            "session_id": "cm6_human",
            "batch_seq": 1,
            "seal_open_burst": true,
            "events": [{
                "hw_ts_us": 40_000_000,
                "block_id": "b0",
                "edit": { "inserted": "resurrected text", "deleted": "" },
                "block_text": "resurrected text"
            }]
        }))
        .unwrap_err();
    assert!(
        matches!(&trace_err, StoreError::InvalidInput(msg) if msg.contains("shredded")),
        "ingest_trace must reject shredded scratchpad, got: {trace_err:?}"
    );
    assert!(matches!(
        vault.cite_external_source(CiteExternalSourceRequest {
            doc_id: doc.id.clone(),
            block_id: Some("b0".into()),
            quote_text: "Quoted line".into(),
            source_title: Some("Title".into()),
            source_url: None,
            author_label: None,
            stance: None,
        }),
        Err(StoreError::InvalidInput(_))
    ));

    vault.close().unwrap();
}

#[test]
fn vault_only_targeted_vector_purge_preserves_public_vectors_and_scales_linearly() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("targeted_vec_purge.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();

    // Seed 100 embedded unrelated public nodes.
    let mut public_ids = Vec::with_capacity(100);
    let mut pub_vec = [0.0_f32; EMBEDDING_DIM];
    pub_vec[0] = 1.0;
    for i in 0..100usize {
        let d = vault
            .create_document(CreateDocumentRequest {
                text: format!("Unrelated public embedded essay #{i}."),
                kind: Some(NodeKind::Block),
                visibility: Some(Visibility::Public),
                meta: None,
                local_meta: None,
            })
            .unwrap();
        vault
            .upsert_semantic_embedding(&d.id, &pub_vec, "test-targeted")
            .unwrap();
        public_ids.push(d.id);
    }

    // Seed 2 embedded public nodes linked to each other + 1 `vault_only` root.
    let vo_root = vault
        .create_document(CreateDocumentRequest {
            text: "Private vault_only anchor.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let affected_1 = vault
        .create_document(CreateDocumentRequest {
            text: "Affected node 1.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let affected_2 = vault
        .create_document(CreateDocumentRequest {
            text: "Affected node 2.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: affected_2.id.clone(),
            target_id: affected_1.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            rationale: Some("affected chain".into()),
            valid_from: None,
        })
        .unwrap();

    let mut aff_vec = [0.0_f32; EMBEDDING_DIM];
    aff_vec[7] = 1.0;
    vault
        .upsert_semantic_embedding(&affected_1.id, &aff_vec, "test-targeted")
        .unwrap();
    vault
        .upsert_semantic_embedding(&affected_2.id, &aff_vec, "test-targeted")
        .unwrap();

    // Link `vo_root -> affected_1`: targeted O(|affected|) purge removes ONLY `affected_1` and
    // `affected_2` while leaving all 100 unrelated public embeddings intact!
    let t0 = std::time::Instant::now();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: vo_root.id.clone(),
            target_id: affected_1.id.clone(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            rationale: Some("trigger targeted vault_only vector purge".into()),
            valid_from: None,
        })
        .unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "targeted O(|affected|) vault_only propagation should be fast, took {elapsed:?}"
    );

    {
        let conn = open_raw_sqlcipher(&db_path);
        let meta_count: i64 = conn
            .query_row("SELECT count(*) FROM v8_embedding_meta", [], |r| r.get(0))
            .unwrap();
        let vec_count: i64 = conn
            .query_row("SELECT count(*) FROM nodes_semantic_vec", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            meta_count, 100,
            "all 100 public embedding_meta rows must remain"
        );
        assert_eq!(
            vec_count, 100,
            "all 100 public semantic vectors must remain"
        );
        for aid in [&affected_1.id, &affected_2.id] {
            let left: i64 = conn
                .query_row(
                    "SELECT count(*) FROM v8_embedding_meta WHERE node_id = ?1",
                    rusqlite::params![aid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(left, 0, "affected node {aid} must be purged");
        }
    }

    // Verify affected vector no longer recalls anything while public vector still recalls.
    let aff_hits = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(10),
            query_embedding: Some(aff_vec.to_vec()),
        })
        .unwrap();
    assert!(aff_hits.items.is_empty());

    let pub_hits = vault
        .search_field(SearchFieldRequest {
            query: "zzznomatch".into(),
            kinds: None,
            as_of: Some(now_ms() + 10_000),
            min_score: Some(0.1),
            limit: Some(5),
            query_embedding: Some(pub_vec.to_vec()),
        })
        .unwrap();
    assert_eq!(pub_hits.items.len(), 5);
    assert!(public_ids.contains(&pub_hits.items[0].node.id));
    vault.close().unwrap();
}
