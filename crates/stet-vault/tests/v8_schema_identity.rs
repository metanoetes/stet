//! Stage 1 gate for the v8 module: fresh schema, the real v7 → v8 migration, encrypted restart,
//! and root/derived identity. See `docs/STAGE1_PROPOSAL.md` §2–3.
//!
//! Every vault here is opened with injected entropy (`*_with_entropy`), so no test touches OS
//! randomness, a keychain, or a prompt.

use std::collections::BTreeMap;

use stet_vault::store::{
    ActorKind, DshTurnImport, EdgeStatus, Key, NewActor, NewChange, NewEdge, NewPost, NodeInput,
    Visibility as V7Visibility,
};
use stet_vault::v8::embedding::hash_embedding_384;
use stet_vault::v8::retrieval::SearchFieldRequest;
use stet_vault::v8::{
    self, identity, schema, ArrowRole, ArrowStatus, ArrowType, AuthorRole, KeyOrigin,
    LiveProjection, MigrationReport, NewArrow, NewLiveProjection, NewNode, NodeKind, RootEntropy,
    Vault, Visibility, SCHEMA_VERSION_V8,
};

const KEY: [u8; 32] = [0x42; 32];
const ENTROPY: [u8; 32] = [0x07; 32];

fn key() -> Key {
    Key::from_bytes(KEY)
}

fn hex64(byte: u8) -> String {
    hex::encode([byte; 32])
}

fn sha256_hex(text: &str) -> String {
    schema::sha256_hex(text.as_bytes())
}

// ---- the v7 fixture -----------------------------------------------------------------------

struct Fixture {
    root_post: String,
    child_post: String,
    pruned_post: String,
    vault_post: String,
    tag_post: String,
    prompt0: String,
    response0: String,
    prompt1: String,
    response1: String,
    answer0: String,
    next0: String,
    next1: String,
    tag_edge: String,
    support_edge: String,
    proposed_edge: String,
    echo_edge: String,
    mystery_edge: String,
    root_heads: Vec<String>,
}

/// A realistic v7 vault: two actors, five manual posts (one pruned, one vault-only), projections
/// with multi-head frontiers, votes/walks, canon/proposed/unmapped edges, and two imported DSH
/// turns (which add `answers` + `next` edges between turn posts).
fn build_v7_vault(path: &std::path::Path) -> Fixture {
    let vault = stet_vault::store::Vault::open(path, key()).expect("open v7");
    let human = [0x11; 32];
    let bot = [0x22; 32];
    let f = Fixture {
        root_post: "p-root".into(),
        child_post: "p-child".into(),
        pruned_post: "p-pruned".into(),
        vault_post: "p-vault".into(),
        tag_post: "p-tag".into(),
        prompt0: String::new(),
        response0: String::new(),
        prompt1: String::new(),
        response1: String::new(),
        answer0: String::new(),
        next0: String::new(),
        next1: String::new(),
        tag_edge: "e-tag".into(),
        support_edge: "e-support".into(),
        proposed_edge: "e-proposed".into(),
        echo_edge: "e-echo".into(),
        mystery_edge: "e-mystery".into(),
        root_heads: vec!["c".repeat(64), "a".repeat(64)],
    };
    vault
        .create_actor(NewActor {
            pubkey: human,
            kind: ActorKind::Human,
            label: "Peter".into(),
            parent_pubkey: None,
            created_at: 1_000,
        })
        .expect("human actor");
    vault
        .create_actor(NewActor {
            pubkey: bot,
            kind: ActorKind::Bot,
            label: "agent".into(),
            parent_pubkey: Some(human),
            created_at: 1_001,
        })
        .expect("bot actor");

    let post =
        |id: &str, parent: Option<&str>, visibility, vault_only: bool, created_at: i64| NewPost {
            post_id: id.into(),
            parent_post_id: parent.map(Into::into),
            author_pubkey: human,
            board: "notes".into(),
            visibility,
            vault_only,
            created_at,
        };
    vault
        .create_post(post(&f.root_post, None, V7Visibility::Canon, false, 1_000))
        .expect("root post");
    vault
        .create_post(post(
            &f.child_post,
            Some(&f.root_post),
            V7Visibility::Open,
            false,
            1_010,
        ))
        .expect("child post");
    vault
        .create_post(post(
            &f.pruned_post,
            Some(&f.root_post),
            V7Visibility::Pruned,
            false,
            1_020,
        ))
        .expect("pruned post");
    vault
        .create_post(post(
            &f.vault_post,
            Some(&f.root_post),
            V7Visibility::Canon,
            true,
            1_030,
        ))
        .expect("vault-only post");
    vault
        .create_post(NewPost {
            author_pubkey: bot,
            ..post(&f.tag_post, None, V7Visibility::Open, false, 1_040)
        })
        .expect("tag post");

    // Projections: the root post has two blocks and an unsorted, two-head frontier.
    let node = |id: &str, ordinal: i64, heading: bool, text: &str| NodeInput {
        node_id: id.into(),
        ordinal,
        kind: if heading {
            stet_vault::store::NodeKind::Heading
        } else {
            stet_vault::store::NodeKind::Paragraph
        },
        text: text.into(),
        attribution_json: "{}".into(),
    };
    vault
        .append_change(NewChange {
            post_id: f.root_post.clone(),
            author_pubkey: human,
            change_hash: [0xaa; 32],
            heads: f.root_heads.clone(),
            change_bytes: vec![1, 2, 3],
            created_at: 1_100,
            base_tx_id: None,
            nodes: Some(vec![
                node("n1", 0, false, "Hello root"),
                node("n2", 1, true, "Title"),
            ]),
        })
        .expect("root change");
    vault
        .append_change(NewChange {
            post_id: f.child_post.clone(),
            author_pubkey: human,
            change_hash: [0xbb; 32],
            heads: vec!["d".repeat(64)],
            change_bytes: vec![4],
            created_at: 1_110,
            base_tx_id: None,
            nodes: Some(vec![node("n1", 0, false, "child text")]),
        })
        .expect("child change");

    let edge =
        |id: &str, src: &str, dst: &str, ty: &str, author: [u8; 32], status: EdgeStatus| NewEdge {
            edge_id: id.into(),
            source_post_id: src.into(),
            target_post_id: dst.into(),
            edge_type: ty.into(),
            author_pubkey: author,
            rationale: format!("why {id}"),
            status: Some(status),
            anchor_node_id: None,
            data_json: "{\"quote\":\"q\"}".into(),
            created_at: 1_200,
        };
    vault
        .create_edge(edge(
            &f.tag_edge,
            &f.child_post,
            &f.tag_post,
            "subtag_of",
            human,
            EdgeStatus::Canon,
        ))
        .expect("subtag_of");
    vault
        .create_edge(edge(
            &f.support_edge,
            &f.child_post,
            &f.root_post,
            "supports",
            human,
            EdgeStatus::Canon,
        ))
        .expect("supports");
    vault
        .create_edge(edge(
            &f.proposed_edge,
            &f.tag_post,
            &f.root_post,
            "contradicts",
            bot,
            EdgeStatus::Proposed,
        ))
        .expect("proposed contradicts");
    vault
        .create_edge(edge(
            &f.echo_edge,
            &f.child_post,
            &f.tag_post,
            "echoes",
            human,
            EdgeStatus::Canon,
        ))
        .expect("echoes");
    vault
        .create_edge(edge(
            &f.mystery_edge,
            &f.root_post,
            &f.tag_post,
            "mystery_link",
            human,
            EdgeStatus::Canon,
        ))
        .expect("unmapped type");
    vault
        .vote_edge(&f.support_edge, &human, 1, 1_301)
        .expect("human vote");
    for i in 0..3 {
        vault
            .record_edge_walk(&f.support_edge, &human, "out", 1_310 + i)
            .expect("walk");
    }

    // Two DSH turns: `response --answers--> prompt` and `prompt --next--> response`, plus
    // `previous_message --next--> prompt` for the second turn.
    let mut f = f;
    for turn in 0..2i64 {
        let result = vault
            .import_dsh_turn(DshTurnImport {
                session_id: "s1".into(),
                turn,
                prompt_text: format!("What is v8? ({turn})"),
                response_text: format!("A schema. ({turn})"),
                prompt_event_seqs: vec![turn * 2],
                response_event_seqs: vec![turn * 2 + 1],
                prompt_message_ids: vec![format!("m{}", turn * 2)],
                response_message_ids: vec![format!("m{}", turn * 2 + 1)],
                started_at_ms: 2_000 + turn * 100,
                ended_at_ms: 2_050 + turn * 100,
                outcome: "ok".into(),
                provider: Some("test".into()),
                model: Some("test-model".into()),
                parent_session_id: None,
                extractor_version: "t1".into(),
                human_pubkey: human,
                bot_pubkey: bot,
                imported_at_ms: 2_200 + turn * 10,
            })
            .expect("import dsh turn");
        match turn {
            0 => {
                f.prompt0 = result.prompt_post_id;
                f.response0 = result.response_post_id;
                f.answer0 = result.answer_edge_id;
                assert_eq!(result.next_edge_ids.len(), 1);
                f.next0 = result.next_edge_ids[0].clone();
            }
            _ => {
                f.prompt1 = result.prompt_post_id;
                f.response1 = result.response_post_id;
                assert_eq!(
                    result.next_edge_ids.len(),
                    2,
                    "previous_message -> prompt and prompt -> response"
                );
                // The cross-turn link is the `next` arrow whose target is this prompt.
                f.next1 = vault
                    .list_edges()
                    .unwrap()
                    .into_iter()
                    .find(|e| e.edge_type == "next" && e.target_post_id == f.prompt1)
                    .expect("previous_message -> prompt")
                    .edge_id;
            }
        }
    }
    vault.close().expect("close v7");
    f
}

