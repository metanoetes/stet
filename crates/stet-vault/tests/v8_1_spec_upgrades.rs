//! Headless verification gates for Stet `v8.1` Specification Upgrades (`WP-U1` – `WP-U5`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

use serde_json::json;

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::embedding::{is_loopback_host, project_to_unit_384, EMBEDDING_DIM};
use stet_vault::v8::{
    AddTasteRuleRequest, ArrowRole, ArrowStatus, ArrowType, AuthorRole, CompileOntologyRequest,
    CreateArrowRequest, CreateDocumentRequest, EmbedderConfig, EnsureMemeRequest,
    EssayDraftBlockInput, HttpQueryEmbedder, McpToolError, NewArrow, NewArrowWitness, NewNode,
    NodeKind, PreviewSettleRequest, ProposeNodeRequest, ProposedNodeArrowInput, QueryEmbedder,
    ReanalyzeTasteRequest, RootEntropy, SaveEssayDraftRequest, SearchFieldRequest,
    TopicBriefRequest, TopologyLens, Vault, Visibility, WalkArrowsRequest,
};

const KEY: [u8; 32] = [0x67; 32];
const ENTROPY: [u8; 32] = [0x23; 32];

fn mem_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

/// Deterministic scripted local semantic embedder (zero OS sockets, works in strict sandboxes)
/// where concept cluster 0 ("cofounder" / "startup" / "equity") aligns along axis 0.
struct ScriptedLoopbackEmbedder {
    model_name: String,
    calls: Arc<AtomicUsize>,
}

impl QueryEmbedder for ScriptedLoopbackEmbedder {
    fn model(&self) -> &str {
        &self.model_name
    }
    fn is_remote(&self) -> bool {
        false
    }
    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut out = Vec::with_capacity(texts.len());
        for raw in texts {
            let lower = raw.to_ascii_lowercase();
            let mut vec = vec![0.0_f32; 512]; // 512-d Matryoshka -> projected to unit 384-d
            if lower.contains("startup") || lower.contains("cofounder") || lower.contains("equity")
            {
                vec[0] = 0.96;
                vec[1] = 0.28;
            } else {
                vec[2] = 1.0;
            }
            out.push(project_to_unit_384(&vec).expect("unit 384"));
        }
        Ok(out)
    }
}

