//! Security, privacy-boundary, and correctness regression tests for `stet-vault` v8.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::embedding::normalize_embedding_model_id;
use stet_vault::v8::mcp_tools::MAX_OPEN_PROPOSALS_PER_NODE;
use stet_vault::v8::signing::{
    canonicalize_jcs, domain_content_id, unsigned_attestation_payload, DOMAIN_ATTESTATION_V1,
};
use stet_vault::v8::{
    evaluate_sensor_burst, now_ms, parse_mermaid_credo, restore_encrypted_snapshot,
    strip_stylometric_trace_meta, AlignMemesRequest, ArrowRole, ArrowStatus, ArrowType,
    AttestArrowRequest, AttestationStanding, AuthorRole, BackupManifest, BackupVaultRequest,
    BurstGraphRequest, CiteExternalSourceRequest, CreateArrowRequest, CreateDocumentRequest,
    EnsureMemeRequest, EssayDraftBlockInput, LoadEssayAutomergeRequest, MarginCardAction,
    MarginCardDecision, McpToolError, MemeQuoteGloss, MemeWebQueryRequest, MintQuoteSpanRequest,
    ModelRoleSlot, NewArrow, NewLiveProjection, NewMarginCardProposal, NewNode, NodeKind,
    PreparedTurnNode, PreviewSettleRequest, ProjectionKind, ProposeArrowRequest,
    ProposeNodeRequest, ProposedNodeArrowInput, QuoteProvenance, ResolveMarginCardRequest,
    RootEntropy, SaveEssayDraftRequest, SensorKeyEvent, SensorKeyKind, SetModelRoutingRequest,
    SetOffTheRecordRequest, SettleEditionRequest, SettleRequest, ShredScratchpadRequest,
    StagePromptTraceRequest, SuperpositionRequest, TimeWindow, TopicBriefRequest, Vault,
    Visibility, MAX_PROPOSED_BOT_NODES_PER_HOUR,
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
            },
            SensorKeyEvent {
                t_us: 1_100_000,
                kind: SensorKeyKind::Paste,
                chars: 60,
                app: "Antigravity".into(),
            },
            SensorKeyEvent {
                t_us: 1_200_000,
                kind: SensorKeyKind::Delete,
                chars: 10,
                app: "Antigravity".into(),
            },
            SensorKeyEvent {
                t_us: 1_300_000,
                kind: SensorKeyKind::Undo,
                chars: 1,
                app: "Antigravity".into(),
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
            },
            SensorKeyEvent {
                t_us: 1_150_000,
                kind: SensorKeyKind::Paste,
                chars: 10,
                app: "Antigravity".into(),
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