// ---- tests --------------------------------------------------------------------------------

#[test]
fn fresh_v8_creates_schema_and_root_once() {
    let vault = Vault::open_in_memory_with_entropy(key(), RootEntropy::from_bytes(ENTROPY))
        .expect("fresh v8");
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION_V8);
    assert_eq!(Vault::expected_schema_version(), 8);
    let pragmas = vault.pragma_state().unwrap();
    assert_eq!(pragmas.user_version, 8);
    assert!(pragmas.foreign_keys);
    assert_eq!(pragmas.synchronous, 2);
    assert!(!vault.vec_version().unwrap().is_empty(), "vec0 is loaded");
    assert!(
        vault.migration_report().unwrap().is_none(),
        "fresh, not migrated"
    );
    assert!(vault.archive_counts().unwrap().is_empty());
    assert_eq!(vault.foreign_key_check().unwrap(), 0);

    // Root identity: exactly one, created silently, human, root origin, no operator.
    let root = vault.root_actor().unwrap();
    assert_eq!(root.author_role, AuthorRole::Human);
    assert_eq!(root.key_origin, KeyOrigin::RootSecp256k1);
    assert!(root.operator_key.is_none());
    assert!(root.display_name.is_some());
    assert_eq!(root.pubkey.len(), 64);
    assert_eq!(vault.list_actors().unwrap(), vec![root.clone()]);
    assert_eq!(
        vault.root_actor().unwrap(),
        root,
        "root is returned, never re-minted"
    );

    // The phrase is 24 words, checksum-valid, and really derives the stored root.
    let phrase = vault.export_recovery_phrase().unwrap();
    assert_eq!(phrase.split(' ').count(), identity::RECOVERY_PHRASE_WORDS);
    let material = identity::derive_root(&RootEntropy::from_bytes(ENTROPY)).unwrap();
    assert_eq!(phrase, material.mnemonic);
    assert_eq!(root.pubkey, material.pubkey_hex);
    assert_eq!(
        identity::parse_phrase(&phrase).unwrap().to_seed(""),
        material.seed
    );

    // A different entropy yields a different root on a different vault.
    let other =
        Vault::open_in_memory_with_entropy(key(), RootEntropy::from_bytes([9; 32])).unwrap();
    assert_ne!(other.root_actor().unwrap().pubkey, root.pubkey);
    assert_ne!(other.export_recovery_phrase().unwrap(), phrase);

    // BIP-340 with the stored root key round-trips.
    let digest = identity::sha256_digest(b"stet v8");
    let signature = vault.sign_as_root(&digest).unwrap();
    assert!(identity::verify_bip340(&root.pubkey, &digest, &signature).unwrap());

    // A second in-memory vault with the same entropy is the same identity (determinism).
    let again =
        Vault::open_in_memory_with_entropy(key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    assert_eq!(
        again.root_actor().unwrap().pubkey,
        root.pubkey,
        "same entropy, same key; created_at is wall-clock"
    );
    vault.close().unwrap();
    other.close().unwrap();
    again.close().unwrap();
}