#[test]
fn wp_u1_homogeneous_daemon_embedder_excludes_bursts_blocks_remote_leaks_and_switches_spaces() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // 1. Insert one public block, one `vault_only` block, one `l2_burst` snapshot, and one `tool_run`.
    vault
        .insert_node(NewNode {
            id: "pub_startup".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Splitting founder equity cleanly prevented years of resentment.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "priv_secret".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Private medical journal entry.".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_001,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "raw_burst_1".into(),
            kind: NodeKind::Snapshot,
            author_pubkey: root_pk.clone(),
            parent_id: Some("pub_startup".into()),
            span: None,
            content: "Splitting founder equi".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"snapshot_role": "l2_burst"}).to_string()),
            created_at: 1_002,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "tool_log_1".into(),
            kind: NodeKind::ToolRun,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "cargo test founder equity".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_003,
        })
        .unwrap();

    // `l2_burst`, `tool_run`, and `vault_only` cannot be semantically embedded.
    let dummy_vec = vec![1.0_f32; EMBEDDING_DIM];
    assert!(vault
        .upsert_semantic_embedding("raw_burst_1", &dummy_vec, "m1")
        .is_err());
    assert!(vault
        .upsert_semantic_embedding("tool_log_1", &dummy_vec, "m1")
        .is_err());
    assert!(matches!(
        vault.upsert_semantic_embedding("priv_secret", &dummy_vec, "m1"),
        Err(StoreError::VaultOnly(_))
    ));

    // 2. Verify HTTP loopback vs remote classification + configure scripted daemon embedder
    //    (1 backfill batch call + 1 query call = 2 calls; repeat query hits LRU cache!).
    assert!(is_loopback_host("127.0.0.1"));
    assert!(is_loopback_host("localhost"));
    assert!(is_loopback_host("[::1]"));
    assert!(!is_loopback_host("api.openai.com"));
    let loopback_http = HttpQueryEmbedder::from_config(&EmbedderConfig {
        endpoint: "http://127.0.0.1:11434/api/embed".into(),
        api_key: None,
        model: Some("nomic-embed-text".into()),
        query_timeout_ms: Some(1_500),
        allow_remote_query_embed: false,
        enabled: Some(true),
    })
    .unwrap();
    assert!(!loopback_http.is_remote());
    let remote_http = HttpQueryEmbedder::from_config(&EmbedderConfig {
        endpoint: "https://api.openai.com/v1/embeddings".into(),
        api_key: Some("sk-test".into()),
        model: Some("text-embedding-3-small".into()),
        query_timeout_ms: Some(1_500),
        allow_remote_query_embed: false,
        enabled: Some(true),
    })
    .unwrap();
    assert!(remote_http.is_remote());

    let calls = Arc::new(AtomicUsize::new(0));
    vault.set_query_embedder(
        Some(Arc::new(ScriptedLoopbackEmbedder {
            model_name: "loopback-mini-384".into(),
            calls: Arc::clone(&calls),
        })),
        false,
    );

    let backfilled = vault.backfill_semantic_embeddings(Some(16)).unwrap();
    assert_eq!(backfilled, 1, "only pub_startup is eligible for backfill");
    assert_eq!(vault.active_embedding_space().unwrap(), "loopback-mini-384");

    // 3. Query with `query_embedding: None` (exact `stet-mcp` code path) and ZERO shared lexical words!
    let hit = vault
        .search_field(SearchFieldRequest {
            query: "walking away from a cofounder".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(hit.items.len(), 1);
    assert_eq!(hit.items[0].node.id, "pub_startup");
    assert!(hit.items[0].routes.iter().any(|r| r.route == "vector"));

    // Cached repeat query makes zero extra HTTP calls!
    let cached_hit = vault
        .search_field(SearchFieldRequest {
            query: "walking away from a cofounder".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(cached_hit.items[0].node.id, "pub_startup");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "repeat query must hit EmbedderGate LRU cache"
    );

    // Switching to a new embedding model atomically clears stale vectors from the previous model
    // while keeping `nodes_vec` (`fnv1a-384-v1`) intact!
    let mut alt_vec = [0.0_f32; EMBEDDING_DIM];
    alt_vec[7] = 1.0;
    vault
        .upsert_semantic_embedding("pub_startup", &alt_vec, "second-model-384")
        .unwrap();
    assert_eq!(vault.active_embedding_space().unwrap(), "second-model-384");

    // 4. Remote embedder without `allow_remote_query_embed = true` fails closed (never sends query!).
    struct PanicIfCalledRemoteEmbedder;
    impl QueryEmbedder for PanicIfCalledRemoteEmbedder {
        fn model(&self) -> &str {
            "loopback-mini-384"
        }
        fn is_remote(&self) -> bool {
            true
        }
        fn embed_texts(&self, _texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
            panic!(
                "remote query embedder must never be called when allow_remote_query_embed=false"
            );
        }
    }
    vault.set_query_embedder(Some(Arc::new(PanicIfCalledRemoteEmbedder)), false);
    let fallback = vault
        .search_field(SearchFieldRequest {
            query: "founder equity resentment".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(fallback.items.len(), 1);
    assert_eq!(fallback.items[0].node.id, "pub_startup");
    // Offline homogeneous `nodes_vec` (`fnv1a-384-v1`) still answers immediately!
    assert!(fallback.items[0].routes.iter().any(|r| r.route == "vector"));
}

#[test]
fn wp_u2_macro_floor_and_concurrent_file_wal_reader_pool() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("wal_pool.db");
    let vault = Arc::new(
        Vault::open_with_entropy(
            &db_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .unwrap(),
    );
    let root_pk = vault.root_actor().unwrap().pubkey;

    vault
        .insert_node(NewNode {
            id: "canon_block".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "negative space preserves epistemic hesitation".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "burst_snap".into(),
            kind: NodeKind::Snapshot,
            author_pubkey: root_pk.clone(),
            parent_id: Some("canon_block".into()),
            span: None,
            content: "negative space preserves epistemic".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"snapshot_role": "l2_burst"}).to_string()),
            created_at: 1_001,
        })
        .unwrap();

    // Default `kinds: None` excludes `Snapshot` (`DEFAULT_RETRIEVAL_KINDS`).
    let default_hits = vault
        .search_field(SearchFieldRequest {
            query: "epistemic".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(default_hits.items.len(), 1);
    assert_eq!(default_hits.items[0].node.id, "canon_block");

    // Explicit `kinds: Some(vec![NodeKind::Snapshot])` recalls the snapshot via FTS5.
    let snap_hits = vault
        .search_field(SearchFieldRequest {
            query: "epistemic".into(),
            kinds: Some(vec![NodeKind::Snapshot]),
            as_of: Some(5_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(snap_hits.items.len(), 1);
    assert_eq!(snap_hits.items[0].node.id, "burst_snap");

    // Hammer concurrent WAL `ReaderPool` threads alongside concurrent writes!
    let mut handles = Vec::new();
    for t in 0..4 {
        let v = Arc::clone(&vault);
        handles.push(thread::spawn(move || {
            for i in 0..20 {
                let res = v
                    .search_field(SearchFieldRequest {
                        query: "negative space".into(),
                        kinds: None,
                        as_of: None,
                        min_score: Some(0.01),
                        limit: Some(10),
                        query_embedding: None,
                    })
                    .unwrap();
                assert!(!res.items.is_empty(), "reader {t} iter {i}");
            }
        }));
    }
    for w in 0..10 {
        vault
            .insert_node(NewNode {
                id: format!("concurrent_write_{w}"),
                kind: NodeKind::Block,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: format!("negative space concurrent note {w}"),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 2_000 + w,
            })
            .unwrap();
    }
    for h in handles {
        h.join().unwrap();
    }
    assert!(vault.graph_epoch() >= 12);
}

#[test]
fn wp_u3_autowire_ignores_code_elevates_vault_only_refs_and_propose_node_enforces_quarantine() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    let secret_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Private research notes.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    // Note with `[[Memetic Crossover]]`, `#epistemic-friction`, and code fence `#ignored_in_code`
    let public_note = vault
        .create_document(CreateDocumentRequest {
            text: "Exploring [[Memetic Crossover]] under #epistemic-friction.\n```rust\n// #ignored_code_tag [[IgnoredWiki]]\n```\n`#inline_ignored`".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let rep = vault.autowire_node(&public_note.id).unwrap();
    assert_eq!(rep.minted_memes, 2);
    assert_eq!(rep.created_arrows, 2);
    assert!(!rep.elevated_to_vault_only);

    // `compile_ontology` does not mint `#ignored_code_tag` or `#inline_ignored`.
    let compiled = vault
        .compile_ontology(CompileOntologyRequest {
            align: true,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert!(compiled.scanned_nodes >= 1);
    let all_memes: Vec<String> = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .filter(|n| n.kind == NodeKind::Meme)
        .map(|n| n.content)
        .collect();
    assert!(all_memes.contains(&"memetic crossover".to_owned()));
    assert!(all_memes.contains(&"epistemic-friction".to_owned()));
    assert!(!all_memes.iter().any(|m| m.contains("ignored")));

    // Citing a `vault_only` URI (`stet://<secret_id>`) elevates a `staged` note to `vault_only`!
    let citing_note = vault
        .create_document(CreateDocumentRequest {
            text: format!("Follow-up referencing stet://{} directly.", secret_doc.id),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let cite_rep = vault.autowire_node(&citing_note.id).unwrap();
    assert!(cite_rep.elevated_to_vault_only);
    assert_eq!(
        vault.effective_visibility(&citing_note.id).unwrap(),
        Some(Visibility::VaultOnly)
    );

    // `propose_node` fails closed (`not_found` / `PostNotFound`) on `vault_only` target!
    let blocked = vault.propose_node(ProposeNodeRequest {
        kind: NodeKind::Block,
        content: "Attempting to link to private doc.".into(),
        parent_id: None,
        model: Some("claude-sonnet".into()),
        proposed_arrows: vec![ProposedNodeArrowInput {
            target_id: secret_doc.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: "probe".into(),
        }],
    });
    assert!(matches!(
        blocked,
        Err(McpToolError::Store(StoreError::PostNotFound(_)))
    ));

    // `propose_node` succeeds on `public_note`, signs as `AuthorRole::Bot`, forces `status = Proposed`,
    // and never pollutes positive human voice diction in `reanalyze_taste`!
    let proposed = vault
        .propose_node(ProposeNodeRequest {
            kind: NodeKind::Block,
            content: "zyxwvut_unique_bot_vocabulary synthesis on #bot-hypothesis.".into(),
            parent_id: None,
            model: Some("claude-sonnet".into()),
            proposed_arrows: vec![ProposedNodeArrowInput {
                target_id: public_note.id.clone(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                rationale: "cross-harnesses synthesis".into(),
            }],
        })
        .unwrap();
    assert_eq!(proposed.node.author_role, AuthorRole::Bot);
    assert_ne!(proposed.node.author_pubkey, root_pk);
    assert_eq!(proposed.proposed_arrows.len(), 1);
    assert_eq!(proposed.proposed_arrows[0].status, ArrowStatus::Proposed);

    // Taste reanalysis excludes `AuthorRole::Bot` nodes from positive human diction!
    let taste_out = vault
        .reanalyze_taste(ReanalyzeTasteRequest {
            scope: Some("global".into()),
            scope_ref: None,
            manual: true,
        })
        .unwrap();
    let profile_str = serde_json::to_string(&taste_out).unwrap();
    assert!(
        !profile_str.contains("zyxwvut_unique_bot_vocabulary"),
        "bot-proposed node must never enter positive human voice profile"
    );
}

#[test]
fn wp_u4_and_u5_topic_brief_folds_supersedes_invalidates_distills_and_settle_gate_holds_leaks() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // 1. Build a 3-step `supersedes` chain (`v1 <- v2 <- v3`) + `contradicts` rival (`rival`) + ghost meme.
    let meme = vault
        .ensure_meme(EnsureMemeRequest {
            label: "local-provenance".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;

    for (id, text, ts) in [
        ("claim_v1", "Provenance v1: naive plaintext timestamps suffice.", 1_000),
        ("claim_v2", "Provenance v2: git commits prove authorship.", 2_000),
        (
            "claim_v3",
            "Provenance v3: only JCS content hashes plus biometric trace Merkle roots separate human prose from pasted output.",
            3_000,
        ),
        (
            "claim_rival",
            "Counterclaim: hardware enclaves make editing traces redundant.",
            3_100,
        ),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: root_pk.clone(),
                parent_id: None,
                span: None,
                content: text.into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: ts,
            })
            .unwrap();
    }

    // Tag `claim_v1` and `claim_v3` with `#local-provenance`, plus a ghost-heavy meme `#abandoned-zk`.
    let ghost_meme = vault
        .ensure_meme(EnsureMemeRequest {
            label: "abandoned-zk".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v3".into(),
            target_id: meme.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: None,
            valid_from: Some(3_000),
        })
        .unwrap();
    let ghost_tag = vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v3".into(),
            target_id: ghost_meme.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: None,
            valid_from: Some(3_000),
        })
        .unwrap();
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "claim_v3".into(),
            arrow_id: ghost_tag.id.clone(),
            survived: false,
            session_day: "2026-12-23".into(),
            created_at: 3_005,
        })
        .unwrap();

    // `claim_v2` supersedes `claim_v1`; `claim_v3` supersedes `claim_v2`; `claim_v3` contradicts `claim_rival`.
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v2".into(),
            target_id: "claim_v1".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            rationale: Some("git beats raw mtime".into()),
            valid_from: Some(2_000),
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v3".into(),
            target_id: "claim_v2".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            rationale: Some("git commits still cannot distinguish 1-second LLM paste".into()),
            valid_from: Some(3_000),
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v3".into(),
            target_id: "claim_rival".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            rationale: Some("TEE attests binary, not cognitive composition".into()),
            valid_from: Some(3_200),
        })
        .unwrap();

    // Add a pinned `taste_rule` banning em-dashes and the phrase "delve into".
    vault
        .add_taste_rule(AddTasteRuleRequest {
            rule_id: None,
            scope: Some("global".into()),
            scope_ref: None,
            polarity: "avoid".into(),
            instruction: "Avoid em-dashes and never use \"delve into\".".into(),
        })
        .unwrap();

    // 2. `get_topic_brief` folds `v1 -> v2 -> v3` into `claim_v3` in `live_canon`, lists both pivots,
    //    surfaces `claim_rival` in `open_tensions`, and includes the pinned rule!
    let brief1 = vault
        .get_topic_brief(TopicBriefRequest {
            query: "provenance timestamps".into(),
            slice_id: Some("solo".into()),
            peer_slice_id: None,
            lens: Some(TopologyLens::Spar),
            as_of: None,
            max_canon: Some(5),
            model: None,
        })
        .unwrap();
    assert!(!brief1.abstained);
    assert_eq!(brief1.lens, "spar");
    assert!(
        brief1.live_canon.iter().any(|c| c.node_id == "claim_v3"),
        "terminal surviving claim_v3 must appear in live_canon"
    );
    assert!(
        !brief1
            .live_canon
            .iter()
            .any(|c| c.node_id == "claim_v1" || c.node_id == "claim_v2"),
        "superseded v1/v2 drafts must be collapsed out of live_canon"
    );
    assert_eq!(brief1.pivot_trail.len(), 2);
    assert_eq!(brief1.open_tensions.len(), 1);
    assert!(!brief1.voice_and_posture.pinned_rules.is_empty());
    assert!(brief1.cached_distillation.is_none());

    // 3. Attach a `bot`-signed `compilation.distills` node stamped with `brief1.subgraph_watermark`:
    //    served on match, and invalidated automatically the instant `claim_v4` supersedes `claim_v3`!
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet:distiller")
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "distill_1".into(),
            kind: NodeKind::Block,
            author_pubkey: bot.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "Cached synthesis matching exact watermark.".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: Some(json!({"subgraph_watermark": brief1.subgraph_watermark}).to_string()),
            created_at: 4_000,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_distill_1".into(),
            source_id: "distill_1".into(),
            target_id: meme.id.clone(),
            role: ArrowRole::Compilation,
            arrow_type: ArrowType::Distills,
            author_pubkey: bot.pubkey,
            status: ArrowStatus::Proposed,
            rationale: Some("watermarked summary".into()),
            meta_json: None,
            valid_from: 4_000,
            valid_until: None,
            created_at: 4_000,
        })
        .unwrap();

    let brief_cached = vault
        .get_topic_brief(TopicBriefRequest {
            query: "provenance timestamps".into(),
            slice_id: None,
            peer_slice_id: None,
            lens: Some(TopologyLens::Spar),
            as_of: None,
            max_canon: Some(5),
            model: None,
        })
        .unwrap();
    assert_eq!(
        brief_cached
            .cached_distillation
            .as_ref()
            .map(|d| d.node_id.as_str()),
        Some("distill_1")
    );

    // Supersede `claim_v3` with `claim_v4` -> `subgraph_watermark` shifts and invalidates `distill_1`!
    vault
        .insert_node(NewNode {
            id: "claim_v4".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "Provenance v4: selective-disclosure Merkle proofs over NIP-06 keys.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 5_000,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v4".into(),
            target_id: "claim_v3".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            rationale: Some("added selective disclosure".into()),
            valid_from: Some(5_000),
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_v4".into(),
            target_id: meme.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: None,
            valid_from: Some(5_001),
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: "claim_rival".into(),
            target_id: "claim_v4".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            rationale: Some("enclave debate persists on v4".into()),
            valid_from: Some(5_002),
        })
        .unwrap();

    let brief_invalidated = vault
        .get_topic_brief(TopicBriefRequest {
            query: "provenance timestamps".into(),
            slice_id: None,
            peer_slice_id: None,
            lens: Some(TopologyLens::Spar),
            as_of: None,
            max_canon: Some(5),
            model: None,
        })
        .unwrap();
    assert_ne!(
        brief_invalidated.subgraph_watermark,
        brief1.subgraph_watermark
    );
    assert!(
        brief_invalidated.cached_distillation.is_none(),
        "stale bot distillation must be invalidated immediately on supersedes"
    );

    // 4. `TopologyLens::Lineage` traverses retired (`valid_until IS NOT NULL`) edges!
    let lineage_walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["claim_v4".into()],
            roles: None,
            types: None,
            lens: Some(TopologyLens::Lineage),
            as_of: None,
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    assert_eq!(lineage_walk.lens, "lineage");
    assert!(lineage_walk.nodes.iter().any(|n| n.node.id == "claim_v1"));

    // 5. `preview_settle_edition` + `publish_after` Private Anchor Hold (`WP-U5`):
    //    Create a `vault_only` note owning a private-only `#inner-vow` meme, then draft a `staged`
    //    essay containing an unreclaimed `agent_blocks` paragraph, an em-dash + "delve into" violation,
    //    `#local-provenance` (colliding with `claim_rival`), and `#inner-vow`!
    let priv_vow = vault
        .create_document(CreateDocumentRequest {
            text: "Secret personal vow under #inner-vow.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    vault.autowire_node(&priv_vow.id).unwrap();

    let essay_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Draft Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: Some(json!({
                "essay": true,
                "agent_blocks": ["b_ai"],
                "agent_block_provenance": {
                    "b_ai": { "model": "deepseek-v3.2" }
                }
            })),
        })
        .unwrap();
    vault
        .save_essay_draft(SaveEssayDraftRequest {
            doc_id: essay_doc.id.clone(),
            head_hash: Some("h1".into()),
            local_meta: None,
            automerge_doc_base64: None,
            blocks: vec![
                EssayDraftBlockInput {
                    block_id: "b_human".into(),
                    ordinal: Some(0),
                    kind: None,
                    content: "We trace #local-provenance and #inner-vow — let us delve into why."
                        .into(),
                },
                EssayDraftBlockInput {
                    block_id: "b_ai".into(),
                    ordinal: Some(1),
                    kind: None,
                    content: "Unmodified foreground AI block.".into(),
                },
            ],
        })
        .unwrap();

    let preview = vault
        .preview_settle_edition(PreviewSettleRequest {
            doc_id: essay_doc.id.clone(),
        })
        .unwrap();
    assert_eq!(preview.total_live_blocks, 2);
    assert_eq!(preview.human_traced_blocks, 1);
    assert_eq!(preview.agent_blocks_pending.len(), 1);
    assert_eq!(
        preview.agent_blocks_pending[0].actor_label,
        "stet:composition:deepseek-v3.2"
    );
    assert!(
        preview.rule_violations.len() >= 2,
        "must catch both em-dash and banned phrase `delve into`: {:?}",
        preview.rule_violations
    );
    assert!(
        !preview.canon_collisions.is_empty(),
        "must surface active contradiction on #local-provenance"
    );
    assert_eq!(preview.vault_only_collisions.len(), 1);
    assert_eq!(preview.vault_only_collisions[0].anchor_label, "inner-vow");
    assert!(preview.blocking_public_hold);

    // Stage a node with `publish_after = 6_000` referencing `#inner-vow`: automatic promotion at
    // `t = 7_000` MUST hold it in `staged` until `approve_public_promotion_override`!
    vault
        .insert_node(NewNode {
            id: "due_staged_leak".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "Publicly mentioning #inner-vow by accident.".into(),
            visibility: Visibility::Staged,
            publish_after: Some(6_000),
            heads: vec![],
            meta_json: None,
            created_at: 5_500,
        })
        .unwrap();

    let promoted_first = vault.promote_due_staged_nodes(Some(7_000)).unwrap();
    assert_eq!(
        promoted_first, 0,
        "node touching vault_only-exclusive meme must be held in staged"
    );
    let held_node = vault.node("due_staged_leak").unwrap().unwrap();
    assert_eq!(held_node.visibility, Visibility::Staged);
    assert!(held_node
        .local_meta_json
        .contains("\"vault_only_collision_hold\":true"));

    vault
        .approve_public_promotion_override("due_staged_leak")
        .unwrap();
    let promoted_after_override = vault.promote_due_staged_nodes(Some(7_000)).unwrap();
    assert_eq!(promoted_after_override, 1);
    assert_eq!(
        vault.node("due_staged_leak").unwrap().unwrap().visibility,
        Visibility::Public
    );
}

#[test]
fn role_based_model_routing_meme_formulas_and_llm_compiler_batching_with_vault_only_isolation() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use stet_vault::v8::{
        extract_meme_formula, ModelRole, ModelRoleSlot, SetModelRoutingRequest, TopicBriefRequest,
    };

    let vault = mem_vault();

    // 1. Default routing: `compile` and `gate` are disabled/unconfigured and NEVER fall back to chat;
    //    `draft` allows chat fallback by default; `embed` falls back to local FNV-1a hashes.
    let initial = vault.get_model_routing().unwrap();
    assert!(!initial.effective.compile.enabled);
    assert!(!initial.effective.compile.allow_chat_fallback);
    assert_eq!(initial.effective.compile.source, "autowire_only");
    assert!(!initial.effective.gate.enabled);
    assert!(!initial.effective.gate.allow_chat_fallback);
    assert!(initial.effective.draft.allow_chat_fallback);
    assert_eq!(initial.effective.embed.source, "local_hash_fallback");

    // 2. Reject raw API keys accidentally passed as `api_key_env`!
    let rejected_secret = vault.set_model_routing(SetModelRoutingRequest {
        compile: Some(ModelRoleSlot {
            route: Some("deepseek/deepseek-chat".into()),
            endpoint: Some("https://api.deepseek.com/v1/chat/completions".into()),
            api_key_env: Some("sk-live-raw-secret-12345".into()),
            enabled: Some(true),
        }),
        ..Default::default()
    });
    assert!(
        rejected_secret.is_err(),
        "raw secret token must be rejected from api_key_env"
    );

    // 3. Spin up an in-process mock OpenAI-compatible HTTP compiler server to verify:
    //    - `gate` inherits `compile` when `gate` is unset
    //    - `compile_ontology` (`llm: true`) batches readable nodes, extracts `#meme` + structural `formula`
    //      + cross-node `supports` arrows signed by `stet-mcp:<model>` (`AuthorRole::Bot`)
    //    - `vault_only` secret nodes NEVER enter the HTTP request payload
    //    - `v8_compile_meta` makes re-running `compile_ontology` idempotent (`0` repeat HTTP calls)
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let prior_doc = vault
        .create_document(CreateDocumentRequest {
            text: "Lawful coarse-graining requires that evolving-then-lumping matches lumping-then-evolving.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let target_doc = vault
        .create_document(CreateDocumentRequest {
            text: "In Weiqi sabaki, a light group survives across shifting tactical frames because its shape invariant holds.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Staged),
            meta: None,
            local_meta: None,
        })
        .unwrap();
    let _secret_doc = vault
        .create_document(CreateDocumentRequest {
            text: "TOP_SECRET_VAULT_ONLY_CANARY_PHRASE_9912 that must never leave SQLCipher."
                .into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: None,
        })
        .unwrap();

    let captured_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies_clone = Arc::clone(&captured_bodies);
    let prior_id_for_srv = prior_doc.id.clone();
    let target_id_for_srv = target_doc.id.clone();

    let server_handle = thread::spawn(move || {
        // Read full HTTP headers + Content-Length body before writing response so macOS TCP never sends RST.
        if let Ok((mut stream, _)) = listener.accept() {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&raw[..split]);
                    let content_len = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if raw.len() >= split + 4 + content_len {
                        break;
                    }
                }
            }
            let req_text = String::from_utf8_lossy(&raw).to_string();
            bodies_clone.lock().unwrap().push(req_text);

            let llm_json = serde_json::json!({
                "action": "COMPILE",
                "blocks": [
                    {
                        "node_id": prior_id_for_srv,
                        "memes": [
                            {
                                "label": "commutation invariance",
                                "formula": "coarse_grain(evolve(x)) approx evolve_macro(coarse_grain(x))"
                            }
                        ],
                        "relations": []
                    },
                    {
                        "node_id": target_id_for_srv,
                        "memes": [
                            {
                                "label": "commutation invariance",
                                "formula": "coarse_grain(evolve(x)) approx evolve_macro(coarse_grain(x))"
                            },
                            {
                                "label": "tactical sabaki"
                            }
                        ],
                        "meme_relations": [
                            {
                                "source": "commutation invariance",
                                "target": "tactical sabaki",
                                "type": "abstracts",
                                "rationale": "Commutation invariance generalizes tactical sabaki across frames."
                            }
                        ],
                        "relations": [
                            {
                                "target_id": prior_id_for_srv,
                                "type": "supports",
                                "rationale": "Sabaki illustrates frame-invariant persistence across tactical vantages."
                            }
                        ]
                    }
                ]
            });
            let chat_envelope = serde_json::json!({
                "choices": [{ "message": { "content": llm_json.to_string() } }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                chat_envelope.len(),
                chat_envelope
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    let updated_routing = vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some(format!("http://{addr}/v1/chat/completions")),
                api_key_env: Some("STET_TEST_NONEXISTENT_KEY_ENV".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .unwrap();
    assert!(updated_routing.effective.compile.enabled);
    assert_eq!(updated_routing.effective.gate.source, "fallback:compile");
    assert_eq!(
        updated_routing.effective.gate.route.as_deref(),
        Some("deepseek/deepseek-chat")
    );

    let first_compile = vault
        .compile_ontology(CompileOntologyRequest {
            align: true,
            dry_run: false,
            llm: true,
            synthesize_memes: false,
            force: false,
            limit: Some(16),
        })
        .unwrap();
    server_handle.join().unwrap();

    assert_eq!(first_compile.llm_batches, 1);
    assert_eq!(first_compile.llm_compiled_nodes, 2);
    assert!(first_compile.minted_memes >= 1);
    assert!(first_compile.created_arrows >= 3);

    // Verify zero `vault_only` leakage into the HTTP request!
    let recorded = captured_bodies.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(
        !recorded[0].contains("TOP_SECRET_VAULT_ONLY_CANARY_PHRASE_9912"),
        "vault_only plaintext must NEVER enter compiler HTTP payload"
    );
    drop(recorded);

    // Second pass is idempotent via `v8_compile_meta` (makes 0 HTTP calls even though mock server exited!).
    let second_compile = vault
        .compile_ontology(CompileOntologyRequest {
            align: false,
            dry_run: false,
            llm: true,
            synthesize_memes: false,
            force: false,
            limit: Some(16),
        })
        .unwrap();
    assert_eq!(second_compile.llm_batches, 0);
    assert_eq!(second_compile.llm_compiled_nodes, 0);

    // Verify `#commutation invariance` stored its structural `formula` without breaking BIP-340 signature
    // and surfaces in `get_topic_brief.active_memes`!
    let meme_node = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.kind == NodeKind::Meme && n.content == "commutation invariance")
        .expect("compiled meme hub exists");
    assert_eq!(
        extract_meme_formula(&meme_node).as_deref(),
        Some("coarse_grain(evolve(x)) approx evolve_macro(coarse_grain(x))")
    );

    let sabaki_meme = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.kind == NodeKind::Meme && n.content == "tactical sabaki")
        .expect("target meme hub exists");
    let all_arrows = vault.list_arrows().unwrap();
    assert!(
        all_arrows.iter().any(|a| {
            a.source_id == meme_node.id
                && a.target_id == sabaki_meme.id
                && a.role == ArrowRole::Associative
                && a.arrow_type == ArrowType::Abstracts
                && a.status == ArrowStatus::Proposed
        }),
        "expected first-class #meme -> #meme abstracts arrow in vault"
    );

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "coarse-graining sabaki".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(!brief.abstained);
    assert!(
        brief.active_memes.iter().any(|m| {
            m.label == "commutation invariance"
                && m.formula.as_deref()
                    == Some("coarse_grain(evolve(x)) approx evolve_macro(coarse_grain(x))")
        }),
        "get_topic_brief must surface active meme structural formula to assisting agents"
    );

    // Clearing `compile` resets both `compile` and `gate` cleanly.
    let cleared = vault
        .set_model_routing(SetModelRoutingRequest {
            clear_roles: vec![ModelRole::Compile],
            ..Default::default()
        })
        .unwrap();
    assert!(!cleared.effective.compile.enabled);
    assert!(!cleared.effective.gate.enabled);
}

#[test]
fn meme_synthesis_links_verbatim_quotes_translations_and_equivalents() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use stet_vault::v8::{extract_meme_synthesis, ModelRoleSlot, SetModelRoutingRequest};

    let vault = mem_vault();
    let doc_a = vault
        .create_document(CreateDocumentRequest {
            text: "The word consciousness runs together two questions that deserve separate lives: why anything is felt at all versus how richly unified an inner life is. Separating presence from intensity dissolves the false on-off debate.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Presence and Intensity" })),
        })
        .unwrap();
    let doc_b = vault
        .create_document(CreateDocumentRequest {
            text: "Graded phenomenality treats consciousness as a spectrum, not a binary switch; a system occupies a continuum based on how deeply its retained past constrains its own next state.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Memory Engines" })),
        })
        .unwrap();

    let m_spec = vault
        .ensure_meme(EnsureMemeRequest {
            label: "consciousness as spectrum not switch".into(),
            by_human: false,
            formula: None,
        })
        .unwrap()
        .node;
    let m_graded = vault
        .ensure_meme(EnsureMemeRequest {
            label: "graded phenomenality".into(),
            by_human: false,
            formula: None,
        })
        .unwrap()
        .node;
    vault
        .create_arrow(CreateArrowRequest {
            source_id: doc_a.id.clone(),
            target_id: m_spec.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: Some("witness".into()),
            valid_from: None,
        })
        .unwrap();
    vault
        .create_arrow(CreateArrowRequest {
            source_id: doc_b.id.clone(),
            target_id: m_graded.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: Some("witness".into()),
            valid_from: None,
        })
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let m_spec_id = m_spec.id.clone();
    let doc_a_id = doc_a.id.clone();
    let doc_b_id = doc_b.id.clone();

    let server_handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let hdr = String::from_utf8_lossy(&raw[..split]);
                    let content_len = hdr
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    if raw.len() >= split + 4 + content_len {
                        break;
                    }
                }
            }
            let inner_json = json!({
                "action": "SYNTHESIZE_MEMES",
                "memes": [{
                    "meme_id": m_spec_id,
                    "definition": "Reframes consciousness from a binary on-off predicate into a continuous spectrum of self-modulating depth.",
                    "formula": "binary switch framing -> rejected -> continuous spectrum of retained self-modulation",
                    "quote_translations": [
                        {
                            "block_id": doc_a_id,
                            "excerpt": "Separating presence from intensity dissolves the false on-off debate.",
                            "translation": "Explains that separating felt presence from structural intensity retires the binary consciousness debate."
                        },
                        {
                            "block_id": doc_b_id,
                            "excerpt": "THIS HALLUCINATED PARAPHRASE DOES NOT EXIST IN THE ESSAY AT ALL",
                            "translation": "Links continuum grading to how deeply retained past state constrains subsequent evolution."
                        }
                    ],
                    "equivalents": [{
                        "target_label": "graded phenomenality",
                        "kind": "register_variant",
                        "rationale": "Expresses the exact same non-binary continuum thesis in the geometric Memory Engines register."
                    }]
                }]
            });
            let chat_envelope = json!({
                "choices": [{
                    "message": { "content": inner_json.to_string() }
                }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                chat_envelope.len(),
                chat_envelope
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some(format!("http://{addr}/v1/chat/completions")),
                api_key_env: Some("STET_TEST_NONEXISTENT_KEY_ENV".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .unwrap();

    let out = vault
        .compile_ontology(CompileOntologyRequest {
            align: false,
            dry_run: false,
            llm: false,
            synthesize_memes: true,
            force: false,
            limit: Some(16),
        })
        .unwrap();
    server_handle.join().unwrap();

    assert_eq!(out.synthesized_memes, 1);
    assert_eq!(out.equivalence_arrows, 1);

    let refreshed = vault
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.id == m_spec.id)
        .unwrap();
    let synth = extract_meme_synthesis(&refreshed);
    assert!(synth
        .definition
        .as_deref()
        .unwrap_or("")
        .contains("continuous spectrum"));
    assert_eq!(synth.quote_glosses.len(), 2);
    // Exact substring matched verbatim:
    assert_eq!(
        synth.quote_glosses[0].quote,
        "Separating presence from intensity dissolves the false on-off debate."
    );
    // Hallucinated excerpt was rejected and replaced verbatim from `doc_b.content`!
    assert!(
        synth.quote_glosses[1]
            .quote
            .contains("Graded phenomenality treats consciousness as a spectrum"),
        "hallucinated quote excerpt must be replaced with verbatim human text, got: {}",
        synth.quote_glosses[1].quote
    );

    // Equivalent formulation linked via `associative.aliases` (Proposed) + surfaced in `get_topic_brief`:
    assert!(vault.list_arrows().unwrap().iter().any(|a| {
        a.source_id == m_spec.id
            && a.target_id == m_graded.id
            && a.role == ArrowRole::Associative
            && a.arrow_type == ArrowType::Aliases
            && a.status == ArrowStatus::Proposed
    }));

    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "presence intensity false on-off debate".into(),
            ..Default::default()
        })
        .unwrap();
    let bm = brief
        .active_memes
        .iter()
        .find(|m| m.label == "consciousness as spectrum not switch")
        .expect("brief includes synthesized meme");
    assert!(bm.definition.is_some());
    assert!(!bm.quote_glosses.is_empty());
    assert!(bm
        .equivalent_memes
        .contains(&"graded phenomenality".to_owned()));
}