#[test]
fn v8_writes_are_typed_gated_and_durable() {
    let vault =
        Vault::open_in_memory_with_entropy(key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    let root = vault.root_actor().unwrap();
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "agent-a")
        .unwrap();
    let heads = vec!["b".repeat(64), "a".repeat(64), "a".repeat(64)];
    let ack = vault
        .insert_node(NewNode {
            id: "n-root".into(),
            kind: NodeKind::TurnUser,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "question".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: heads.clone(),
            meta_json: Some(r#"{"ui_state":"canon"}"#.into()),
            created_at: 10,
        })
        .unwrap();
    assert!(ack.tx_id().is_none(), "v8 has no post_changes tx_id");
    let node = vault.node("n-root").unwrap().unwrap();
    assert_eq!(
        node.author_role,
        AuthorRole::Human,
        "role copied from actors"
    );
    assert_eq!(node.visibility, Visibility::Public);
    let meta: serde_json::Value = serde_json::from_str(&node.meta_json).unwrap();
    assert_eq!(
        meta["head_hash"],
        sha256_hex(&format!("{}\n{}\n", "a".repeat(64), "b".repeat(64)))
    );
    assert_eq!(
        meta["heads"],
        serde_json::json!(["a".repeat(64), "b".repeat(64)])
    );
    assert_eq!(meta["ui_state"], "canon");
    assert!(
        matches!(
            vault.insert_node(NewNode {
                id: "n-root".into(),
                ..new_node("x", &root.pubkey)
            }),
            Err(stet_vault::store::StoreError::Sqlite(_))
        ),
        "ids are unique"
    );

    // Bot/proxy may only propose; the author role is looked up, not trusted.
    vault
        .insert_node(NewNode {
            id: "n-reply".into(),
            kind: NodeKind::TurnAssistant,
            ..new_node("answer", &bot.pubkey)
        })
        .unwrap();
    let replies = ArrowType::RepliesTo;
    let err = vault
        .insert_arrow(NewArrow {
            id: "a-proposed".into(),
            source_id: "n-reply".into(),
            target_id: "n-root".into(),
            role: ArrowRole::Causal,
            arrow_type: replies.clone(),
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("bot claims canon".into()),
            meta_json: None,
            valid_from: 20,
            valid_until: None,
            created_at: 20,
        })
        .unwrap_err();
    assert!(matches!(
        err,
        stet_vault::store::StoreError::BotEdgeStatusForbidden { .. }
    ));
    let arrow = NewArrow {
        id: "a-proposed".into(),
        source_id: "n-reply".into(),
        target_id: "n-root".into(),
        role: ArrowRole::Causal,
        arrow_type: replies.clone(),
        author_pubkey: bot.pubkey.clone(),
        status: ArrowStatus::Proposed,
        rationale: Some("answers".into()),
        meta_json: None,
        valid_from: 20,
        valid_until: None,
        created_at: 20,
    };
    vault.insert_arrow(arrow.clone()).unwrap();
    let stored = vault.arrow("a-proposed").unwrap().unwrap();
    assert_eq!(stored.status, ArrowStatus::Proposed);
    assert_eq!(stored.arrow_type, replies);
    assert_eq!(stored.role, ArrowRole::Causal);
    let meta: serde_json::Value = serde_json::from_str(&stored.meta_json).unwrap();
    assert_eq!(meta["rationale"], "answers");

    // Role/type agreement (the DDL CHECK, enforced before SQL), endpoints, and self-loops.
    let bad_role = vault
        .insert_arrow(NewArrow {
            role: ArrowRole::Structural,
            ..arrow.clone()
        })
        .unwrap_err();
    assert!(matches!(
        bad_role,
        stet_vault::store::StoreError::EdgeConflict(_)
    ));
    let dangling = vault
        .insert_arrow(NewArrow {
            id: "a-dangling".into(),
            target_id: "nope".into(),
            ..arrow.clone()
        })
        .unwrap_err();
    assert!(matches!(
        dangling,
        stet_vault::store::StoreError::InvalidInput(_)
    ));
    let open = vault
        .insert_arrow(NewArrow {
            id: "a-open".into(),
            source_id: "n-root".into(),
            target_id: "n-reply".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Namespaced("recipe:late".into()),
            author_pubkey: root.pubkey.clone(),
            status: ArrowStatus::Canon,
            ..arrow.clone()
        })
        .unwrap();
    assert!(open.tx_id().is_none());
    // An arrow may point at another arrow (no FK; validated in-transaction).
    vault
        .insert_arrow(NewArrow {
            id: "a-meta".into(),
            source_id: "a-open".into(),
            target_id: "n-root".into(),
            ..arrow.clone()
        })
        .unwrap();
    assert_eq!(vault.list_arrows().unwrap().len(), 3);

    // The scratchpad and witnesses.
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: "n-root".into(),
            block_id: "b1".into(),
            kind: v8::ProjectionKind::Code,
            content: "let x = 1;".into(),
            head_hash: "h".into(),
            updated_at: 30,
        })
        .unwrap();
    vault
        .upsert_live_projection(NewLiveProjection {
            content: "let x = 2;".into(),
            updated_at: 31,
            ..NewLiveProjection {
                doc_id: "n-root".into(),
                block_id: "b1".into(),
                kind: v8::ProjectionKind::Code,
                content: String::new(),
                head_hash: "h".into(),
                updated_at: 0,
            }
        })
        .unwrap();
    let projections = vault.list_live_projections().unwrap();
    assert_eq!(projections.len(), 1);
    assert_eq!(projections[0].content, "let x = 2;");
    let missing = projections[0].clone();
    assert!(matches!(
        vault.upsert_live_projection(NewLiveProjection {
            doc_id: "missing".into(),
            ..projection_new(&missing)
        }),
        Err(stet_vault::store::StoreError::PostNotFound(_))
    ));
    vault
        .upsert_arrow_witness(v8::NewArrowWitness {
            content_node_id: "n-reply".into(),
            arrow_id: "a-proposed".into(),
            survived: true,
            session_day: "2026-12-22".into(),
            created_at: 40,
        })
        .unwrap();
    vault
        .upsert_arrow_witness(v8::NewArrowWitness {
            survived: false,
            ..v8::NewArrowWitness {
                content_node_id: "n-reply".into(),
                arrow_id: "a-proposed".into(),
                survived: true,
                session_day: "2026-12-22".into(),
                created_at: 41,
            }
        })
        .unwrap();
    let witnesses = vault.list_witnesses().unwrap();
    assert_eq!(witnesses.len(), 1);
    assert!(!witnesses[0].survived, "survived may flip");
    assert!(matches!(
        vault.upsert_arrow_witness(v8::NewArrowWitness {
            arrow_id: "nope".into(),
            ..v8::NewArrowWitness {
                content_node_id: "n-reply".into(),
                arrow_id: "a-proposed".into(),
                survived: true,
                session_day: "d".into(),
                created_at: 1
            }
        }),
        Err(stet_vault::store::StoreError::EdgeNotFound(_))
    ));

    // The visibility gate inherits from ancestors and ignores arrow status/validity.
    let secret = vault
        .ensure_derived_actor(AuthorRole::HumanAcceptedAi, "editor")
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "n-secret".into(),
            visibility: Visibility::VaultOnly,
            ..new_node("private", &secret.pubkey)
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "n-under-secret".into(),
            parent_id: Some("n-secret".into()),
            visibility: Visibility::Public,
            ..new_node("child of private", &root.pubkey)
        })
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "n-via-arrow".into(),
            ..new_node("public, but contained", &root.pubkey)
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "a-contains".into(),
            source_id: "n-secret".into(),
            target_id: "n-via-arrow".into(),
            role: ArrowRole::Structural,
            arrow_type: ArrowType::Contains,
            author_pubkey: root.pubkey.clone(),
            status: ArrowStatus::Pruned,
            ..arrow.clone()
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("n-under-secret").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(
        vault.effective_visibility("n-via-arrow").unwrap(),
        Some(Visibility::VaultOnly),
        "a pruned link still hides"
    );
    // Proposed causal links from staged bot replies must NOT suppress a public root.
    assert_eq!(
        vault.effective_visibility("n-root").unwrap(),
        Some(Visibility::Public)
    );
    // Canon causal links DO propagate staged visibility both ways.
    vault
        .insert_arrow(NewArrow {
            id: "a-canon-staged".into(),
            source_id: "n-reply".into(),
            target_id: "n-root".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root.pubkey.clone(),
            status: ArrowStatus::Canon,
            ..arrow.clone()
        })
        .unwrap();
    assert_eq!(
        vault.effective_visibility("n-root").unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility("n-secret").unwrap(),
        Some(Visibility::VaultOnly)
    );
    assert_eq!(vault.effective_visibility("missing").unwrap(), None);
    vault.close().unwrap();
}

fn new_node(content: &str, author: &str) -> NewNode {
    NewNode {
        id: String::new(),
        kind: NodeKind::Block,
        author_pubkey: author.into(),
        parent_id: None,
        span: None,
        content: content.into(),
        visibility: Visibility::Staged,
        publish_after: None,
        heads: vec![],
        meta_json: None,
        created_at: 1,
    }
}

fn projection_new(p: &LiveProjection) -> NewLiveProjection {
    NewLiveProjection {
        doc_id: p.doc_id.clone(),
        block_id: p.block_id.clone(),
        kind: p.kind,
        content: p.content.clone(),
        head_hash: p.head_hash.clone(),
        updated_at: p.updated_at,
    }
}

#[test]
fn real_v7_vault_migrates_atomically_to_v8() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.sqlite");
    let f = build_v7_vault(&path);

    let vault = Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY))
        .expect("v8 open migrates v7");
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION_V8);

    // Archive preserved; nothing reads or writes it afterwards.
    let archive = vault.archive_counts().unwrap();
    let expected_archive: BTreeMap<String, i64> = [
        ("v7_actors", 2),
        ("v7_posts", 9),
        ("v7_post_edges", 10),
        ("v7_edge_votes", 1),
        ("v7_edge_walks", 3),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    for (table, count) in &expected_archive {
        assert_eq!(archive.get(table), Some(count), "{table}");
    }
    let v7_post_nodes = archive["v7_post_nodes"];
    assert!(v7_post_nodes >= 3, "root 2 + child 1 + the DSH blocks");
    assert_eq!(
        vault.foreign_key_check().unwrap(),
        0,
        "foreign_key_check ran before COMMIT"
    );

    // The report records the lossless counts.
    let report: MigrationReport = vault.migration_report().unwrap().expect("migrated");
    assert_eq!(report.v7_posts, 9);
    assert_eq!(report.nodes, 9);
    assert_eq!(report.v7_actors, 2);
    assert_eq!(report.v7_post_edges, 10);
    assert_eq!(report.arrows, 9, "8 copied + 1 synthetic pruned tombstone");
    assert_eq!(
        report.omitted_duplicate_next, 2,
        "each prompt->response next duplicates its answers twin"
    );
    assert_eq!(report.pruned_tombstones, 1);
    assert_eq!(report.witnesses, 8);
    assert_eq!(report.live_projections, v7_post_nodes);
    assert_eq!(report.v7_post_nodes, v7_post_nodes);
    assert_eq!(report.non_hex_head_docs, 0);
    // The migration transaction itself filled `nodes_vec` with the deterministic local vectors
    // (the count is taken inside the transaction, before any search could backfill): one per
    // node with word content, none for the wordless posts.
    let wordful = vault
        .list_nodes()
        .unwrap()
        .iter()
        .filter(|node| {
            hash_embedding_384(&node.content)
                .iter()
                .any(|value| *value != 0.0)
        })
        .count() as i64;
    assert!(wordful > 0);
    assert_eq!(report.vectors, wordful);
    assert!(
        report.vectors < report.nodes,
        "the fixture keeps wordless posts unindexed"
    );

    // Nodes: one per post, kinds mapped, content flattened, visibility staged/vault_only,
    // canonical head identity, ui_state, and the legacy block metadata.
    let nodes = vault.list_nodes().unwrap();
    assert_eq!(nodes.len(), 9);
    let node = |id: &str| vault.node(id).unwrap().unwrap();
    assert_eq!(node(&f.prompt0).kind, NodeKind::TurnUser);
    assert_eq!(node(&f.response0).kind, NodeKind::TurnAssistant);
    assert_eq!(node(&f.prompt1).kind, NodeKind::TurnUser);
    assert_eq!(node(&f.root_post).kind, NodeKind::Block);
    assert_eq!(node(&f.root_post).content, "Hello root\n\nTitle");
    assert_eq!(node(&f.child_post).content, "child text");
    assert_eq!(
        node(&f.root_post).visibility,
        Visibility::Staged,
        "never auto-promoted to public"
    );
    assert_eq!(node(&f.vault_post).visibility, Visibility::VaultOnly);
    assert_eq!(
        node(&f.child_post).parent_id.as_deref(),
        Some(f.root_post.as_str())
    );
    let root_meta: serde_json::Value = serde_json::from_str(&node(&f.root_post).meta_json).unwrap();
    assert_eq!(
        root_meta["heads"],
        serde_json::json!(["a".repeat(64), "c".repeat(64)]),
        "sorted + deduped"
    );
    assert_eq!(
        root_meta["head_hash"],
        sha256_hex(&format!("{}\n{}\n", "a".repeat(64), "c".repeat(64)))
    );
    assert_eq!(root_meta["ui_state"], "canon");
    assert_eq!(root_meta["legacy"]["board"], "notes");
    assert_eq!(root_meta["legacy"]["blocks"].as_array().unwrap().len(), 2);
    assert_eq!(root_meta["legacy"]["tx_id"], 1);
    let child_meta: serde_json::Value =
        serde_json::from_str(&node(&f.child_post).meta_json).unwrap();
    assert_eq!(child_meta["ui_state"], "open");
    let pruned_meta: serde_json::Value =
        serde_json::from_str(&node(&f.pruned_post).meta_json).unwrap();
    assert_eq!(pruned_meta["ui_state"], "pruned");
    assert_eq!(pruned_meta["head_hash"], "", "no change, no heads");

    // Live projections: every v7 block, bucketed under its document.
    let projections = vault.list_live_projections().unwrap();
    assert_eq!(projections.len() as i64, v7_post_nodes);
    let root_blocks: Vec<_> = projections
        .iter()
        .filter(|p| p.doc_id == f.root_post)
        .collect();
    assert_eq!(root_blocks.len(), 2);
    assert!(root_blocks
        .iter()
        .any(|p| p.kind == v8::ProjectionKind::Heading));
    assert!(root_blocks
        .iter()
        .all(|p| p.head_hash == root_meta["head_hash"].as_str().unwrap()));

    // Arrows: the taxonomy map, reversal of next/starts between turns, dedupe, votes/weights.
    let arrow = |id: &str| {
        vault
            .arrow(id)
            .unwrap()
            .unwrap_or_else(|| panic!("arrow {id}"))
    };
    let tag = arrow(&f.tag_edge);
    assert_eq!(
        (tag.role, tag.arrow_type.clone()),
        (ArrowRole::Structural, ArrowType::MemberOf)
    );
    assert_eq!(
        (tag.source_id.as_str(), tag.target_id.as_str()),
        (f.child_post.as_str(), f.tag_post.as_str())
    );
    assert_eq!(tag.status, ArrowStatus::Canon);
    let support = arrow(&f.support_edge);
    assert_eq!(support.arrow_type, ArrowType::Supports);
    assert_eq!(support.role, ArrowRole::Associative);
    assert_eq!(support.votes, 1, "v7 lets only humans vote");
    assert!((support.weight - 1.11).abs() < 1e-9, "1 + 0.05*1 + 0.02*3");
    let support_meta: serde_json::Value = serde_json::from_str(&support.meta_json).unwrap();
    assert_eq!(support_meta["rationale"], "why e-support");
    assert_eq!(
        support_meta["quote"], "q",
        "v7 data_json is patched, not replaced"
    );
    assert_eq!(support_meta["legacy"]["walks"], 3);
    let proposed = arrow(&f.proposed_edge);
    assert_eq!(
        proposed.status,
        ArrowStatus::Proposed,
        "proposed stays proposed"
    );
    assert_eq!(proposed.arrow_type, ArrowType::Contradicts);
    assert_eq!(
        arrow(&f.echo_edge).arrow_type,
        ArrowType::Namespaced("legacy:echoes".into())
    );
    assert_eq!(arrow(&f.echo_edge).role, ArrowRole::Associative);
    assert_eq!(
        arrow(&f.mystery_edge).arrow_type,
        ArrowType::Namespaced("legacy:unmapped".into())
    );
    let answer0 = arrow(&f.answer0);
    assert_eq!(
        (answer0.role, answer0.arrow_type.clone()),
        (ArrowRole::Causal, ArrowType::RepliesTo)
    );
    assert_eq!(
        (answer0.source_id.as_str(), answer0.target_id.as_str()),
        (f.response0.as_str(), f.prompt0.as_str()),
        "answers keeps its direction"
    );
    assert!(
        vault.arrow(&f.next0).unwrap().is_none(),
        "reversed next that duplicates answers is omitted"
    );
    let next1 = arrow(&f.next1);
    assert_eq!(
        next1.arrow_type,
        ArrowType::RepliesTo,
        "next between turns becomes replies_to"
    );
    assert_eq!(
        (next1.source_id.as_str(), next1.target_id.as_str()),
        (f.prompt1.as_str(), f.response0.as_str()),
        "reversed to child -> parent"
    );

    // A pruned v7 post is a pruned, negative causal tombstone to its parent.
    let prune = arrow(&format!("legacy_prune:{}", f.pruned_post));
    assert_eq!(prune.status, ArrowStatus::Pruned);
    assert_eq!(prune.weight, -1.0);
    assert_eq!(prune.source_id, f.pruned_post);
    assert_eq!(prune.target_id, f.root_post);

    // Witnesses: one per canon/pruned arrow whose source is a node; proposed edges have none.
    let witnesses = vault.list_witnesses().unwrap();
    assert_eq!(witnesses.len(), 8);
    assert!(witnesses.iter().all(|w| w.session_day.len() == 10));
    assert!(witnesses
        .iter()
        .filter(|w| w.arrow_id == prune.id)
        .all(|w| !w.survived));
    assert!(!witnesses.iter().any(|w| w.arrow_id == f.proposed_edge));

    // Legacy actors are preserved with their v7 hash and the bot -> human operator link.
    let actors = vault.list_actors().unwrap();
    assert_eq!(actors.len(), 3, "two legacy + the new root");
    let human = vault.actor(&hex64(0x11)).unwrap().unwrap();
    assert_eq!(human.key_origin, KeyOrigin::LegacyHash);
    assert_eq!(human.author_role, AuthorRole::Human);
    assert_eq!(human.display_name.as_deref(), Some("Peter"));
    assert!(human.operator_key.is_none());
    assert_eq!(human.created_at, 1_000);
    let bot = vault.actor(&hex64(0x22)).unwrap().unwrap();
    assert_eq!(bot.key_origin, KeyOrigin::LegacyHash);
    assert_eq!(bot.author_role, AuthorRole::Bot);
    assert_eq!(bot.operator_key.as_deref(), Some(hex64(0x11).as_str()));
    let root = vault.root_actor().unwrap();
    assert_eq!(
        root.key_origin,
        KeyOrigin::RootSecp256k1,
        "legacy actors are not renamed to the root"
    );
    assert_ne!(root.pubkey, human.pubkey);

    // The migrated graph is writable under v8 rules.
    vault
        .insert_arrow(NewArrow {
            id: "a-new".into(),
            source_id: f.child_post.clone(),
            target_id: f.tag_post.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root.pubkey.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 9_000,
            valid_until: None,
            created_at: 9_000,
        })
        .unwrap();

    // ...and retrievable through the vector route without any manual embedding.
    let search = vault
        .search_field(SearchFieldRequest {
            query: "child".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: None,
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    let hit = search
        .items
        .iter()
        .find(|hit| hit.node.id == f.child_post)
        .expect("migrated child post is recalled");
    assert!(
        hit.routes.iter().any(|route| route.route == "vector"),
        "{:?}",
        hit.routes
    );
    vault.close().unwrap();

    // Encrypted restart: user_version 8 verifies, identity and report persist, wrong key fails.
    let reopened =
        Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes([0xfe; 32])).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), 8);
    assert_eq!(
        reopened.pragma_state().unwrap().journal_mode.to_lowercase(),
        "wal"
    );
    assert_eq!(
        reopened.root_actor().unwrap(),
        root,
        "injected entropy is ignored once a root exists"
    );
    assert_eq!(reopened.list_nodes().unwrap().len(), 9);
    assert_eq!(reopened.list_arrows().unwrap().len(), 10);
    assert!(reopened.migration_report().unwrap().is_some());
    assert_eq!(reopened.archive_counts().unwrap()["v7_posts"], 9);
    assert_eq!(reopened.foreign_key_check().unwrap(), 0);
    reopened.close().unwrap();
    assert!(matches!(
        Vault::open(&path, Key::from_bytes([0x99; 32])),
        Err(stet_vault::store::StoreError::WrongKey)
    ));
    // The v7 store, unchanged, fails closed on a v8 file instead of reading the archive.
    assert!(matches!(
        stet_vault::store::Vault::open(&path, key()),
        Err(stet_vault::store::StoreError::SchemaVersion {
            found: 8,
            expected: 7
        })
    ));
}