#[test]
fn essay_argument_map_uses_pure_memes_relational_roles_and_overlaps_across_essays() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use stet_vault::v8::{extract_meme_synthesis, ModelRoleSlot, SetModelRoutingRequest};

    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let root1 = vault
        .create_document(CreateDocumentRequest {
            text: "# Presence and Intensity".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Presence and Intensity" })),
        })
        .unwrap();
    let b_thesis_id = "pi_block_thesis".to_owned();
    let b_evidence_id = "pi_block_evidence".to_owned();
    vault
        .insert_node(NewNode {
            id: b_thesis_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(root1.id.clone()),
            span: None,
            content: "The claim of this essay is that presence and intensity have different explanations, different distributions, and different epistemologies.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: 1_700_000_001,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: b_evidence_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(root1.id.clone()),
            span: None,
            content: "In depersonalization, ownership drains while content and cognition persist — the world still shows up, but no longer for me.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: 1_700_000_002,
        })
        .unwrap();

    // Second essay invoking the SAME `#presence and intensity` meme + raising an objection meme!
    let root2 = vault
        .create_document(CreateDocumentRequest {
            text: "# Construction and Givenness".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Construction and Givenness" })),
        })
        .unwrap();
    let b2_shared_id = "cg_block_shared".to_owned();
    let b2_obj_id = "cg_block_objection".to_owned();
    vault
        .insert_node(NewNode {
            id: b2_shared_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(root2.id.clone()),
            span: None,
            content: "Self-model theory explains intensity and ownership construction, while leaving presence as an unexplained base.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: 1_700_000_003,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: b2_obj_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some(root2.id.clone()),
            span: None,
            content: "A radical illusionist objects that introspection manufactures certainty even in a completely dark system.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: 1_700_000_004,
        })
        .unwrap();

    let _secret_essay = vault
        .create_document(CreateDocumentRequest {
            text: "TOP_SECRET_PRIVATE_ESSAY_BODY that must fail closed under stet analyze.".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: Some(json!({ "title": "Secret Private Diary" })),
        })
        .unwrap();

    // Fail-closed: `vault_only` essay cannot be analyzed!
    assert!(vault
        .analyze_essay_argument("Secret Private Diary", false)
        .is_err());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server_handle = thread::spawn(move || {
        for call_idx in 0..2 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr = String::from_utf8_lossy(&raw[..split]);
                        let content_len = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if raw.len() >= split + 4 + content_len {
                            break;
                        }
                    }
                }
                let inner = if call_idx == 0 {
                    json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["presence and intensity"],
                        "memes": [
                            {
                                "meme": "presence and intensity",
                                "statement": "Phenomenal presence (why anything is felt at all) and cognitive intensity (how rich and unified a mind is) are separate questions requiring philosophical and empirical explanations respectively.",
                                "block_id": "P1",
                                "excerpt": "presence and intensity have different explanations, different distributions, and different epistemologies.",
                                "translation": "Splits phenomenal presence from structural intensity as distinct explananda.",
                                "formula": "presence ⊥ intensity -> separate epistemologies"
                            },
                            {
                                "meme": "clinical depersonalization seams",
                                "statement": "In clinical depersonalization, the felt sense of self-ownership drops away while perception and conscious presence remain intact, showing that selfhood is assembled rather than primitive.",
                                "block_id": "P2",
                                "excerpt": "HALLUCINATED NONEXISTENT QUOTE THAT MUST BE REPLACED VERBATIM",
                                "translation": "Shows self-ownership can fail while phenomenal presence continues."
                            },
                            {
                                "meme": "2026-06-30-opaque-filename",
                                "statement": "Should be filtered out because date-prefixed filenames are opaque handles.",
                                "block_id": "P1",
                                "excerpt": "presence and intensity",
                                "translation": "Opaque filename must be rejected."
                            }
                        ],
                        "relations": [
                            {
                                "source": "clinical depersonalization seams",
                                "target": "presence and intensity",
                                "relation": "stet:evidence_for",
                                "rationale": "Clinical dissociation demonstrates that ownership/intensity varies independently of presence."
                            }
                        ]
                    })
                } else {
                    json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["presence and intensity"],
                        "memes": [
                            {
                                "meme": "presence and intensity",
                                "statement": "Phenomenal presence (why anything is felt at all) and cognitive intensity (how rich and unified a mind is) are separate questions requiring philosophical and empirical explanations respectively.",
                                "block_id": "P1",
                                "excerpt": "Self-model theory explains intensity and ownership construction, while leaving presence as an unexplained base.",
                                "translation": "Recasts self-model theory as an intensity-only theory requiring a phenomenal base."
                            },
                            {
                                "meme": "illusionist certainty debunker",
                                "statement": "Radical illusionists argue that introspective certainty about being conscious could be manufactured by a purely mechanical self-model in a dark system with no actual felt experience.",
                                "block_id": "P2",
                                "excerpt": "introspection manufactures certainty even in a completely dark system.",
                                "translation": "Challenges the phenomenal datum by arguing certainty could be generated without presence."
                            }
                        ],
                        "relations": [
                            {
                                "source": "illusionist certainty debunker",
                                "target": "presence and intensity",
                                "relation": "stet:objection_to",
                                "rationale": "Argues manufactured certainty undermines the base presence claim."
                            }
                        ]
                    })
                };
                let envelope = json!({
                    "choices": [{ "message": { "content": inner.to_string() } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    envelope.len(),
                    envelope
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        }
    });

    vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some(format!("http://{addr}/v1/chat/completions")),
                api_key_env: Some("STET_TEST_NONEXISTENT_KEY_ENV".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .unwrap();

    let map1 = vault
        .analyze_essay_argument("Presence and Intensity", false)
        .unwrap();
    let map2 = vault
        .analyze_essay_argument("Construction and Givenness", false)
        .unwrap();
    server_handle.join().unwrap();

    assert_eq!(map1.memes.len(), 2);
    assert_eq!(map1.thesis_meme_ids.len(), 1);
    // Verbatim substring verified on quote 0, hallucinated excerpt replaced verbatim on quote 1:
    assert_eq!(
        map1.memes[0].quote,
        "presence and intensity have different explanations, different distributions, and different epistemologies."
    );
    assert!(map1.memes[1]
        .quote
        .contains("In depersonalization, ownership drains"));

    // Essay 2 REUSED the exact same raw `#presence and intensity` meme node!
    assert_eq!(map2.reused_memes, 1);
    assert_eq!(map2.memes[0].meme_id, map1.memes[0].meme_id);
    assert!(map2.memes[0].reused);

    // Merged verbatim quotes AND standalone context-free statement live on the `#meme` node!
    let shared_node = vault.node(&map1.memes[0].meme_id).unwrap().unwrap();
    assert_eq!(shared_node.kind, NodeKind::Meme);
    let synth = extract_meme_synthesis(&shared_node);
    assert_eq!(synth.quote_glosses.len(), 2);
    assert!(
        synth
            .definition
            .as_deref()
            .unwrap_or("")
            .contains("Phenomenal presence"),
        "expected standalone definition persisted on #meme node"
    );
    // All exported web memes carry standalone definitions and zero opaque date-filename labels!
    let web = vault.export_meme_argument_web(&[]).unwrap();
    assert_eq!(web.essays.len(), 2);
    assert_eq!(web.overlapping_meme_count, 1);
    assert_eq!(web.memes.len(), 3);
    assert_eq!(web.edges.len(), 2);
    assert!(web
        .memes
        .iter()
        .all(|m| m.definition.as_deref().is_some_and(|d| d.len() >= 20)));
    assert!(!web.memes.iter().any(|m| m.label.starts_with("2026-")));
    let shared_web_meme = web
        .memes
        .iter()
        .find(|m| m.label == "presence and intensity")
        .unwrap();
    assert_eq!(shared_web_meme.essays.len(), 2);
    assert_eq!(shared_web_meme.quotes.len(), 2);

    // Relations are real SQLCipher arrows (`stet:thesis_of`, `stet:evidence_for`, `stet:objection_to`)!
    let arrows = vault.list_arrows().unwrap();
    assert!(arrows.iter().any(|a| {
        a.source_id == map1.memes[0].meme_id
            && a.target_id == root1.id
            && a.arrow_type.as_str() == "stet:thesis_of"
    }));
    assert!(arrows.iter().any(|a| {
        a.source_id == map1.memes[1].meme_id
            && a.target_id == map1.memes[0].meme_id
            && a.arrow_type.as_str() == "stet:evidence_for"
    }));
    assert!(arrows.iter().any(|a| {
        a.source_id == map2.memes[1].meme_id
            && a.target_id == map1.memes[0].meme_id
            && a.arrow_type.as_str() == "stet:objection_to"
    }));

    // Cached call hits `local_meta_json.argument_map` with 0 HTTP calls!
    let cached = vault
        .analyze_essay_argument("Presence and Intensity", false)
        .unwrap();
    assert_eq!(cached.memes.len(), 2);
}

#[test]
fn chronology_date_extraction_and_contradiction_supersession_audit() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use stet_vault::v8::{
        extract_markdown_authored_at_ms, format_epoch_ms_iso_date, ModelRoleSlot,
        SetModelRoutingRequest,
    };

    // 1. Verify pure-stdlib Markdown authoring date extraction across all provenance tiers.
    let (ts_yaml, src_yaml) = extract_markdown_authored_at_ms(
        "---\ntitle: Test\ndate: 2026-07-02\n---\nBody",
        "x.md",
        None,
    )
    .expect("yaml date");
    assert_eq!(format_epoch_ms_iso_date(ts_yaml), "2026-07-02");
    assert_eq!(src_yaml, "yaml_frontmatter");

    // Month+Year YAML uses matching-month mtime for day precision (`2026-04-13`).
    let apr13_ms = 1_776_096_545_000_i64; // 2026-04-13T16:09:05Z
    let (ts_pub, src_pub) = extract_markdown_authored_at_ms(
        "---\npublished: April 2026\n---\n# Boundary",
        "Boundary.md",
        Some(apr13_ms),
    )
    .expect("published month+year");
    assert_eq!(format_epoch_ms_iso_date(ts_pub), "2026-04-13");
    assert_eq!(src_pub, "yaml_frontmatter");

    let (ts_inline, src_inline) = extract_markdown_authored_at_ms(
        "# Crack\n\nẋ=(μ−r²)x−ωy+F(t)\n**Date:** 2026-06-30 (session 114)\n\nProse.",
        "Crack.md",
        None,
    )
    .expect("inline header date");
    assert_eq!(format_epoch_ms_iso_date(ts_inline), "2026-06-30");
    assert_eq!(src_inline, "inline_header");

    let (ts_fname, src_fname) = extract_markdown_authored_at_ms(
        "# Untimed Note\n\nProse without date header.",
        "/notes/2026-05-19-note.md",
        None,
    )
    .expect("filename date");
    assert_eq!(format_epoch_ms_iso_date(ts_fname), "2026-05-19");
    assert_eq!(src_fname, "filename");

    let jul29_ms = 1_785_369_291_000_i64; // 2026-07-29T23:54:51Z
    let (ts_mtime, src_mtime) = extract_markdown_authored_at_ms(
        "# Undated Essay\n\nJust prose.",
        "Constellation.md",
        Some(jul29_ms),
    )
    .expect("mtime fallback");
    assert_eq!(format_epoch_ms_iso_date(ts_mtime), "2026-07-29");
    assert_eq!(src_mtime, "file_mtime");

    // 2. End-to-end chronology audit: earlier essay (`2026-04-13`), newer essay (`2026-07-02`),
    //    future essay (`2026-12-01` — must be excluded!), and `vault_only` essay (`2026-01-01` — fail-closed!).
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    let early_root = vault
        .create_document(CreateDocumentRequest {
            text: "---\ntitle: Early View\ndate: 2026-04-13\n---".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Early View", "authored_at": ts_pub, "date_source": "yaml_frontmatter" })),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "early_b1".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(early_root.id.clone()),
            span: None,
            content: "Every conscious mind possesses a single indivisible atomic self that persists unchanged across time and contexts.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_pub + 1,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "early_b2".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(early_root.id.clone()),
            span: None,
            content: "Boundaries between an agent and its environment are fixed anatomical borders determined strictly by skin and skull.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_pub + 2,
        })
        .unwrap();

    let later_root = vault
        .create_document(CreateDocumentRequest {
            text: "---\ntitle: Later Revision\ndate: 2026-07-02\n---".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Later Revision", "authored_at": ts_yaml, "date_source": "yaml_frontmatter" })),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "later_b1".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(later_root.id.clone()),
            span: None,
            content: "There is no single atomic self; what we call a self is a shifting constellation of loosely coupled sub-processes without a central core.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_yaml + 1,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "later_b2".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(later_root.id.clone()),
            span: None,
            content: "Earlier I treated boundaries as fixed skin-and-skull borders, but I now replace that view: agent boundaries are dynamic functional interfaces.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_yaml + 2,
        })
        .unwrap();

    let (ts_future, _) =
        extract_markdown_authored_at_ms("---\ndate: 2026-12-01\n---\nFuture", "future.md", None)
            .unwrap();
    let future_root = vault
        .create_document(CreateDocumentRequest {
            text: "---\ntitle: Future Draft\ndate: 2026-12-01\n---".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({ "title": "Future Draft", "authored_at": ts_future, "date_source": "yaml_frontmatter" })),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "future_b1".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(future_root.id.clone()),
            span: None,
            content:
                "FUTURE_EXCLUSIVE_CLAIM that must never leak backward into a July chronology audit."
                    .into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_future + 1,
        })
        .unwrap();

    let (ts_secret, _) =
        extract_markdown_authored_at_ms("---\ndate: 2026-01-01\n---\nSecret", "secret.md", None)
            .unwrap();
    let secret_root = vault
        .create_document(CreateDocumentRequest {
            text: "---\ntitle: Secret Diary\ndate: 2026-01-01\n---".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::VaultOnly),
            meta: None,
            local_meta: Some(json!({ "title": "Secret Diary", "authored_at": ts_secret, "date_source": "yaml_frontmatter" })),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "secret_b1".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some(secret_root.id.clone()),
            span: None,
            content: "SECRET_VAULT_ONLY_PRIVATE_CLAIM that must fail closed from chronology audit."
                .into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_secret + 1,
        })
        .unwrap();

    assert!(vault.audit_essay_chronology("Secret Diary").is_err());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let captured_audit_body = Arc::new(Mutex::new(String::new()));
    let captured_ref = Arc::clone(&captured_audit_body);

    let server_handle = thread::spawn(move || {
        // 4 calls: analyze Early View, analyze Future Draft, analyze Later Revision, audit Later Revision.
        for call_idx in 0..4 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr = String::from_utf8_lossy(&raw[..split]);
                        let content_len = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if raw.len() >= split + 4 + content_len {
                            break;
                        }
                    }
                }
                let body_str = String::from_utf8_lossy(&raw).into_owned();
                if call_idx == 3 {
                    *captured_ref.lock().unwrap() = body_str;
                }
                let inner = match call_idx {
                    0 => json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["indivisible atomic self"],
                        "memes": [
                            {
                                "meme": "indivisible atomic self",
                                "statement": "Every conscious mind contains a single indivisible atomic self that persists unchanged across time.",
                                "block_id": "P1",
                                "excerpt": "single indivisible atomic self that persists unchanged across time and contexts.",
                                "translation": "Asserts an enduring unitary self."
                            },
                            {
                                "meme": "fixed anatomical boundary",
                                "statement": "Agent boundaries are fixed anatomical borders strictly defined by skin and skull.",
                                "block_id": "P2",
                                "excerpt": "fixed anatomical borders determined strictly by skin and skull.",
                                "translation": "Treats boundaries as static anatomy."
                            }
                        ],
                        "relations": [
                            {
                                "source": "fixed anatomical boundary",
                                "target": "indivisible atomic self",
                                "relation": "stet:premise_of",
                                "rationale": "Static bodily borders reinforce a single enduring atomic self."
                            }
                        ]
                    }),
                    1 => json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["future exclusive claim"],
                        "memes": [
                            {
                                "meme": "future exclusive claim",
                                "statement": "A claim written in December 2026 that cannot appear in a July 2026 audit.",
                                "block_id": "P1",
                                "excerpt": "FUTURE_EXCLUSIVE_CLAIM that must never leak backward into a July chronology audit.",
                                "translation": "Future-dated claim."
                            }
                        ],
                        "relations": []
                    }),
                    2 => json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["constellation selfhood"],
                        "memes": [
                            {
                                "meme": "constellation selfhood",
                                "statement": "A self is a shifting constellation of loosely coupled sub-processes with no central indivisible core.",
                                "block_id": "P1",
                                "excerpt": "shifting constellation of loosely coupled sub-processes without a central core.",
                                "translation": "Rejects an indivisible central self."
                            },
                            {
                                "meme": "dynamic functional boundary",
                                "statement": "Agent boundaries are dynamic functional interfaces rather than static skin-and-skull anatomical borders.",
                                "block_id": "P2",
                                "excerpt": "agent boundaries are dynamic functional interfaces.",
                                "translation": "Replaces fixed anatomical borders with functional interfaces."
                            }
                        ],
                        "relations": [
                            {
                                "source": "dynamic functional boundary",
                                "target": "constellation selfhood",
                                "relation": "stet:premise_of",
                                "rationale": "Functional interfaces naturally yield a distributed constellation self."
                            }
                        ]
                    }),
                    _ => json!({
                        "action": "CHRONOLOGY_AUDIT",
                        "findings": [
                            {
                                "kind": "contradiction",
                                "newer_meme": "N1",
                                "older_meme": "O1",
                                "rationale": "Later Revision's constellation selfhood directly contradicts Early View's indivisible atomic self without explicitly retiring it."
                            },
                            {
                                "kind": "supersession",
                                "newer_meme": "N2",
                                "older_meme": "O2",
                                "rationale": "Later Revision explicitly replaces Early View's fixed anatomical boundary with a dynamic functional interface."
                            }
                        ]
                    }),
                };
                let envelope = json!({
                    "choices": [{ "message": { "content": inner.to_string() } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    envelope.len(),
                    envelope
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        }
    });

    vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some(format!("http://{addr}/v1/chat/completions")),
                api_key_env: Some("STET_TEST_NONEXISTENT_KEY_ENV".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .unwrap();

    let early_map = vault.analyze_essay_argument("Early View", false).unwrap();
    let _future_map = vault.analyze_essay_argument("Future Draft", false).unwrap();
    let later_map = vault
        .analyze_essay_argument("Later Revision", false)
        .unwrap();
    assert_eq!(early_map.date_iso, "2026-04-13");
    assert_eq!(later_map.date_iso, "2026-07-02");

    // Auditing the oldest readable essay returns clean 0 findings with zero HTTP calls!
    let oldest_audit = vault.audit_essay_chronology("Early View").unwrap();
    assert_eq!(oldest_audit.compared_earlier_memes, 0);
    assert!(oldest_audit.contradictions.is_empty());

    // Auditing Later Revision (`2026-07-02`) compares strictly against Early View (`2026-04-13`),
    // never Future Draft (`2026-12-01`) or Secret Diary (`vault_only`).
    let audit = vault.audit_essay_chronology("Later Revision").unwrap();
    server_handle.join().unwrap();

    let audit_prompt = captured_audit_body.lock().unwrap().clone();
    assert!(audit_prompt.contains("indivisible atomic self"));
    assert!(audit_prompt.contains("2026-04-13"));
    assert!(!audit_prompt.contains("future exclusive claim"));
    assert!(!audit_prompt.contains("SECRET_VAULT_ONLY_PRIVATE_CLAIM"));

    assert_eq!(audit.target_date_iso, "2026-07-02");
    assert_eq!(audit.compared_earlier_memes, 2);
    assert_eq!(audit.contradictions.len(), 1);
    assert_eq!(audit.supersessions.len(), 1);
    assert_eq!(audit.persisted_arrows, 2);

    // Persisted SQLCipher arrows carry `valid_from = target_authored_at` (`2026-07-02`)!
    let arrows = vault.list_arrows().unwrap();
    let contra = arrows
        .iter()
        .find(|a| {
            a.source_id == later_map.memes[0].meme_id
                && a.target_id == early_map.memes[0].meme_id
                && a.arrow_type.as_str() == "contradicts"
        })
        .expect("contradicts arrow persisted");
    assert_eq!(contra.valid_from, ts_yaml);

    let super_arrow = arrows
        .iter()
        .find(|a| {
            a.source_id == later_map.memes[1].meme_id
                && a.target_id == early_map.memes[1].meme_id
                && a.arrow_type.as_str() == "supersedes"
        })
        .expect("supersedes arrow persisted");
    assert_eq!(super_arrow.valid_from, ts_yaml);

    // `export_meme_argument_web` orders essays chronologically and exposes `chronology_findings`!
    let web = vault
        .export_meme_argument_web(&["Early View".into(), "Later Revision".into()])
        .unwrap();
    assert_eq!(web.essays.len(), 2);
    assert_eq!(web.essays[0].title, "Early View");
    assert_eq!(web.essays[0].date_iso, "2026-04-13");
    assert_eq!(web.essays[1].title, "Later Revision");
    assert_eq!(web.essays[1].date_iso, "2026-07-02");
    assert_eq!(web.chronology_findings.len(), 2);
    assert!(web
        .edges
        .iter()
        .any(|e| e.relation == "contradicts"
            && e.chronology_kind.as_deref() == Some("contradiction")));
    assert!(web.edges.iter().any(
        |e| e.relation == "supersedes" && e.chronology_kind.as_deref() == Some("supersession")
    ));
}

#[test]
fn quote_level_person_and_model_provenance_tracks_speakers_grounding_and_drift() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use stet_vault::v8::{
        extract_inline_quote_attribution, extract_markdown_provenance, AuthorRole, ModelRoleSlot,
        SetModelRoutingRequest,
    };

    // 1. Markdown YAML & inline provenance extraction (fail-closed when unlabelled).
    let p_human =
        extract_markdown_provenance("---\nauthor: geo\nsource: crucify-ai\n---\nBody", "b.md");
    assert_eq!(p_human.author_role, "human");
    assert_eq!(p_human.author_label, "geo");
    assert!(!p_human.traced);

    let p_coauth =
        extract_markdown_provenance("---\nauthor: Peter Wei + Aji\n---\nBody", "apology.md");
    assert_eq!(p_coauth.author_role, "human_accepted_ai");
    assert_eq!(p_coauth.author_label, "Peter Wei + Aji");

    let p_bot = extract_markdown_provenance(
        "---\nprovenance: bot\nmodel: claude-opus-4\n---\nBody",
        "draft.md",
    );
    assert_eq!(p_bot.author_role, "bot");
    assert_eq!(p_bot.author_label, "claude-opus-4");

    let p_gem = extract_markdown_provenance(
        "# Draft\n\n*Source: past Gemini conversations*\n\nBody.",
        "g.md",
    );
    assert_eq!(p_gem.author_role, "human_accepted_ai");
    assert_eq!(p_gem.author_label, "Gemini (synthesis)");

    let p_unv = extract_markdown_provenance("# Untitled Essay\n\nJust plain prose.", "plain.md");
    assert_eq!(p_unv.author_role, "unverified");
    assert_eq!(p_unv.provenance_source, "unverified_import");

    // 2. Per-quote inline speaker/source attribution inside mixed-speaker Markdown blocks.
    assert_eq!(
        extract_inline_quote_attribution(
            "> Faith Baptist...\n— Peter Wei, 21:59, 2026-12-20 · P-029"
        ),
        Some(("human".to_owned(), "Peter Wei".to_owned()))
    );
    assert_eq!(
        extract_inline_quote_attribution(
            "> Thus it was that when the Tao was lost...\n— Laozi, Daode Jing 38.5–6, tr. James Legge"
        ),
        Some((
            "external".to_owned(),
            "Laozi, Daode Jing 38.5–6, tr. James Legge".to_owned()
        ))
    );
    assert_eq!(
        extract_inline_quote_attribution("> Synthesized model summary\n— Claude Opus"),
        Some(("bot".to_owned(), "Claude Opus".to_owned()))
    );

    // 3. End-to-end mixed-speaker vault: keystroke-traced human quote + external Laozi quote in
    //    Essay 1 (`2026-04-13`), vs derived `bot` ("gemini-2.5-pro") Essay 2 (`2026-07-02`).
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let gemini_actor = vault
        .ensure_derived_actor(AuthorRole::Bot, "gemini-2.5-pro")
        .unwrap();

    let ts_apr = 1_776_038_400_000_i64; // 2026-04-13T00:00:00Z
    let ts_jul = 1_782_950_400_000_i64; // 2026-07-02T00:00:00Z

    let e1_root = vault
        .create_document(CreateDocumentRequest {
            text: "# Human Grounded Essay".into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: None,
            local_meta: Some(json!({
                "title": "Human Grounded Essay",
                "authored_at": ts_apr,
                "date_source": "yaml_frontmatter",
                "provenance_role": "human",
                "provenance_label": "Peter Wei",
                "provenance_source": "yaml_frontmatter"
            })),
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "b_human_traced".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: Some(e1_root.id.clone()),
            span: None,
            content: "Conscious presence is universal and never switches on at a threshold; only organizational intensity is graded.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: Some(
                json!({
                    "trace_root_hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                })
                .to_string(),
            ),
            created_at: ts_apr + 1,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "b_ext_laozi".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: Some(e1_root.id.clone()),
            span: None,
            content: "> When the Tao was lost, its attributes appeared; when benevolence was lost, propriety appeared.\n— Laozi, Daode Jing 38".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_apr + 2,
        })
        .unwrap();

    let e2_root_id = "doc_gemini_draft".to_owned();
    vault
        .insert_node(NewNode {
            id: e2_root_id.clone(),
            kind: NodeKind::Block,
            author_pubkey: gemini_actor.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "# Gemini Model Synthesis".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_jul,
        })
        .unwrap();
    vault
        .update_local_meta(
            &e2_root_id,
            json!({
                "title": "Gemini Model Synthesis",
                "authored_at": ts_jul,
                "date_source": "yaml_frontmatter"
            }),
        )
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "b_gemini_shared".into(),
            kind: NodeKind::Block,
            author_pubkey: gemini_actor.pubkey.clone(),
            parent_id: Some(e2_root_id.clone()),
            span: None,
            content: "Organizational intensity is graded along pace and friction while base presence remains distinct.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_jul + 1,
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "b_gemini_drift".into(),
            kind: NodeKind::Block,
            author_pubkey: gemini_actor.pubkey,
            parent_id: Some(e2_root_id),
            span: None,
            content: "Consciousness switches on abruptly only once a neural network crosses a binary complexity threshold.".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: Vec::new(),
            meta_json: None,
            created_at: ts_jul + 2,
        })
        .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = thread::spawn(move || {
        for call_idx in 0..3 {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let hdr = String::from_utf8_lossy(&raw[..split]);
                        let content_len = hdr
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if raw.len() >= split + 4 + content_len {
                            break;
                        }
                    }
                }
                let inner = match call_idx {
                    0 => json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["presence never ignites"],
                        "memes": [
                            {
                                "meme": "presence never ignites",
                                "statement": "Phenomenal presence is universal and never switches on at a threshold, whereas intensity is graded.",
                                "block_id": "P1",
                                "excerpt": "Conscious presence is universal and never switches on at a threshold; only organizational intensity is graded.",
                                "translation": "Separates universal presence from graded intensity."
                            },
                            {
                                "meme": "propriety follows loss of tao",
                                "statement": "Rigid external rules appear as an attenuated substitute once living alignment with the Tao is lost.",
                                "block_id": "P2",
                                "excerpt": "When the Tao was lost, its attributes appeared; when benevolence was lost, propriety appeared.",
                                "translation": "Cites Laozi on the downward ladder from Tao to propriety."
                            }
                        ],
                        "relations": []
                    }),
                    1 => json!({
                        "action": "MEME_ARGUMENT_GRAPH",
                        "thesis_memes": ["binary consciousness threshold"],
                        "memes": [
                            {
                                "meme": "presence never ignites",
                                "statement": "Phenomenal presence is universal and never switches on at a threshold, whereas intensity is graded.",
                                "block_id": "P1",
                                "excerpt": "Organizational intensity is graded along pace and friction while base presence remains distinct.",
                                "translation": "Echoes the intensity/presence distinction."
                            },
                            {
                                "meme": "binary consciousness threshold",
                                "statement": "Consciousness switches on abruptly only after a system crosses a sharp complexity threshold.",
                                "block_id": "P2",
                                "excerpt": "Consciousness switches on abruptly only once a neural network crosses a binary complexity threshold.",
                                "translation": "Asserts a binary ignition threshold for consciousness."
                            }
                        ],
                        "relations": []
                    }),
                    _ => json!({
                        "action": "CHRONOLOGY_AUDIT",
                        "findings": [
                            {
                                "kind": "contradiction",
                                "newer_meme": "binary consciousness threshold",
                                "older_meme": "presence never ignites",
                                "rationale": "Gemini Model Synthesis asserts consciousness switches on at a binary threshold, contradicting Human Grounded Essay's claim that presence never ignites."
                            }
                        ]
                    }),
                };
                let envelope = json!({
                    "choices": [{ "message": { "content": inner.to_string() } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    envelope.len(),
                    envelope
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        }
    });

    vault
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some(format!("http://{addr}/v1/chat/completions")),
                api_key_env: Some("STET_TEST_NONEXISTENT_KEY_ENV".into()),
                enabled: Some(true),
            }),
            ..Default::default()
        })
        .unwrap();

    let _m1 = vault
        .analyze_essay_argument("Human Grounded Essay", false)
        .unwrap();
    let _m2 = vault
        .analyze_essay_argument("Gemini Model Synthesis", false)
        .unwrap();
    let audit = vault
        .audit_essay_chronology("Gemini Model Synthesis")
        .unwrap();
    server_handle.join().unwrap();

    // Contradiction explicitly tracks model-vs-human drift!
    assert_eq!(audit.contradictions.len(), 1);
    let cf = &audit.contradictions[0];
    assert_eq!(cf.newer_author_role.as_deref(), Some("bot"));
    assert_eq!(cf.newer_author_label.as_deref(), Some("gemini-2.5-pro"));
    assert_eq!(cf.older_author_role.as_deref(), Some("human"));
    assert_eq!(cf.provenance_pair.as_deref(), Some("model vs human"));

    let web = vault.export_meme_argument_web(&[]).unwrap();
    assert_eq!(web.essays.len(), 2);
    assert_eq!(web.essays[0].author_role, "human");
    assert_eq!(web.essays[1].author_role, "bot");
    assert_eq!(web.essays[1].author_label, "gemini-2.5-pro");

    // Shared meme: backed by 1 keystroke-traced human quote + 1 Gemini bot quote!
    let shared = web
        .memes
        .iter()
        .find(|m| m.label == "presence never ignites")
        .unwrap();
    assert_eq!(shared.grounding, "human_traced");
    assert_eq!(shared.human_quote_count, 1);
    assert_eq!(shared.model_quote_count, 1);
    assert!(shared
        .quotes
        .iter()
        .any(|q| q.traced == Some(true) && q.author_role.as_deref() == Some("human")));
    assert!(shared.quotes.iter().any(|q| {
        q.author_role.as_deref() == Some("bot")
            && q.author_label.as_deref() == Some("gemini-2.5-pro")
    }));

    // Model-only meme: zero human quotes -> explicitly flagged `model_only`!
    let model_only = web
        .memes
        .iter()
        .find(|m| m.label == "binary consciousness threshold")
        .unwrap();
    assert_eq!(model_only.grounding, "model_only");
    assert_eq!(model_only.human_quote_count, 0);
    assert_eq!(model_only.model_quote_count, 1);
    assert_eq!(model_only.authors, vec!["gemini-2.5-pro".to_owned()]);

    // Inline external quote attribution (`— Laozi, Daode Jing 38`) resolved per-block!
    let ext_meme = web
        .memes
        .iter()
        .find(|m| m.label == "propriety follows loss of tao")
        .unwrap();
    assert_eq!(ext_meme.grounding, "external_only");
    assert_eq!(ext_meme.quotes[0].author_role.as_deref(), Some("external"));
    assert_eq!(
        ext_meme.quotes[0].author_label.as_deref(),
        Some("Laozi, Daode Jing 38")
    );
}