#[test]
fn derived_child_actors_are_deterministic_and_linked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("identity.sqlite");
    let vault = Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    let root = vault.root_actor().unwrap();
    assert!(vault.derivation_ledger().unwrap().is_empty());

    let agent = vault
        .ensure_derived_actor(AuthorRole::Bot, "agent-a")
        .unwrap();
    assert_eq!(agent.key_origin, KeyOrigin::DerivedChild);
    assert_eq!(agent.author_role, AuthorRole::Bot);
    assert_eq!(agent.operator_key.as_deref(), Some(root.pubkey.as_str()));
    assert_eq!(agent.display_name.as_deref(), Some("agent-a"));
    assert_eq!(
        vault
            .ensure_derived_actor(AuthorRole::Bot, "agent-a")
            .unwrap(),
        agent,
        "idempotent"
    );
    assert_eq!(
        vault
            .ensure_derived_actor(AuthorRole::Bot, "  agent-a ")
            .unwrap(),
        agent,
        "label is trimmed"
    );
    let sim = vault
        .ensure_derived_actor(AuthorRole::ProxySim, "agent-a")
        .unwrap();
    assert_ne!(sim.pubkey, agent.pubkey, "role is part of the derivation");
    let editor = vault
        .ensure_derived_actor(AuthorRole::HumanAcceptedAi, "editor")
        .unwrap();
    assert_eq!(editor.author_role, AuthorRole::HumanAcceptedAi);
    assert!(matches!(
        vault.ensure_derived_actor(AuthorRole::Human, "root2"),
        Err(stet_vault::store::StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        vault.ensure_derived_actor(AuthorRole::Bot, "   "),
        Err(stet_vault::store::StoreError::InvalidInput(_))
    ));

    let ledger = vault.derivation_ledger().unwrap();
    assert_eq!(ledger.len(), 3);
    assert_eq!(
        ledger.iter().map(|d| d.deriv_index).collect::<Vec<_>>(),
        vec![0, 0, 0]
    );
    assert_eq!(ledger[0].child_pubkey, agent.pubkey);
    assert_eq!(ledger[0].operator_key, root.pubkey);

    // The same formula, computed purely from the injected entropy, reproduces the child.
    let material = identity::derive_root(&RootEntropy::from_bytes(ENTROPY)).unwrap();
    assert_eq!(material.pubkey_hex, root.pubkey);
    assert_eq!(
        identity::derive_child_pubkey_hex(
            &material.seed,
            &root.pubkey,
            AuthorRole::Bot,
            "agent-a",
            0
        )
        .unwrap(),
        agent.pubkey
    );
    assert_eq!(
        vault
            .derived_actor_pubkey(AuthorRole::Bot, "agent-a", 0)
            .unwrap(),
        agent.pubkey
    );
    assert_ne!(
        vault
            .derived_actor_pubkey(AuthorRole::Bot, "agent-a", 1)
            .unwrap(),
        agent.pubkey
    );

    // A second child under the same (role, label) takes the next index, deterministically.
    let index1 = vault
        .derived_actor_pubkey(AuthorRole::Bot, "agent-a", 1)
        .unwrap();
    assert_eq!(
        ledger
            .iter()
            .filter(|d| d.label == "agent-a" && d.author_role == AuthorRole::Bot)
            .count(),
        1
    );
    vault.close().unwrap();

    // Reload: same root, same ledger, same idempotent answer, same pure derivation.
    let reopened =
        Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    assert_eq!(reopened.root_actor().unwrap(), root);
    assert_eq!(reopened.derivation_ledger().unwrap(), ledger);
    assert_eq!(
        reopened
            .ensure_derived_actor(AuthorRole::Bot, "agent-a")
            .unwrap(),
        agent
    );
    assert_eq!(
        reopened
            .derived_actor_pubkey(AuthorRole::Bot, "agent-a", 1)
            .unwrap(),
        index1
    );
    assert_eq!(reopened.list_actors().unwrap().len(), 4);
    assert_eq!(reopened.foreign_key_check().unwrap(), 0);
    reopened.close().unwrap();
}

#[test]
fn encrypted_restart_reload_keeps_nodes_and_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restart.sqlite");
    let vault = Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    let root = vault.root_actor().unwrap();
    let phrase = vault.export_recovery_phrase().unwrap();
    vault
        .insert_node(NewNode {
            id: "n1".into(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: Some((0, 5)),
            content: "persisted".into(),
            visibility: Visibility::Staged,
            publish_after: Some(10),
            heads: vec!["f".repeat(64)],
            meta_json: None,
            created_at: 5,
        })
        .unwrap();
    vault.close().unwrap();

    let reopened = Vault::open(&path, key()).unwrap();
    let node = reopened.node("n1").unwrap().unwrap();
    assert_eq!(node.content, "persisted");
    assert_eq!((node.span_start, node.span_end), (Some(0), Some(5)));
    assert_eq!(node.publish_after, Some(10));
    assert_eq!(
        node.meta_json,
        format!(
            r#"{{"head_hash":"{}","heads":["{}"]}}"#,
            sha256_hex(&format!("{}\n", "f".repeat(64))),
            "f".repeat(64)
        )
    );
    assert_eq!(reopened.export_recovery_phrase().unwrap(), phrase);
    assert_eq!(reopened.root_actor().unwrap(), root);
    reopened.close().unwrap();

    // The file is one encrypted artifact after a clean close, never a plaintext database.
    let bytes = std::fs::read(&path).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"), "not plaintext");
    assert!(
        bytes.windows(6).all(|w| w != b"CREATE"),
        "no plaintext schema"
    );
    assert_eq!(
        Vault::open(&path, Key::from_bytes([1; 32]))
            .err()
            .unwrap()
            .to_string(),
        "wrong vault key, or the database is not a SQLCipher database"
    );
}