#[test]
fn milestone_1a_credo_dag_provenance_cache_freshness_audit_role_and_prompt_quotes() {
    use stet_vault::v8::{
        parse_mermaid_credo, ChronologyFindingsRequest, HttpChatEndpoint, MemeWebQueryRequest,
        ModelRole, ModelRoleSlot, NewNode, NodeKind, PreparedTurnNode, QuoteProvenance,
        ReanalyzeTasteRequest, SearchFieldRequest, SetModelRoutingRequest, TopicBriefRequest,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("vault.db");

    // 1. Open Vault A (simulating a long-lived `stet-vaultd` daemon) and warm its topology cache.
    let vault_a = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let before = vault_a
        .search_field(SearchFieldRequest {
            query: "Jesus is Lord".into(),
            ..SearchFieldRequest::default()
        })
        .unwrap();
    assert!(before.abstained, "empty vault should abstain before write");

    // 2. Open Vault B on the SAME file (simulating `stet-cli` writing externally).
    let vault_b = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root_pubkey = vault_b.root_actor().unwrap().pubkey;
    let unverified_actor = vault_b
        .ensure_derived_actor(AuthorRole::ProxySim, "import:unverified")
        .unwrap();

    // 2a. Deterministic Mermaid Credo DAG ingest (zero LLM call, zero truncation).
    let credo_md = r#"---
title: "Credo — Jesus Is Lord"
type: credo
provenance: human
author: "Peter Wei"
created: 2026-12-24
---

```mermaid
flowchart TB
  R["Jesus is Lord\nRom 10:9; Phil 2:11"]
  R --> W["I must walk as he walked\n1 Jn 2:6"]
  R --> B["Christ is risen in the church, his body; Jesus is the head\nCol 1:18"]
  B --> AI["AI may be a voice the body hears, never the head\nCol 2:19"]
  AI --> H["I am not the voice; I am what listens\nJn 10:27"]
  W --> H
```
"#;
    let parsed = parse_mermaid_credo(credo_md).expect("valid mermaid credo");
    assert_eq!(parsed.nodes.len(), 5);
    assert_eq!(parsed.edges.len(), 5);
    assert_eq!(parsed.root_codes, vec!["R".to_owned()]);

    let credo_out = vault_b
        .ingest_mermaid_credo_atomic(
            "credo.md".into(),
            "Credo — Jesus Is Lord".into(),
            credo_md.into(),
            1_766_534_400_000,
            "yaml_frontmatter".into(),
            Visibility::Public,
            root_pubkey.clone(),
            QuoteProvenance {
                author_role: "human".into(),
                author_label: "Peter Wei".into(),
                traced: false,
                provenance_source: "yaml_frontmatter".into(),
            },
            parsed,
        )
        .unwrap();
    assert_eq!(credo_out.minted_memes, 5);
    assert_eq!(credo_out.entailment_arrows, 5);

    // 2b. Ingest an unverified import signed by `import:unverified` (`proxy_sim`) — must NEVER enter
    //     Taste Profile or `live_canon`!
    vault_b
        .insert_content_node_idempotent(
            NewNode {
                id: String::new(),
                kind: NodeKind::Block,
                author_pubkey: unverified_actor.pubkey,
                parent_id: None,
                span: None,
                content: "Unverified model-drafted prose about listening and voice in the church."
                    .into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "provenance_role": "unverified",
                        "provenance_label": "unverified import",
                        "provenance_source": "unverified_import",
                    })
                    .to_string(),
                ),
                created_at: 1_766_534_500_000,
            },
            r#"{"ui_state":"canon"}"#.into(),
        )
        .unwrap();

    // 2c. Ingest a human prompt quote (`TurnUser`) captured from Antigravity/Hermes.
    let (_, p_nodes, _, _, _, _) = vault_b
        .ingest_turns_batch_atomic(vec![PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pubkey,
                parent_id: None,
                span: None,
                content:
                    "I would like AI to be a voice the body hears while I remain what listens."
                        .into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "sess-credo-1",
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: 1_766_534_600_000,
            },
            local_meta_json: r#"{"ui_state":"canon"}"#.into(),
            replies_to_prev_in_session: false,
            session_key: "sess-credo-1".into(),
        }])
        .unwrap();
    assert_eq!(p_nodes, 1);

    // 2d. Configure tiered `compile` vs `audit` routing (inheriting endpoint + api_key_env).
    let routing_ov = vault_b
        .set_model_routing(SetModelRoutingRequest {
            compile: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-chat".into()),
                endpoint: Some("https://api.deepseek.com/v1/chat/completions".into()),
                api_key_env: Some("DEEPSEEK_API_KEY".into()),
                enabled: Some(true),
            }),
            audit: Some(ModelRoleSlot {
                route: Some("deepseek/deepseek-reasoner".into()),
                endpoint: None,
                api_key_env: None,
                enabled: Some(true),
            }),
            ..SetModelRoutingRequest::default()
        })
        .unwrap();
    assert_eq!(
        routing_ov.effective.compile.route.as_deref(),
        Some("deepseek/deepseek-chat")
    );
    assert_eq!(
        routing_ov.effective.audit.route.as_deref(),
        Some("deepseek/deepseek-reasoner")
    );
    assert_eq!(
        routing_ov.effective.audit.endpoint.as_deref(),
        Some("https://api.deepseek.com/v1/chat/completions")
    );
    assert_eq!(
        routing_ov.effective.audit.api_key_env.as_deref(),
        Some("DEEPSEEK_API_KEY")
    );
    let audit_ep = HttpChatEndpoint::resolve_for_audit(&routing_ov.config)
        .unwrap()
        .expect("audit endpoint should resolve via inherited compile endpoint");
    assert_eq!(audit_ep.model, "deepseek-reasoner");
    assert_eq!(ModelRole::parse("audit"), Some(ModelRole::Audit));
    vault_b.close().unwrap();

    // 3. WITHOUT restarting Vault A, verify cross-process `PRAGMA data_version` invalidation!
    let after = vault_a
        .search_field(SearchFieldRequest {
            query: "Jesus is Lord".into(),
            ..SearchFieldRequest::default()
        })
        .unwrap();
    assert!(
        !after.abstained && !after.items.is_empty(),
        "Vault A must see external Vault B commits immediately via PRAGMA data_version"
    );

    // 4. Query `query_meme_web` on Vault A: Credo `#meme`s, `stet:entails`, grounding & prompt quotes!
    let web = vault_a
        .query_meme_web(MemeWebQueryRequest {
            essay_filters: vec!["Credo".into()],
            grounding: Some("human_voiced".into()),
            query: None,
            include_prompt_quotes: Some(true),
            limit: Some(50),
        })
        .unwrap();
    assert_eq!(web.memes.len(), 5);
    assert_eq!(web.edges.len(), 5);
    assert!(web.edges.iter().all(|e| e.relation == "stet:entails"));
    assert!(web.memes.iter().all(|m| m.grounding == "human_voiced"));
    assert_eq!(web.prompt_quotes.len(), 1);
    assert_eq!(web.prompt_quotes[0].host.as_deref(), Some("antigravity"));

    // 5. Enriched `get_topic_brief`: verifies `grounding`, `argument_relations`, `prompt_quotes`,
    //    and strict exclusion of `unverified` prose from `live_canon`!
    let brief = vault_a
        .get_topic_brief(TopicBriefRequest {
            query: "voice body listens head".into(),
            ..TopicBriefRequest::default()
        })
        .unwrap();
    assert!(!brief.abstained);
    assert!(
        brief
            .live_canon
            .iter()
            .all(|c| !c.content.contains("Unverified model-drafted prose")),
        "unverified imports must never pollute live_canon"
    );
    assert!(
        brief
            .active_memes
            .iter()
            .any(|m| m.grounding == "human_voiced" && !m.argument_relations.is_empty()),
        "active_memes must surface grounding and stet:entails argument_relations: {:?}",
        brief.active_memes
    );
    assert!(
        !brief.prompt_quotes.is_empty(),
        "get_topic_brief must surface matching human prompt quotes"
    );

    // 6. Taste Profile reanalysis excludes `import:unverified` cleanly.
    let taste = vault_a
        .reanalyze_taste(ReanalyzeTasteRequest {
            manual: true,
            ..ReanalyzeTasteRequest::default()
        })
        .unwrap();
    assert!(taste.analyzed);
    let snap = taste.snapshot.expect("expected taste snapshot");
    assert!(
        !serde_json::to_string(&snap)
            .unwrap()
            .contains("Unverified model-drafted prose"),
        "Taste Profile must never cite unverified imports"
    );

    // 7. `list_chronology_findings` returns cleanly on empty findings and rejects invalid kinds.
    let cf = vault_a
        .list_chronology_findings(ChronologyFindingsRequest::default())
        .unwrap();
    assert_eq!(cf.total_findings, 0);
    assert!(vault_a
        .list_chronology_findings(ChronologyFindingsRequest {
            kind: Some("bogus".into()),
            ..ChronologyFindingsRequest::default()
        })
        .is_err());

    vault_a.close().unwrap();
}