#[test]
fn heads_identity_follows_the_proposal() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let c = identity::sha256_digest(format!("{a}\n{b}\n").as_bytes());
    let canonical = stet_vault::v8::model::canonical_heads(&[b.clone(), a.clone(), a.clone()]);
    assert_eq!(canonical.heads, vec![a.clone(), b.clone()]);
    assert_eq!(hex::encode(c), canonical.head_hash);
    assert_eq!(stet_vault::v8::model::canonical_heads(&[]).head_hash, "");
}

#[test]
fn new_v8_rows_are_signed_by_their_actor_and_tampering_is_detected() {
    let vault = Vault::open_in_memory_with_entropy(key(), RootEntropy::from_bytes(ENTROPY))
        .expect("open v8 memory vault");
    let root = vault.root_actor().unwrap();
    vault
        .insert_node(NewNode {
            id: "signed-root".into(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "signed text".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 100,
        })
        .unwrap();
    let node = vault.node("signed-root").unwrap().unwrap();
    assert!(
        node.author_sig.is_some(),
        "a new node must carry a signature"
    );
    assert!(v8::signing::verify_node_signature(&node));
    let mut tampered = node.clone();
    tampered.content = "tampered text".into();
    assert!(!v8::signing::verify_node_signature(&tampered));

    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "signing-test")
        .unwrap();
    vault
        .insert_node(NewNode {
            id: "signed-bot".into(),
            kind: NodeKind::Block,
            author_pubkey: bot.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "bot text".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 101,
        })
        .unwrap();
    assert!(v8::signing::verify_node_signature(
        &vault.node("signed-bot").unwrap().unwrap()
    ));
    vault
        .insert_arrow(NewArrow {
            id: "signed-arrow".into(),
            source_id: "signed-bot".into(),
            target_id: "signed-root".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("signed proposal".into()),
            meta_json: None,
            valid_from: 101,
            valid_until: None,
            created_at: 101,
        })
        .unwrap();
    let arrow = vault.arrow("signed-arrow").unwrap().unwrap();
    assert!(arrow.author_sig.is_some());
    assert!(v8::signing::verify_arrow_signature(&arrow));
    let mut tampered_arrow = arrow.clone();
    tampered_arrow.source_id = "signed-root".into();
    assert!(!v8::signing::verify_arrow_signature(&tampered_arrow));
}

// ---- schema parity: actor fields, projection fields, open-time upgrade --------------------

fn columns_of(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
        .unwrap();
    let names = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    names
}

fn insert_ghost_actor(
    conn: &rusqlite::Connection,
    pubkey: &str,
    origin: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "INSERT INTO actors(pubkey, author_role, key_origin, operator_key, display_name, created_at) \
         VALUES (?1, 'proxy_sim', ?2, NULL, 'ghost', 1)",
        rusqlite::params![pubkey, origin],
    )
}