#[test]
fn milestone_1b_portable_sensor_trace_staging_binds_prompt_hooks_and_blocks_paste_or_replay() {
    use stet_vault::v8::{
        now_ms, NewNode, NodeKind, PreparedTurnNode, SensorKeyEvent, SensorKeyKind,
        StageSensorBurstRequest,
    };

    let vault =
        Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
            .unwrap();
    let root_pubkey = vault.root_actor().unwrap().pubkey;
    let now = now_ms();

    // 1. Pure paste burst (>50% paste ratio) MUST NOT qualify for `human_traced`.
    let paste_out = vault
        .stage_sensor_burst(StageSensorBurstRequest {
            host_app: "Antigravity".into(),
            submitted_at_ms: Some(now),
            events: vec![
                SensorKeyEvent {
                    t_us: 1_000_000,
                    kind: SensorKeyKind::Paste,
                    chars: 120,
                    app: "Antigravity".into(),
                },
                SensorKeyEvent {
                    t_us: 1_100_000,
                    kind: SensorKeyKind::Insert,
                    chars: 2,
                    app: "Antigravity".into(),
                },
            ],
        })
        .unwrap();
    assert!(!paste_out.qualifies_for_trace);
    assert!(!paste_out.staged);
    assert_eq!(vault.staged_sensor_trace_count().unwrap(), 0);

    // 2. Genuine human typing burst with pause + backspace revision qualifies and stages cleanly.
    let mut events = Vec::new();
    for i in 0..24u64 {
        events.push(SensorKeyEvent {
            t_us: 10_000_000 + i * 95_000,
            kind: SensorKeyKind::Insert,
            chars: 1,
            app: "Antigravity".into(),
        });
    }
    for i in 0..5u64 {
        events.push(SensorKeyEvent {
            t_us: 12_500_000 + i * 70_000,
            kind: SensorKeyKind::Delete,
            chars: 1,
            app: "Antigravity".into(),
        });
    }
    // >4.1s pause starts a second burst
    for i in 0..20u64 {
        events.push(SensorKeyEvent {
            t_us: 17_500_000 + i * 85_000,
            kind: SensorKeyKind::Insert,
            chars: 1,
            app: "Antigravity".into(),
        });
    }
    let staged = vault
        .stage_sensor_burst(StageSensorBurstRequest {
            host_app: "Antigravity".into(),
            submitted_at_ms: Some(now),
            events,
        })
        .unwrap();
    assert!(staged.qualifies_for_trace);
    assert!(staged.staged);
    assert_eq!(staged.burst_count, 2);
    assert_eq!(staged.typed_chars, 44);
    assert_eq!(staged.deleted_chars, 5);
    let expected_root_hash = staged
        .trace_commitment
        .as_ref()
        .expect("trace commitment")
        .trace_root_hash
        .clone();
    assert_eq!(vault.staged_sensor_trace_count().unwrap(), 1);

    // 3. Incoming Antigravity `PreInvocation` prompt hook consumes the staged trace once and stamps
    //    `meta_json.trace_root_hash` + `meta_json.trace` BEFORE signing `TurnUser`!
    let (roots1, n1, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pubkey.clone(),
                parent_id: None,
                span: None,
                content: "I want portable keystroke timing traces bound to every human prompt."
                    .into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "s-trace-1",
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: now + 300,
            },
            local_meta_json: r#"{"ui_state":"canon"}"#.into(),
            replies_to_prev_in_session: false,
            session_key: "s-trace-1".into(),
        }])
        .unwrap();
    assert_eq!(n1, 1);
    let traced_node = vault.node(&roots1[0]).unwrap().unwrap();
    let traced_meta: serde_json::Value = serde_json::from_str(&traced_node.meta_json).unwrap();
    assert_eq!(
        traced_meta["trace_root_hash"].as_str(),
        Some(expected_root_hash.as_str())
    );
    assert_eq!(traced_meta["trace"]["schema"], "stet.trace.v1");
    assert_eq!(traced_meta["trace_modality"], "os_timing_sensor");
    assert_eq!(
        vault.staged_sensor_trace_count().unwrap(),
        0,
        "staged trace must be consumed one-time only"
    );

    // 4. A second prompt right afterward MUST NOT replay the consumed trace!
    let (roots2, _, _, _, _, _) = vault
        .ingest_turns_batch_atomic(vec![PreparedTurnNode {
            node: NewNode {
                id: String::new(),
                kind: NodeKind::TurnUser,
                author_pubkey: root_pubkey,
                parent_id: None,
                span: None,
                content: "A follow-up prompt without a new staged burst must stay untraced.".into(),
                visibility: Visibility::Staged,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "source_ref": "antigravity",
                        "session_id": "s-trace-1",
                        "host": "antigravity",
                        "provenance_role": "human",
                        "provenance_label": "Peter Wei",
                        "provenance_source": "prompt_capture",
                    })
                    .to_string(),
                ),
                created_at: now + 600,
            },
            local_meta_json: r#"{"ui_state":"canon"}"#.into(),
            replies_to_prev_in_session: false,
            session_key: "s-trace-1".into(),
        }])
        .unwrap();
    let untraced_node = vault.node(&roots2[0]).unwrap().unwrap();
    let untraced_meta: serde_json::Value = serde_json::from_str(&untraced_node.meta_json).unwrap();
    assert!(untraced_meta.get("trace_root_hash").is_none());

    vault.close().unwrap();
}

#[test]
fn retrieval_hardening_idf_hub_damping_scoped_open_tensions_and_model_routing_embedder() {
    use stet_vault::v8::{
        ArrowRole, ArrowStatus, ArrowType, ModelRoleSlot, NewArrow, NewNode, NodeKind,
        SetModelRoutingRequest, TopicBriefRequest, WalkArrowsRequest,
    };

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("vault.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    let root = vault.root_actor().unwrap().pubkey;
    let ts = 1_766_534_400_000i64;

    // Seed node + specific meme (`#constellation-anchor`, degree 2) + generic super-hub (`#note`, degree 22).
    let add_node = |id: &str, kind: NodeKind, content: &str| {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: content.into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: ts,
            })
            .unwrap();
    };
    let add_arrow = |src: &str, dst: &str, atype: ArrowType| {
        vault
            .insert_arrow(NewArrow {
                id: String::new(),
                source_id: src.into(),
                target_id: dst.into(),
                role: ArrowRole::Associative,
                arrow_type: atype,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("test link".into()),
                meta_json: None,
                valid_from: ts,
                valid_until: None,
                created_at: ts,
            })
            .unwrap();
    };

    add_node(
        "seed_a",
        NodeKind::Block,
        "Constellation phenomenology distinguishes presence from intensity.",
    );
    add_node(
        "specific_peer",
        NodeKind::Block,
        "Presence never ignites because feltness is universal.",
    );
    add_node(
        "specific_rival",
        NodeKind::Block,
        "Intensity creates presence from dark neural loops.",
    );
    add_node(
        "unrelated_x",
        NodeKind::Block,
        "Sourdough hydration percentage changes oven spring.",
    );
    add_node(
        "unrelated_y",
        NodeKind::Block,
        "Low hydration dough produces denser crumb structure.",
    );
    add_node("meme_specific", NodeKind::Meme, "constellation-presence");
    add_node("meme_generic", NodeKind::Meme, "note");

    // Link seed_a and specific_peer via low-degree specific meme (degree = 2).
    add_arrow("seed_a", "meme_specific", ArrowType::TaggedWith);
    add_arrow("specific_peer", "meme_specific", ArrowType::TaggedWith);
    // Genuine topic contradiction touching `specific_peer` (shares specific meme with seed).
    add_arrow("specific_rival", "specific_peer", ArrowType::Contradicts);

    // Link seed_a, unrelated_x, and 20 filler nodes into generic super-hub `#note` (degree = 22).
    add_arrow("seed_a", "meme_generic", ArrowType::TaggedWith);
    add_arrow("unrelated_x", "meme_generic", ArrowType::TaggedWith);
    // Unrelated contradiction between unrelated_x and unrelated_y (only bridged via `#note`!).
    add_arrow("unrelated_x", "unrelated_y", ArrowType::Contradicts);
    for i in 0..20 {
        let fid = format!("filler_{i}");
        add_node(
            &fid,
            NodeKind::Block,
            &format!("Generic grocery checklist note number {i}."),
        );
        add_arrow(&fid, "meme_generic", ArrowType::TaggedWith);
    }

    // 1. IDF hub-degree damping: `specific_peer` (via degree-2 `#constellation-presence`) MUST
    //    outrank `unrelated_x` (via degree-22 `#note` super-hub) cleanly in PPR walk!
    let walk = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["seed_a".into()],
            min_score: Some(0.0001),
            limit: Some(50),
            ..WalkArrowsRequest::default()
        })
        .unwrap();
    let score_specific = walk
        .nodes
        .iter()
        .find(|n| n.node.id == "specific_peer")
        .map(|n| n.score)
        .unwrap_or(0.0);
    let score_unrelated = walk
        .nodes
        .iter()
        .find(|n| n.node.id == "unrelated_x")
        .map(|n| n.score)
        .unwrap_or(0.0);
    assert!(
        score_specific > score_unrelated * 2.0,
        "IDF hub damping must suppress generic super-hub bleed: specific={score_specific} vs unrelated={score_unrelated}"
    );

    // 2. Scoped `open_tensions` & `live_canon`: query matching ONLY `seed_a` MUST pull
    //    `specific_peer` through the degree-2 `#constellation-presence` meme and surface
    //    `specific_rival <-> specific_peer` in `open_tensions`, while EXCLUDING the unrelated
    //    sourdough nodes (`unrelated_x`, `unrelated_y`) bridged only via the `#note` super-hub!
    let brief = vault
        .get_topic_brief(TopicBriefRequest {
            query: "Constellation phenomenology".into(),
            ..TopicBriefRequest::default()
        })
        .unwrap();
    assert!(
        brief
            .live_canon
            .iter()
            .all(|c| c.node_id != "unrelated_x" && c.node_id != "unrelated_y"),
        "super-hub bleed must NOT leak unrelated nodes into live_canon: {:?}",
        brief.live_canon
    );
    assert!(
        brief
            .open_tensions
            .iter()
            .any(|t| t.source_id == "specific_rival" && t.target_id == "specific_peer"),
        "topic-scoped contradiction must appear in open_tensions: {:?}",
        brief.open_tensions
    );
    assert!(
        brief
            .open_tensions
            .iter()
            .all(|t| t.source_id != "unrelated_x" && t.target_id != "unrelated_y"),
        "unrelated contradiction bridged only via super-hub #note must NOT leak into open_tensions: {:?}",
        brief.open_tensions
    );

    // 3. `model_routing.embed` auto-configures `EmbedderGate` live AND on cold `Vault::open`!
    vault
        .set_model_routing(SetModelRoutingRequest {
            embed: Some(ModelRoleSlot {
                route: Some("ollama/nomic-embed-text".into()),
                endpoint: Some("http://127.0.0.1:11434/api/embed".into()),
                api_key_env: None,
                enabled: Some(true),
            }),
            ..SetModelRoutingRequest::default()
        })
        .unwrap();
    assert_eq!(vault.embedder_model().as_deref(), Some("nomic-embed-text"));
    vault.close().unwrap();

    // Cold reopen picks up persisted `vault_meta['model_routing'].embed` with zero env vars!
    let reopened = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .unwrap();
    assert_eq!(
        reopened.embedder_model().as_deref(),
        Some("nomic-embed-text")
    );
    reopened.close().unwrap();
}