#[test]
fn fresh_schema_carries_the_parity_columns_and_the_ghost_key_origin() {
    schema::register_sqlite_vec();
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    schema::create_v8(&mut conn).unwrap();

    let actors = columns_of(&conn, "actors");
    assert!(actors.contains(&"cohort_tags".to_string()));
    assert!(actors.contains(&"meta_json".to_string()));
    let projections = columns_of(&conn, "live_projections");
    assert!(projections.contains(&"automerge_doc".to_string()));
    assert!(projections.contains(&"visibility".to_string()));

    // Defaults and JSON shape checks hold for the new actor columns.
    insert_ghost_actor(&conn, &hex64(0xa1), "ephemeral_ghost").unwrap();
    let (cohort, meta): (String, String) = conn
        .query_row(
            "SELECT cohort_tags, meta_json FROM actors WHERE pubkey = ?1",
            [hex64(0xa1)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(cohort, "[]");
    assert_eq!(meta, "{}");
    assert!(insert_ghost_actor(&conn, &hex64(0xa2), "invented_origin").is_err());
    assert!(conn
        .execute(
            "INSERT INTO actors(pubkey, author_role, key_origin, display_name, cohort_tags, created_at) \
             VALUES (?1, 'bot', 'ephemeral_ghost', 'bad', '{}', 1)",
            [hex64(0xa3)]
        )
        .is_err(), "cohort_tags must be a JSON array");
    assert!(conn
        .execute(
            "INSERT INTO actors(pubkey, author_role, key_origin, display_name, meta_json, created_at) \
             VALUES (?1, 'bot', 'ephemeral_ghost', 'bad', '[]', 1)",
            [hex64(0xa4)]
        )
        .is_err(), "actor meta_json must be a JSON object");

    // The typed vocabulary agrees with the DDL, and the gate requires the new shape.
    assert_eq!(
        KeyOrigin::parse("ephemeral_ghost"),
        Some(KeyOrigin::EphemeralGhost)
    );
    assert_eq!(KeyOrigin::EphemeralGhost.as_str(), "ephemeral_ghost");
    assert_eq!(
        serde_json::to_string(&KeyOrigin::EphemeralGhost).unwrap(),
        "\"ephemeral_ghost\""
    );
    schema::verify_schema(&conn).unwrap();
}

/// Open the encrypted file through a plain rusqlite connection (same bundled SQLCipher build)
/// so the test can rewind it to the pre-parity v8 shape.
fn raw_open(path: &std::path::Path) -> rusqlite::Connection {
    schema::register_sqlite_vec();
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(KEY)))
        .unwrap();
    let objects: i64 = conn
        .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
        .unwrap();
    assert!(objects > 0, "the key unlocked the file");
    conn
}

#[test]
fn older_v8_files_gain_the_parity_shape_on_open_without_losing_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.sqlite");
    let root = {
        let vault =
            Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let mut node = new_node("alpha doc", &root);
        node.id = "doc".into();
        vault.insert_node(node).unwrap();
        vault
            .upsert_live_projection(NewLiveProjection {
                doc_id: "doc".into(),
                block_id: "b1".into(),
                kind: stet_vault::v8::ProjectionKind::Paragraph,
                content: "block one".into(),
                head_hash: sha256_hex("one"),
                updated_at: 5,
            })
            .unwrap();
        vault.close().unwrap();
        root
    };

    // Rewind to the pre-parity v8 shape: no cohort_tags/meta_json, no projection
    // automerge_doc/visibility, and a key_origin CHECK without ephemeral_ghost.
    {
        let conn = raw_open(&path);
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        conn.execute_batch(
            "CREATE TABLE actors_old (
               pubkey        TEXT PRIMARY KEY CHECK (length(pubkey) = 64 AND pubkey NOT GLOB '*[^0-9a-f]*'),
               author_role   TEXT NOT NULL CHECK (author_role IN ('human','human_accepted_ai','bot','proxy_sim')),
               key_origin    TEXT NOT NULL CHECK (key_origin IN ('root_secp256k1','derived_child','legacy_hash')),
               operator_key  TEXT REFERENCES actors(pubkey) ON DELETE RESTRICT,
               display_name  TEXT,
               created_at    INTEGER NOT NULL CHECK (created_at >= 0),
               CHECK (key_origin <> 'root_secp256k1' OR (author_role = 'human' AND operator_key IS NULL)),
               CHECK (key_origin <> 'derived_child' OR operator_key IS NOT NULL)
             ) STRICT;
             INSERT INTO actors_old(pubkey, author_role, key_origin, operator_key, display_name, created_at)
               SELECT pubkey, author_role, key_origin, operator_key, display_name, created_at FROM actors;
             DROP TABLE actors;
             ALTER TABLE actors_old RENAME TO actors;
             CREATE INDEX idx_actors_operator ON actors(operator_key, author_role);
             ALTER TABLE live_projections DROP COLUMN automerge_doc;
             ALTER TABLE live_projections DROP COLUMN visibility;
             COMMIT;",
        )
        .unwrap();
        assert!(!columns_of(&conn, "actors").contains(&"cohort_tags".to_string()));
        assert!(insert_ghost_actor(&conn, &hex64(0xb1), "ephemeral_ghost").is_err());
        // The gate must refuse the stale shape on its own...
        assert!(schema::verify_schema(&conn).is_err());
        conn.close().unwrap();
    }

    // ...and `Vault::open` upgrades it in place before verifying.
    let vault = Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY))
        .expect("older v8 file upgrades on open");
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION_V8);
    assert_eq!(
        vault.root_actor().unwrap().pubkey,
        root,
        "root identity survives the rebuild"
    );
    assert_eq!(vault.list_actors().unwrap().len(), 1);
    assert_eq!(vault.list_nodes().unwrap()[0].content, "alpha doc");
    let projections = vault.list_live_projections().unwrap();
    assert_eq!(projections.len(), 1);
    assert_eq!(projections[0].content, "block one");
    assert!(vault.pragma_state().unwrap().foreign_keys);
    assert_eq!(vault.foreign_key_check().unwrap(), 0);
    // Block-row writes keep working on the widened table.
    vault
        .upsert_live_projection(projection_new(&projections[0]))
        .unwrap();
    vault.close().unwrap();

    {
        let conn = raw_open(&path);
        for column in ["cohort_tags", "meta_json"] {
            assert!(columns_of(&conn, "actors").contains(&column.to_string()));
        }
        for column in ["automerge_doc", "visibility"] {
            assert!(columns_of(&conn, "live_projections").contains(&column.to_string()));
        }
        insert_ghost_actor(&conn, &hex64(0xb2), "ephemeral_ghost")
            .expect("the rebuilt CHECK admits ephemeral_ghost");
        assert!(insert_ghost_actor(&conn, &hex64(0xb3), "invented_origin").is_err());
        schema::verify_schema(&conn).unwrap();
        // Re-running the upgrade hook is a no-op.
        schema::ensure_signature_columns(&conn).unwrap();
        schema::verify_schema(&conn).unwrap();
        conn.close().unwrap();
    }

    // The typed reader parses the new origin back.
    let vault = Vault::open_with_entropy(&path, key(), RootEntropy::from_bytes(ENTROPY)).unwrap();
    let ghost = vault.actor(&hex64(0xb2)).unwrap().expect("ghost actor");
    assert_eq!(ghost.key_origin, KeyOrigin::EphemeralGhost);
    assert_eq!(ghost.author_role, AuthorRole::ProxySim);
    vault.close().unwrap();
}
