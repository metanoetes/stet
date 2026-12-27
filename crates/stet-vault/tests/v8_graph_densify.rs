//! End-to-end integration tests for the $0-LLM Graph Densification Engine (`v8::densify`):
//! - Pass 1: Host wrapper detection & optional soft-pruning (immutable `nodes`, vector purge)
//! - Pass 2: Historical `causal.replies_to` backfill respecting `(Visibility, off_the_record)`
//!   partitions, pruned tombstones, DSH `$.dsh.session_id`, and idempotency
//! - Pass 3: Local semantic `#meme` auto-linking with noise/stopword/filename/insulator filters
//!   and fail-closed `vault_only` isolation
//! - Pass 4: Topic-episode segmentation (cosine drop / 30m gap), cross-scope Mutual-kNN bridging
//!   (same-session rejection, asymmetric non-mutual rejection, degree cap, `±120s` duplicate
//!   rejection, chronological orientation), `dry_run` zero-write parity, and re-run idempotency.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::densify::{
    DensifyGraphRequest, DEFAULT_KNN_SIM_THRESHOLD, DEFAULT_MEME_SIM_THRESHOLD,
    PRED_SEMANTIC_BRIDGE,
};
use stet_vault::v8::embedding::EMBEDDING_DIM;
use stet_vault::v8::signing::verify_arrow_signature;
use stet_vault::v8::{
    ArrowRole, ArrowStatus, ArrowType, AuthorRole, FlagMarkKind, FlagPolarity, FlagSource,
    NewArrow, NewNode, NodeKind, RootEntropy, SetMemomeFlagRequest, SetOffTheRecordRequest, Vault,
    Visibility,
};

const KEY: [u8; 32] = [0x74; 32];
const ENTROPY: [u8; 32] = [0x3b; 32];
const TEST_EMBED_MODEL: &str = "test-embed-384";

fn open_mem() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn unit_axis(axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; EMBEDDING_DIM];
    v[axis] = 1.0;
    v
}

fn unit_mix(a_axis: usize, a_w: f32, b_axis: usize, b_w: f32) -> Vec<f32> {
    let mut v = vec![0.0_f32; EMBEDDING_DIM];
    v[a_axis] = a_w;
    v[b_axis] = b_w;
    let norm = (f64::from(a_w) * f64::from(a_w) + f64::from(b_w) * f64::from(b_w)).sqrt();
    v[a_axis] = (f64::from(a_w) / norm) as f32;
    v[b_axis] = (f64::from(b_w) / norm) as f32;
    v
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

#[test]
fn backfill_replies_to_respects_visibility_otr_partitions_tombstones_and_idempotency() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_800_000_000i64;

    // Mixed-visibility & OTR turns inside one session `"s-hist"`.
    add_node(
        &vault,
        "pub-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First public prompt in the historical session.",
        Visibility::Public,
        Some(json!({"session_id": "s-hist", "turn_index": 1})),
        base + 1_000,
    );
    add_node(
        &vault,
        "vo-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First private vault_only turn in the same session.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "s-hist", "turn_index": 2})),
        base + 1_500,
    );
    add_node(
        &vault,
        "vo-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second private vault_only turn in the same session.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "s-hist", "turn_index": 3})),
        base + 1_700,
    );
    add_node(
        &vault,
        "st-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First staged turn in the same session.",
        Visibility::Staged,
        Some(json!({"session_id": "s-hist", "turn_index": 4})),
        base + 2_000,
    );
    add_node(
        &vault,
        "otr-1",
        NodeKind::TurnUser,
        &root,
        None,
        "Off-the-record turn that must remain isolated.",
        Visibility::Staged,
        Some(json!({"session_id": "s-hist", "turn_index": 5})),
        base + 2_200,
    );
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: "otr-1".into(),
            enabled: true,
        })
        .unwrap();
    add_node(
        &vault,
        "otr-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second off-the-record turn in the same session that must never link to otr-1.",
        Visibility::Staged,
        Some(json!({"session_id": "s-hist", "turn_index": 6})),
        base + 2_300,
    );
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: "otr-2".into(),
            enabled: true,
        })
        .unwrap();
    add_node(
        &vault,
        "st-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second staged turn that should link back to st-1.",
        Visibility::Staged,
        Some(json!({"session_id": "s-hist", "turn_index": 7})),
        base + 2_500,
    );
    add_node(
        &vault,
        "pub-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second public turn that should link back to pub-1 across private gaps.",
        Visibility::Public,
        Some(json!({"session_id": "s-hist", "turn_index": 8})),
        base + 3_000,
    );

    // Session with a pruned `causal.replies_to` tombstone on `"tb-2"`.
    add_node(
        &vault,
        "tb-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First turn before a pruned branch turn.",
        Visibility::Staged,
        Some(json!({"session_id": "s-tomb", "turn_index": 1})),
        base + 4_000,
    );
    add_node(
        &vault,
        "tb-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Pruned branch turn whose replies_to tombstone must be respected.",
        Visibility::Staged,
        Some(json!({"session_id": "s-tomb", "turn_index": 2})),
        base + 5_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "a-pruned-tombstone".into(),
            source_id: "tb-2".into(),
            target_id: "tb-1".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::RepliesTo,
            author_pubkey: root.clone(),
            status: ArrowStatus::Pruned,
            rationale: Some("human pruned branch".into()),
            meta_json: None,
            valid_from: base + 5_000,
            valid_until: None,
            created_at: base + 5_000,
        })
        .unwrap();
    add_node(
        &vault,
        "tb-3",
        NodeKind::TurnUser,
        &root,
        None,
        "Third turn continuing cleanly from tb-1.",
        Visibility::Staged,
        Some(json!({"session_id": "s-tomb", "turn_index": 3})),
        base + 6_000,
    );

    // DSH nested `$.dsh.session_id` session.
    add_node(
        &vault,
        "dsh-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First DSH harness turn using nested dsh.session_id.",
        Visibility::Staged,
        Some(json!({"dsh": {"session_id": "s-dsh", "turn": 1}})),
        base + 7_000,
    );
    add_node(
        &vault,
        "dsh-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second DSH harness turn using nested dsh.session_id.",
        Visibility::Staged,
        Some(json!({"dsh": {"session_id": "s-dsh", "turn": 2}})),
        base + 8_000,
    );

    let arrows_before = vault.list_arrows().unwrap().len();

    // Dry run must plan all 5 edges with zero DB writes.
    let dry = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: true,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.replies_to_created, 5);
    assert_eq!(
        vault.list_arrows().unwrap().len(),
        arrows_before,
        "dry_run must perform zero arrow writes"
    );

    // Live run creates exact partitioned, signed canon `causal.replies_to` arrows.
    let live = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: true,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert!(!live.dry_run);
    assert_eq!(live.replies_to_created, 5);

    let active_replies: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| {
            a.role == ArrowRole::Causal
                && a.arrow_type == ArrowType::RepliesTo
                && a.status == ArrowStatus::Canon
        })
        .collect();
    assert_eq!(active_replies.len(), 5);
    for a in &active_replies {
        assert_eq!(a.author_pubkey, root);
        assert!(
            verify_arrow_signature(a),
            "backfilled replies_to arrow must carry a valid root BIP-340 signature"
        );
    }
    let pairs: BTreeSet<(String, String)> = active_replies
        .iter()
        .map(|a| (a.source_id.clone(), a.target_id.clone()))
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("pub-2", "pub-1"),
        ("vo-2", "vo-1"),
        ("st-2", "st-1"),
        ("tb-3", "tb-1"),
        ("dsh-2", "dsh-1"),
    ]
    .into_iter()
    .map(|(s, t)| (s.to_owned(), t.to_owned()))
    .collect();
    assert_eq!(pairs, expected);

    // Visibility isolation: `Public` stayed `Public`, `Staged` stayed `Staged`, `otr-1` unlinked.
    assert_eq!(
        vault.effective_visibility("pub-1").unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility("pub-2").unwrap(),
        Some(Visibility::Public)
    );
    assert_eq!(
        vault.effective_visibility("st-1").unwrap(),
        Some(Visibility::Staged)
    );
    assert_eq!(
        vault.effective_visibility("st-2").unwrap(),
        Some(Visibility::Staged)
    );
    assert!(
        !pairs.contains(&("otr-2".to_owned(), "otr-1".to_owned())),
        "consecutive off_the_record turns must never receive a backfilled replies_to arrow"
    );
    assert!(
        active_replies.iter().all(|a| {
            a.source_id != "otr-1"
                && a.target_id != "otr-1"
                && a.source_id != "otr-2"
                && a.target_id != "otr-2"
                && a.source_id != "tb-2"
        }),
        "off_the_record and pruned-tombstone turns must never receive backfilled replies_to edges"
    );

    // Re-running is strictly idempotent.
    let rerun = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: true,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rerun.replies_to_created, 0);
}

#[test]
fn wrapper_detection_and_soft_prune_purges_vectors_and_keeps_immutable_node() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("vault.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .expect("open file-backed v8 vault");
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_810_000_000i64;
    let e0 = unit_axis(0);

    add_node(
        &vault,
        "m-target",
        NodeKind::Meme,
        &root,
        None,
        "epistemic autonomy",
        Visibility::Public,
        None,
        base,
    );
    vault
        .upsert_semantic_embedding("m-target", &e0, TEST_EMBED_MODEL)
        .unwrap();

    let wrappers = [
        (
            "wrap-sys",
            "<SYSTEM_MESSAGE>\n[Message] Orchestrator instructions about epistemic autonomy and graph structure.",
        ),
        (
            "wrap-oob",
            "[OUT-OF-BAND USER MESSAGE] Synthetic host notification injected into transcript about epistemic autonomy.",
        ),
        (
            "wrap-env",
            "<environment_context>\nWorking directory /Users/example/stet discussing epistemic autonomy.\n</environment_context>",
        ),
    ];
    for (idx, (id, body)) in wrappers.iter().enumerate() {
        add_node(
            &vault,
            id,
            NodeKind::TurnUser,
            &root,
            None,
            body,
            Visibility::Staged,
            Some(json!({"session_id": "s-wrap"})),
            base + 1_000 * (idx as i64 + 1),
        );
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    // A `vault_only` wrapper must remain completely invisible to wrapper detection/pruning.
    add_node(
        &vault,
        "wrap-private",
        NodeKind::TurnUser,
        &root,
        None,
        "<system-reminder> Private vault_only wrapper that must never be counted or modified.",
        Visibility::VaultOnly,
        Some(json!({"session_id": "s-wrap-priv"})),
        base + 5_000,
    );

    // One clean substantive human prompt sharing the exact same vector `e0`.
    add_node(
        &vault,
        "clean-turn",
        NodeKind::TurnUser,
        &root,
        None,
        "Genuine human reflection on epistemic autonomy and long-horizon memory graphs.",
        Visibility::Staged,
        Some(json!({"session_id": "s-wrap"})),
        base + 6_000,
    );
    vault
        .upsert_semantic_embedding("clean-turn", &e0, TEST_EMBED_MODEL)
        .unwrap();

    // 1. Detection with `prune_wrappers: false` still excludes wrappers from semantic linking.
    let no_prune = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(no_prune.wrappers_found, 3);
    assert_eq!(no_prune.wrappers_pruned, 0);
    assert_eq!(no_prune.semantic_meme_arrows, 1);

    let tagged_sources: Vec<String> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith)
        .map(|a| a.source_id)
        .collect();
    assert_eq!(tagged_sources, vec!["clean-turn".to_owned()]);

    // 2. `prune_wrappers: true` with `dry_run: true` counts wrappers without mutating `local_meta_json`.
    let dry_prune = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: true,
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(dry_prune.wrappers_found, 3);
    assert_eq!(dry_prune.wrappers_pruned, 0);
    for (id, _) in &wrappers {
        let lm: Value =
            serde_json::from_str(&vault.node(id).unwrap().unwrap().local_meta_json).unwrap();
        assert_ne!(lm.get("ui_state").and_then(Value::as_str), Some("pruned"));
    }

    // 3. Live `prune_wrappers: true` soft-prunes readable wrappers and leaves `nodes` immutable.
    let live_prune = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: true,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(live_prune.wrappers_found, 3);
    assert_eq!(live_prune.wrappers_pruned, 3);

    for (id, _) in &wrappers {
        let node = vault
            .node(id)
            .unwrap()
            .expect("immutable nodes row must never be deleted");
        let lm: Value = serde_json::from_str(&node.local_meta_json).unwrap();
        assert_eq!(lm.get("ui_state").and_then(Value::as_str), Some("pruned"));
    }
    let priv_lm: Value =
        serde_json::from_str(&vault.node("wrap-private").unwrap().unwrap().local_meta_json)
            .unwrap();
    assert_ne!(
        priv_lm.get("ui_state").and_then(Value::as_str),
        Some("pruned"),
        "vault_only wrapper must never be touched"
    );

    // 4. Re-run sees 0 readable wrappers remaining.
    let rerun = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: true,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rerun.wrappers_found, 0);
    assert_eq!(rerun.wrappers_pruned, 0);

    vault.close().unwrap();

    // 5. Directly verify vector tables & `v8_embedding_meta` were purged while `nodes` stayed intact.
    stet_vault::v8::schema::register_sqlite_vec();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(KEY)))
        .unwrap();
    for (id, _) in &wrappers {
        let node_cnt: i64 = conn
            .query_row("SELECT count(*) FROM nodes WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        let lex_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM nodes_vec WHERE node_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let sem_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM nodes_semantic_vec WHERE node_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        let meta_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM v8_embedding_meta WHERE node_id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(node_cnt, 1, "immutable node row {id} must stay in nodes");
        assert_eq!(lex_cnt, 0, "nodes_vec row for {id} must be purged");
        assert_eq!(sem_cnt, 0, "nodes_semantic_vec row for {id} must be purged");
        assert_eq!(meta_cnt, 0, "v8_embedding_meta row for {id} must be purged");
    }
}

#[test]
fn semantic_meme_autolinking_filters_noise_excluded_memes_insulators_and_vault_only() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_820_000_000i64;
    let e0 = unit_axis(0);

    // 3 clean readable memes + 5 excluded memes, all sharing vector `e0`.
    let memes = [
        ("m-clean-a", "epistemic humility"),
        ("m-clean-b", "dialectical synthesis"),
        ("m-clean-c", "hermeneutic circle"),
        ("m-stop", "summary"),
        ("m-date-file", "2026-07-01-architecture-notes"),
        ("m-md-file", "roadmap.md"),
        ("m-slash-file", "notes/epistemology"),
        ("m-insulated", "epistemic superhub"),
    ];
    for (idx, (id, label)) in memes.iter().enumerate() {
        add_node(
            &vault,
            id,
            NodeKind::Meme,
            &root,
            None,
            label,
            Visibility::Public,
            None,
            base + idx as i64,
        );
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    // Mark `"m-insulated"` with an active CTCF `insulator` flag.
    vault
        .set_memome_flag(SetMemomeFlagRequest {
            target_id: "m-insulated".into(),
            species: Some("*".into()),
            mark_kind: Some(FlagMarkKind::Insulator),
            polarity: FlagPolarity::Inhibit,
            strength: Some(3.0),
            reason: Some("prevent generic hub attraction".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();

    // Two eligible content nodes (1 `TurnUser`, 1 `Block`).
    add_node(
        &vault,
        "good-turn",
        NodeKind::TurnUser,
        &root,
        None,
        "How does epistemic humility reshape long-term dialectical synthesis across essays?",
        Visibility::Staged,
        Some(json!({"session_id": "s-sem"})),
        base + 1_000,
    );
    add_node(
        &vault,
        "good-block",
        NodeKind::Block,
        &root,
        None,
        "Sustained dialectical synthesis requires holding competing intuitions without premature collapse.",
        Visibility::Public,
        None,
        base + 2_000,
    );

    // Noise nodes that must all be skipped even with identical semantic vector `e0`.
    add_node(
        &vault,
        "noise-micro",
        NodeKind::TurnUser,
        &root,
        None,
        "proceed",
        Visibility::Staged,
        Some(json!({"session_id": "s-sem"})),
        base + 2_100,
    );
    add_node(
        &vault,
        "noise-short",
        NodeKind::Block,
        &root,
        None,
        "Too brief to link semantically.",
        Visibility::Public,
        None,
        base + 2_200,
    );
    add_node(
        &vault,
        "noise-heading",
        NodeKind::Block,
        &root,
        None,
        "# Single-line markdown heading longer than forty characters",
        Visibility::Public,
        None,
        base + 2_300,
    );
    add_node(
        &vault,
        "noise-stub",
        NodeKind::Block,
        &root,
        None,
        "See also: [[Epistemic Humility]] and [[Dialectical Synthesis]]",
        Visibility::Public,
        None,
        base + 2_400,
    );
    add_node(
        &vault,
        "noise-fence",
        NodeKind::Block,
        &root,
        None,
        "```rust\nfn main() { println!(\"fenced code block over forty characters\"); }\n```",
        Visibility::Public,
        None,
        base + 2_500,
    );
    add_node(
        &vault,
        "noise-code-log",
        NodeKind::TurnUser,
        &root,
        None,
        "Please fix this compile failure:\nerror[E0308]: mismatched types;\nlet x: usize = foo::bar();\n    return Err(err);",
        Visibility::Staged,
        Some(json!({"session_id": "s-sem"})),
        base + 2_600,
    );
    add_node(
        &vault,
        "noise-crawler",
        NodeKind::Block,
        &root,
        None,
        "Automated crawler observation about epistemic humility and conceptual overlap.",
        Visibility::Staged,
        Some(json!({"stet_role": "crawler_finding", "crawler_species": "pioneer"})),
        base + 2_700,
    );

    // Embed every readable content node with `e0`.
    for id in [
        "good-turn",
        "good-block",
        "noise-micro",
        "noise-short",
        "noise-heading",
        "noise-stub",
        "noise-fence",
        "noise-code-log",
        "noise-crawler",
    ] {
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    // Fail-closed `vault_only` node (own) and inherited `vault_only` child block.
    add_node(
        &vault,
        "priv-root",
        NodeKind::Block,
        &root,
        None,
        "Private vault_only meditation on epistemic humility that must never be linked.",
        Visibility::VaultOnly,
        None,
        base + 3_000,
    );
    assert!(
        matches!(
            vault.upsert_semantic_embedding("priv-root", &e0, TEST_EMBED_MODEL),
            Err(StoreError::VaultOnly(_))
        ),
        "upsert_semantic_embedding itself fails closed on vault_only"
    );
    add_node(
        &vault,
        "priv-child",
        NodeKind::Block,
        &root,
        Some("priv-root"),
        "Child block inheriting vault_only visibility from priv-root must never be linked.",
        Visibility::Public,
        None,
        base + 3_100,
    );
    assert_eq!(
        vault.effective_visibility("priv-child").unwrap(),
        Some(Visibility::VaultOnly)
    );

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(
        out.active_embedding_space.as_deref(),
        Some(TEST_EMBED_MODEL)
    );
    assert_eq!(out.scanned_nodes, 9);
    assert_eq!(out.eligible_nodes, 2);
    assert_eq!(out.skipped_noise_nodes, 7);
    assert_eq!(out.semantic_meme_arrows, 4);
    assert_eq!(
        out.newly_connected_nodes, 4,
        "good-turn, good-block, m-clean-a, and m-clean-b all moved from 0 to >=1 assoc arrows"
    );

    let tagged: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith)
        .collect();
    assert_eq!(tagged.len(), 4);
    for a in &tagged {
        assert_eq!(a.role, ArrowRole::Associative);
        assert_eq!(a.status, ArrowStatus::Proposed);
        assert!(verify_arrow_signature(a));
        let meta: Value = serde_json::from_str(&a.meta_json).unwrap();
        let rationale = meta.get("rationale").and_then(Value::as_str).unwrap_or("");
        assert!(
            rationale.starts_with("L2.5 semantic meme match (cos="),
            "unexpected rationale: {rationale}"
        );
    }

    let pairs: BTreeSet<(String, String)> = tagged
        .iter()
        .map(|a| (a.source_id.clone(), a.target_id.clone()))
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("good-turn", "m-clean-a"),
        ("good-turn", "m-clean-b"),
        ("good-block", "m-clean-a"),
        ("good-block", "m-clean-b"),
    ]
    .into_iter()
    .map(|(s, t)| (s.to_owned(), t.to_owned()))
    .collect();
    assert_eq!(
        pairs, expected,
        "must deterministically tie-break by meme_id ASC and skip noise/excluded/insulated/vault_only"
    );

    // Re-running MUST be idempotent (must NOT spill over to `m-clean-c`).
    let rerun = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            max_memes_per_node: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rerun.semantic_meme_arrows, 0);
    assert_eq!(rerun.newly_connected_nodes, 0);
}

#[test]
fn topic_episodes_and_mutual_knn_cross_scope_bridging_and_guards() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_830_000_000i64;

    let e0 = unit_axis(0);
    let e0_near = unit_mix(0, 0.95, 1, 0.31); // dot(e0, e0_near) ~ 0.95 >= 0.42
    let e2 = unit_axis(2);
    let e5 = unit_axis(5);
    let e6 = unit_axis(6);
    let e6_outsider = unit_mix(6, 0.85, 7, 0.5268); // dot(e6, e6_outsider) ~ 0.85 >= 0.78

    // --- Session `"sess-a"`: tests episode splitting (cosine drop + >30 min gap) and same-session guard ---
    // Episode 1: `ep1-t1` (shorter) + `ep1-t2` (longer -> chosen as anchor!).
    add_node(
        &vault,
        "ep1-t1",
        NodeKind::TurnUser,
        &root,
        None,
        "Initial question about local cryptographic identity and key derivation in SQLCipher vaults.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-a"})),
        base + 1_000_000,
    );
    vault
        .upsert_semantic_embedding("ep1-t1", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "ep1-t2",
        NodeKind::TurnUser,
        &root,
        None,
        "Detailed follow-up elaborating on BIP-340 Schnorr signing, deterministic child actor derivation, and immutable JCS canonicalization across offline vaults.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-a"})),
        base + 1_060_000,
    );
    vault
        .upsert_semantic_embedding("ep1-t2", &e0_near, TEST_EMBED_MODEL)
        .unwrap();

    // Episode 2: orthogonal vector `e2` (`dot = 0.0 < 0.42`) -> cosine-drop split!
    add_node(
        &vault,
        "ep2-t1",
        NodeKind::TurnUser,
        &root,
        None,
        "Switching topics completely to classical Chinese poetics and parallel couplet prosody in Tang verse.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-a"})),
        base + 1_120_000,
    );
    vault
        .upsert_semantic_embedding("ep2-t1", &e2, TEST_EMBED_MODEL)
        .unwrap();

    // Episode 3: same vector `e2`, but `> 30 min` (`1_800_000 ms`) later -> time-gap split!
    // Must NOT bridge to `ep2-t1` because both share `scope = "sess:sess-a"`.
    add_node(
        &vault,
        "ep3-t1",
        NodeKind::TurnUser,
        &root,
        None,
        "Returning forty minutes later in the same session to refine the Tang regulated-verse tonal pattern.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-a"})),
        base + 3_600_000,
    );
    vault
        .upsert_semantic_embedding("ep3-t1", &e2, TEST_EMBED_MODEL)
        .unwrap();

    // --- Cross-session & cross-doc anchors aligned with `e0` ---
    add_node(
        &vault,
        "sess-b-turn",
        NodeKind::TurnUser,
        &root,
        None,
        "Another session revisiting cryptographic identity, BIP-340 delegation, and canonical JCS hashing.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-b"})),
        base + 4_000_000,
    );
    vault
        .upsert_semantic_embedding("sess-b-turn", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "doc-x-root",
        NodeKind::Block,
        &root,
        None,
        "# Cryptography Spec",
        Visibility::Public,
        None,
        base + 4_900_000,
    );
    add_node(
        &vault,
        "doc-x-blk",
        NodeKind::Block,
        &root,
        Some("doc-x-root"),
        "Every immutable node and arrow carries a BIP-340 Schnorr signature over its RFC 8785 canonical JSON digest.",
        Visibility::Public,
        None,
        base + 5_000_000,
    );
    vault
        .upsert_semantic_embedding("doc-x-blk", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "doc-y-root",
        NodeKind::Block,
        &root,
        None,
        "# Vault Architecture",
        Visibility::Public,
        None,
        base + 5_900_000,
    );
    add_node(
        &vault,
        "doc-y-blk",
        NodeKind::Block,
        &root,
        Some("doc-y-root"),
        "Offline-first SQLCipher vaults derive child actor keys deterministically from root BIP-39 entropy without leaking secrets.",
        Visibility::Public,
        None,
        base + 6_000_000,
    );
    vault
        .upsert_semantic_embedding("doc-y-blk", &e0, TEST_EMBED_MODEL)
        .unwrap();

    // --- `±120s` identical broadcast duplicate across two distinct sessions ---
    let dup_text = "Broadcast prompt copied simultaneously across two forked agent sessions within thirty seconds.";
    add_node(
        &vault,
        "dup-1",
        NodeKind::TurnUser,
        &root,
        None,
        dup_text,
        Visibility::Staged,
        Some(json!({"session_id": "sess-dup-1"})),
        base + 7_000_000,
    );
    vault
        .upsert_semantic_embedding("dup-1", &e5, TEST_EMBED_MODEL)
        .unwrap();
    add_node(
        &vault,
        "dup-2",
        NodeKind::TurnUser,
        &root,
        None,
        "  BROADCAST prompt copied simultaneously across two forked agent sessions within thirty seconds.  ",
        Visibility::Staged,
        Some(json!({"session_id": "sess-dup-2"})),
        base + 7_030_000,
    );
    vault
        .upsert_semantic_embedding("dup-2", &e5, TEST_EMBED_MODEL)
        .unwrap();

    // --- Asymmetric non-mutual kNN test: 11-node tight clique (`cos = 1.0`) + 1 outsider (`cos = 0.85`) ---
    for i in 0..11 {
        let id = format!("clique-{i:02}");
        let sid = format!("sess-clique-{i:02}");
        add_node(
            &vault,
            &id,
            NodeKind::TurnUser,
            &root,
            None,
            &format!(
                "Clique episode number {i} discussing spectral graph partitioning and Cheeger conductance bounds."
            ),
            Visibility::Staged,
            Some(json!({"session_id": sid})),
            base + 8_000_000 + (i as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &e6, TEST_EMBED_MODEL)
            .unwrap();
    }
    add_node(
        &vault,
        "outsider",
        NodeKind::TurnUser,
        &root,
        None,
        "Peripheral note touching spectral conductance tangentially without belonging to the core clique.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-outsider"})),
        base + 9_000_000,
    );
    vault
        .upsert_semantic_embedding("outsider", &e6_outsider, TEST_EMBED_MODEL)
        .unwrap();

    let req_dry = DensifyGraphRequest {
        backfill_replies_to: false,
        wire_semantic_memes: false,
        wire_mutual_knn: true,
        prune_wrappers: false,
        dry_run: true,
        knn_sim_threshold: Some(DEFAULT_KNN_SIM_THRESHOLD),
        max_knn_per_anchor: Some(1),
        ..Default::default()
    };

    // 1. Dry run plans exact counts with zero writes.
    let dry = vault.densify_graph(req_dry.clone()).unwrap();
    assert!(dry.dry_run);
    assert_eq!(
        dry.active_embedding_space.as_deref(),
        Some(TEST_EMBED_MODEL)
    );
    // Episodes: 3 in sess-a + 1 in sess-b + 2 in sess-dup-* + 11 in clique + 1 outsider = 18.
    assert_eq!(dry.episodes_built, 18);
    assert!(dry.mutual_knn_arrows > 0);
    assert_eq!(
        vault.list_arrows().unwrap().len(),
        0,
        "dry_run must make zero writes"
    );

    // 2. Live run matches dry-run counts verbatim.
    let mut req_live = req_dry;
    req_live.dry_run = false;
    let live = vault.densify_graph(req_live.clone()).unwrap();
    assert!(!live.dry_run);
    assert_eq!(live.episodes_built, dry.episodes_built);
    assert_eq!(live.mutual_knn_arrows, dry.mutual_knn_arrows);
    assert_eq!(live.newly_connected_nodes, dry.newly_connected_nodes);

    let bridges: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| {
            a.role == ArrowRole::Associative
                && a.arrow_type == ArrowType::Namespaced(PRED_SEMANTIC_BRIDGE.to_owned())
        })
        .collect();
    assert_eq!(bridges.len(), live.mutual_knn_arrows);

    let mut degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut connected_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for a in &bridges {
        assert_eq!(a.status, ArrowStatus::Proposed);
        assert!(verify_arrow_signature(a));
        let meta: Value = serde_json::from_str(&a.meta_json).unwrap();
        let rationale = meta.get("rationale").and_then(Value::as_str).unwrap_or("");
        assert!(
            rationale.starts_with("L2.5 episode mutual-kNN bridge (cos="),
            "unexpected bridge rationale: {rationale}"
        );

        let src_node = vault.node(&a.source_id).unwrap().unwrap();
        let dst_node = vault.node(&a.target_id).unwrap().unwrap();
        assert!(
            src_node.created_at > dst_node.created_at
                || (src_node.created_at == dst_node.created_at && a.source_id < a.target_id),
            "bridge must be oriented newer -> older (tie-break a_id < b_id): {} ({}) -> {} ({})",
            a.source_id,
            src_node.created_at,
            a.target_id,
            dst_node.created_at
        );

        *degree.entry(a.source_id.clone()).or_insert(0) += 1;
        *degree.entry(a.target_id.clone()).or_insert(0) += 1;
        let pair = if a.source_id <= a.target_id {
            (a.source_id.clone(), a.target_id.clone())
        } else {
            (a.target_id.clone(), a.source_id.clone())
        };
        connected_pairs.insert(pair);
    }

    // Degree cap (`max_knn_per_anchor = 1`) strictly enforced on every anchor.
    assert!(
        degree.values().all(|&d| d <= 1),
        "every anchor must respect max_knn_per_anchor = 1, got {degree:?}"
    );

    // Same-session episodes (`ep2-t1` <-> `ep3-t1`) must NEVER bridge.
    assert!(
        !connected_pairs.contains(&("ep2-t1".to_owned(), "ep3-t1".to_owned())),
        "same-session episodes must never receive a mutual-kNN bridge"
    );

    // `±120s` identical broadcast duplicates (`dup-1` <-> `dup-2`) must NEVER bridge.
    assert!(
        !connected_pairs.contains(&("dup-1".to_owned(), "dup-2".to_owned())),
        "broadcast duplicates within 120s must never receive a mutual-kNN bridge"
    );

    // Asymmetric non-mutual `"outsider"` must receive ZERO bridges!
    assert_eq!(
        degree.get("outsider").copied().unwrap_or(0),
        0,
        "asymmetric non-mutual outsider must not receive any mutual-kNN bridge"
    );

    // Episode 1's anchor must be longest turn `ep1-t2` (not shorter `ep1-t1`) and bridge cross-scope.
    assert_eq!(
        degree.get("ep1-t1").copied().unwrap_or(0),
        0,
        "shorter turn ep1-t1 must not be chosen as Episode 1's anchor"
    );
    assert_eq!(
        degree.get("ep1-t2").copied().unwrap_or(0),
        1,
        "longest turn ep1-t2 must anchor Episode 1 and bridge to a cross-scope e0 anchor"
    );
    assert_eq!(
        degree.get("doc-y-blk").copied().unwrap_or(0),
        1,
        "doc-y-blk (cross-doc e0 anchor) must be bridged"
    );
    assert_eq!(
        degree.get("doc-x-blk").copied().unwrap_or(0),
        1,
        "doc-x-blk (cross-doc e0 anchor) must be bridged"
    );
    assert!(
        connected_pairs.contains(&("doc-x-blk".to_owned(), "doc-y-blk".to_owned())),
        "cross-doc e0 anchors doc-x-blk and doc-y-blk must bridge"
    );
    assert!(
        connected_pairs.contains(&("ep1-t2".to_owned(), "sess-b-turn".to_owned())),
        "cross-session e0 episode anchors ep1-t2 and sess-b-turn must bridge"
    );

    // 3. Re-run MUST be 100% idempotent (must NOT admit additional bridges when degree cap is full).
    let rerun = vault.densify_graph(req_live).unwrap();
    assert_eq!(rerun.mutual_knn_arrows, 0);
    assert_eq!(rerun.newly_connected_nodes, 0);
}

#[test]
fn no_semantic_space_skips_passes_3_and_4_cleanly_and_request_defaults_hold() {
    // Verify serde defaults & `deny_unknown_fields` on `DensifyGraphRequest`.
    let parsed: DensifyGraphRequest = serde_json::from_str("{}").unwrap();
    let def = DensifyGraphRequest::default();
    assert!(parsed.backfill_replies_to && def.backfill_replies_to);
    assert!(parsed.wire_semantic_memes && def.wire_semantic_memes);
    assert!(parsed.wire_mutual_knn && def.wire_mutual_knn);
    assert!(!parsed.prune_wrappers && !def.prune_wrappers);
    assert!(!parsed.dry_run && !def.dry_run);
    assert!(parsed.meme_sim_threshold.is_none());
    assert!(parsed.knn_sim_threshold.is_none());
    assert!(parsed.max_memes_per_node.is_none());
    assert!(parsed.max_knn_per_anchor.is_none());
    assert!(parsed.limit.is_none());
    assert!(
        serde_json::from_str::<DensifyGraphRequest>(r#"{"unknown_field": true}"#).is_err(),
        "DensifyGraphRequest must reject unknown fields"
    );

    // Vault with NO semantic embeddings skips Passes 3 & 4 cleanly while still running Pass 2.
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_840_000_000i64;

    add_node(
        &vault,
        "t-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First substantive turn in a vault without semantic embeddings configured yet.",
        Visibility::Staged,
        Some(json!({"session_id": "s-nosem", "turn_index": 1})),
        base + 1_000,
    );
    add_node(
        &vault,
        "t-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second substantive turn in a vault without semantic embeddings configured yet.",
        Visibility::Staged,
        Some(json!({"session_id": "s-nosem", "turn_index": 2})),
        base + 2_000,
    );

    let out = vault.densify_graph(DensifyGraphRequest::default()).unwrap();
    assert_eq!(out.active_embedding_space, None);
    assert_eq!(out.scanned_nodes, 2);
    assert_eq!(out.eligible_nodes, 2);
    assert_eq!(out.skipped_noise_nodes, 0);
    assert_eq!(out.replies_to_created, 1);
    assert_eq!(out.episodes_built, 0);
    assert_eq!(out.semantic_meme_arrows, 0);
    assert_eq!(out.mutual_knn_arrows, 0);
    assert_eq!(out.newly_connected_nodes, 0);
}

#[test]
fn unattributed_semantic_vec_fails_closed_and_alias_chains_reject_excluded_memes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("vault.db");
    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .expect("open file-backed v8 vault");
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_850_000_000i64;

    let e0 = unit_axis(0);
    let e1 = unit_axis(1);
    let e2 = unit_axis(2);
    let e3 = unit_axis(3);
    let e4 = unit_axis(4);

    // Attributed vs unattributed semantic vectors (both node-side and meme-side).
    add_node(
        &vault,
        "m-good",
        NodeKind::Meme,
        &root,
        None,
        "epistemic calibration",
        Visibility::Public,
        None,
        base,
    );
    vault
        .upsert_semantic_embedding("m-good", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "m-unattributed",
        NodeKind::Meme,
        &root,
        None,
        "unattributed semantic concept",
        Visibility::Public,
        None,
        base + 1,
    );
    vault
        .upsert_semantic_embedding("m-unattributed", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "turn-attributed",
        NodeKind::TurnUser,
        &root,
        None,
        "Attributed substantive human reflection on epistemic calibration across sessions.",
        Visibility::Staged,
        Some(json!({"session_id": "s-attr-1"})),
        base + 1_000,
    );
    vault
        .upsert_semantic_embedding("turn-attributed", &e0, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "turn-unattributed",
        NodeKind::TurnUser,
        &root,
        None,
        "Unattributed substantive human reflection whose v8_embedding_meta row is missing.",
        Visibility::Staged,
        Some(json!({"session_id": "s-attr-2"})),
        base + 2_000,
    );
    vault
        .upsert_semantic_embedding("turn-unattributed", &e0, TEST_EMBED_MODEL)
        .unwrap();

    // Alias-chain targets: excluded stopword, `.md` filename, active insulator, and clean canonical meme.
    add_node(
        &vault,
        "m-stop",
        NodeKind::Meme,
        &root,
        None,
        "summary",
        Visibility::Public,
        None,
        base + 10,
    );
    add_node(
        &vault,
        "m-md",
        NodeKind::Meme,
        &root,
        None,
        "roadmap.md",
        Visibility::Public,
        None,
        base + 11,
    );
    add_node(
        &vault,
        "m-ins",
        NodeKind::Meme,
        &root,
        None,
        "generic insulator hub",
        Visibility::Public,
        None,
        base + 12,
    );
    vault
        .set_memome_flag(SetMemomeFlagRequest {
            target_id: "m-ins".into(),
            species: Some("*".into()),
            mark_kind: Some(FlagMarkKind::Insulator),
            polarity: FlagPolarity::Inhibit,
            strength: Some(3.0),
            reason: Some("do not redirect aliases onto insulated hub".into()),
            half_life_ms: None,
            ttl_ms: None,
            source: Some(FlagSource::Human),
        })
        .unwrap();
    add_node(
        &vault,
        "m-canon-clean",
        NodeKind::Meme,
        &root,
        None,
        "hermeneutic charity",
        Visibility::Public,
        None,
        base + 13,
    );

    let alias_cases = [
        (
            "m-alias-stop",
            "calibration praxis",
            "m-stop",
            e1.as_slice(),
            "t-e1",
        ),
        (
            "m-alias-md",
            "design cadence",
            "m-md",
            e2.as_slice(),
            "t-e2",
        ),
        (
            "m-alias-ins",
            "attention economy",
            "m-ins",
            e3.as_slice(),
            "t-e3",
        ),
        (
            "m-alias-clean",
            "charitable reading",
            "m-canon-clean",
            e4.as_slice(),
            "t-e4",
        ),
    ];
    for (idx, &(src_meme, label, dst_meme, vec, turn_id)) in alias_cases.iter().enumerate() {
        add_node(
            &vault,
            src_meme,
            NodeKind::Meme,
            &root,
            None,
            label,
            Visibility::Public,
            None,
            base + 20 + idx as i64,
        );
        vault
            .upsert_semantic_embedding(src_meme, vec, TEST_EMBED_MODEL)
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: format!("a-alias-{idx}"),
                source_id: src_meme.into(),
                target_id: dst_meme.into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Aliases,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("test alias chain".into()),
                meta_json: None,
                valid_from: base + 30 + idx as i64,
                valid_until: None,
                created_at: base + 30 + idx as i64,
            })
            .unwrap();
        add_node(
            &vault,
            turn_id,
            NodeKind::TurnUser,
            &root,
            None,
            &format!(
                "Substantive reflection number {idx} exploring {label} in long-horizon reasoning."
            ),
            Visibility::Staged,
            Some(json!({"session_id": format!("s-alias-{idx}")})),
            base + 3_000 + (idx as i64) * 1_000,
        );
        vault
            .upsert_semantic_embedding(turn_id, vec, TEST_EMBED_MODEL)
            .unwrap();
    }

    vault.close().unwrap();

    // Strip `v8_embedding_meta` rows for `turn-unattributed` and `m-unattributed` while keeping
    // their raw vectors intact in `nodes_semantic_vec`.
    stet_vault::v8::schema::register_sqlite_vec();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex::encode(KEY)))
            .unwrap();
        conn.execute(
            "DELETE FROM v8_embedding_meta WHERE node_id IN ('turn-unattributed', 'm-unattributed')",
            [],
        )
        .unwrap();
        let vec_cnt: i64 = conn
            .query_row(
                "SELECT count(*) FROM nodes_semantic_vec WHERE node_id IN ('turn-unattributed', 'm-unattributed')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            vec_cnt, 2,
            "unattributed rows must remain present in nodes_semantic_vec for fail-closed test"
        );
    }

    let vault = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .expect("reopen file-backed v8 vault");

    // Dry run on file-backed WAL vault exercises `Vault::read_only` (`ReaderPool`).
    let dry = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.semantic_meme_arrows, 5);
    assert_eq!(
        dry.episodes_built, 5,
        "only the 5 attributed turns (not turn-unattributed) may load semantic vectors"
    );
    assert_eq!(dry.mutual_knn_arrows, 0);

    let live = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(live.semantic_meme_arrows, 5);
    assert_eq!(live.episodes_built, 5);
    assert_eq!(live.mutual_knn_arrows, 0);

    let tagged_pairs: BTreeSet<(String, String)> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith)
        .map(|a| (a.source_id, a.target_id))
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("turn-attributed", "m-good"),
        ("t-e1", "m-alias-stop"),
        ("t-e2", "m-alias-md"),
        ("t-e3", "m-alias-ins"),
        ("t-e4", "m-canon-clean"),
    ]
    .into_iter()
    .map(|(s, t)| (s.to_owned(), t.to_owned()))
    .collect();
    assert_eq!(
        tagged_pairs, expected,
        "unattributed vectors must fail closed and aliases must never redirect onto excluded/insulated memes"
    );
    vault.close().unwrap();
}

#[test]
fn densify_graph_validates_threshold_bounds_and_handles_causal_cycles_and_proposed_pruning() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_860_000_000i64;

    // 1. Out-of-range and non-finite similarity thresholds must be rejected with `InvalidInput`.
    for bad in [-0.01_f64, 1.01, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            matches!(
                vault.densify_graph(DensifyGraphRequest {
                    meme_sim_threshold: Some(bad),
                    ..Default::default()
                }),
                Err(StoreError::InvalidInput(_))
            ),
            "meme_sim_threshold={bad:?} must fail with InvalidInput"
        );
        assert!(
            matches!(
                vault.densify_graph(DensifyGraphRequest {
                    knn_sim_threshold: Some(bad),
                    ..Default::default()
                }),
                Err(StoreError::InvalidInput(_))
            ),
            "knn_sim_threshold={bad:?} must fail with InvalidInput"
        );
    }

    // Boundary values `0.0` and `1.0` are valid (clamped safely to operational floors/ceilings).
    vault
        .densify_graph(DensifyGraphRequest {
            meme_sim_threshold: Some(0.0),
            knn_sim_threshold: Some(1.0),
            dry_run: true,
            ..Default::default()
        })
        .expect("0.0 and 1.0 thresholds must be accepted");

    // 2. Pass 2 skips edges that would cycle against existing `canon` causal arrows, and prunes
    // conflicting `proposed` acyclic arrows when present (`skip_proposed_prune = false`).
    add_node(
        &vault,
        "c-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First turn in cycle-guarded session.",
        Visibility::Staged,
        Some(json!({"session_id": "s-cycle", "turn_index": 1})),
        base + 1_000,
    );
    add_node(
        &vault,
        "c-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second turn with existing reverse canon causal arrow c-1 -> c-2.",
        Visibility::Staged,
        Some(json!({"session_id": "s-cycle", "turn_index": 2})),
        base + 2_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "a-canon-reverse".into(),
            source_id: "c-1".into(),
            target_id: "c-2".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            author_pubkey: root.clone(),
            status: ArrowStatus::Canon,
            rationale: Some("existing reverse canon causal edge".into()),
            meta_json: None,
            valid_from: base + 2_000,
            valid_until: None,
            created_at: base + 2_000,
        })
        .unwrap();

    add_node(
        &vault,
        "p-1",
        NodeKind::TurnUser,
        &root,
        None,
        "First turn in proposed-conflict session.",
        Visibility::Staged,
        Some(json!({"session_id": "s-prop", "turn_index": 1})),
        base + 3_000,
    );
    add_node(
        &vault,
        "p-2",
        NodeKind::TurnUser,
        &root,
        None,
        "Second turn whose canon replies_to must prune conflicting proposed arrow p-1 -> p-2.",
        Visibility::Staged,
        Some(json!({"session_id": "s-prop", "turn_index": 2})),
        base + 4_000,
    );
    vault
        .insert_arrow(NewArrow {
            id: "a-proposed-conflict".into(),
            source_id: "p-1".into(),
            target_id: "p-2".into(),
            role: ArrowRole::Causal,
            arrow_type: ArrowType::ForksFrom,
            author_pubkey: root.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("conflicting proposed reverse causal edge".into()),
            meta_json: None,
            valid_from: base + 4_000,
            valid_until: None,
            created_at: base + 4_000,
        })
        .unwrap();

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: true,
            wire_semantic_memes: false,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(out.replies_to_created, 1);

    let arrows = vault.list_arrows().unwrap();
    let proposed_conflict = arrows
        .iter()
        .find(|a| a.id == "a-proposed-conflict")
        .expect("conflicting proposed arrow row must still exist");
    assert_eq!(
        proposed_conflict.status,
        ArrowStatus::Pruned,
        "conflicting proposed causal arrow must be auto-pruned when Pass 2 inserts canon replies_to"
    );
    let replies: Vec<_> = arrows
        .iter()
        .filter(|a| a.arrow_type == ArrowType::RepliesTo && a.status == ArrowStatus::Canon)
        .map(|a| (a.source_id.as_str(), a.target_id.as_str()))
        .collect();
    assert_eq!(replies, vec![("p-2", "p-1")]);
}

#[test]
fn hybrid_meme_prototype_lifts_grounded_matches_guards_drift_and_fails_closed_on_vault_only() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_870_000_000i64;

    let e0 = unit_axis(0);
    let ex_vec = unit_mix(0, 0.50, 1, 0.866_025_4);
    // `t-good`: bare_cos = 0.60 (>= 0.55 guard, < 0.72 bare threshold), hybrid_cos ~ 0.895 >= 0.72!
    let good_vec = unit_mix(0, 0.60, 1, 0.80);
    // `t-drift`: bare_cos = 0.40 (< 0.55 guard), even though hybrid_cos ~ 0.77 >= 0.72 -> must NOT match!
    let drift_vec = unit_mix(0, 0.40, 1, 0.916_515_1);

    // 1. Clean meme with 2 readable canon exemplars -> builds hybrid prototype.
    add_node(
        &vault,
        "m-proto",
        NodeKind::Meme,
        &root,
        None,
        "own-the-map",
        Visibility::Public,
        None,
        base,
    );
    vault
        .upsert_semantic_embedding("m-proto", &e0, TEST_EMBED_MODEL)
        .unwrap();
    for (idx, ex_id) in ["ex-1", "ex-2"].iter().enumerate() {
        add_node(
            &vault,
            ex_id,
            NodeKind::Block,
            &root,
            None,
            &format!(
                "Synchrono City sovereign spatial mesh exemplar {idx} hosting local map communities."
            ),
            Visibility::Public,
            None,
            base + 10 + idx as i64,
        );
        vault
            .upsert_semantic_embedding(ex_id, &ex_vec, TEST_EMBED_MODEL)
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: format!("a-canon-ex-{idx}"),
                source_id: (*ex_id).into(),
                target_id: "m-proto".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("human canon tag".into()),
                meta_json: None,
                valid_from: base + 20 + idx as i64,
                valid_until: None,
                created_at: base + 20 + idx as i64,
            })
            .unwrap();
    }

    // 2. Clean meme with ONLY proposed (non-canon) exemplars -> must NOT build hybrid prototype.
    let e2 = unit_axis(2);
    let ex2_vec = unit_mix(2, 0.50, 3, 0.866_025_4);
    let good2_vec = unit_mix(2, 0.60, 3, 0.80);
    add_node(
        &vault,
        "m-prop-only",
        NodeKind::Meme,
        &root,
        None,
        "proposed-only-concept",
        Visibility::Public,
        None,
        base + 30,
    );
    vault
        .upsert_semantic_embedding("m-prop-only", &e2, TEST_EMBED_MODEL)
        .unwrap();
    for (idx, ex_id) in ["pex-1", "pex-2"].iter().enumerate() {
        add_node(
            &vault,
            ex_id,
            NodeKind::Block,
            &root,
            None,
            &format!("Bot-proposed exemplar {idx} that must not shift meme prototypes."),
            Visibility::Public,
            None,
            base + 31 + idx as i64,
        );
        vault
            .upsert_semantic_embedding(ex_id, &ex2_vec, TEST_EMBED_MODEL)
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: format!("a-prop-ex-{idx}"),
                source_id: (*ex_id).into(),
                target_id: "m-prop-only".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: root.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("bot proposed tag".into()),
                meta_json: None,
                valid_from: base + 35 + idx as i64,
                valid_until: None,
                created_at: base + 35 + idx as i64,
            })
            .unwrap();
    }

    // 3. Clean meme with 1 readable canon exemplar + 1 vault_only canon exemplar -> fail closed (< 2 readable).
    let e4 = unit_axis(4);
    let ex4_vec = unit_mix(4, 0.50, 5, 0.866_025_4);
    let good4_vec = unit_mix(4, 0.60, 5, 0.80);
    add_node(
        &vault,
        "m-vo-guard",
        NodeKind::Meme,
        &root,
        None,
        "privacy-guarded-concept",
        Visibility::Public,
        None,
        base + 40,
    );
    vault
        .upsert_semantic_embedding("m-vo-guard", &e4, TEST_EMBED_MODEL)
        .unwrap();
    add_node(
        &vault,
        "vex-pub",
        NodeKind::Block,
        &root,
        None,
        "Public readable canon exemplar for privacy-guarded concept.",
        Visibility::Public,
        None,
        base + 41,
    );
    vault
        .upsert_semantic_embedding("vex-pub", &ex4_vec, TEST_EMBED_MODEL)
        .unwrap();
    add_node(
        &vault,
        "vex-priv",
        NodeKind::Block,
        &root,
        None,
        "Private vault_only canon exemplar that must never enter a prototype centroid.",
        Visibility::VaultOnly,
        None,
        base + 42,
    );
    for (idx, ex_id) in ["vex-pub", "vex-priv"].iter().enumerate() {
        vault
            .insert_arrow(NewArrow {
                id: format!("a-vo-ex-{idx}"),
                source_id: (*ex_id).into(),
                target_id: "m-vo-guard".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("canon tag".into()),
                meta_json: None,
                valid_from: base + 45 + idx as i64,
                valid_until: None,
                created_at: base + 45 + idx as i64,
            })
            .unwrap();
    }

    // Candidate target turns.
    add_node(
        &vault,
        "t-good",
        NodeKind::TurnUser,
        &root,
        None,
        "Synchrono City lets a user drop an avatar anywhere on a global sovereign mesh map.",
        Visibility::Staged,
        Some(json!({"session_id": "s-proto"})),
        base + 1_000,
    );
    vault
        .upsert_semantic_embedding("t-good", &good_vec, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "t-drift",
        NodeKind::TurnUser,
        &root,
        None,
        "Unrelated low-bare-cosine prompt that should be blocked by the bare_cos >= 0.55 guard.",
        Visibility::Staged,
        Some(json!({"session_id": "s-proto-2"})),
        base + 1_100,
    );
    vault
        .upsert_semantic_embedding("t-drift", &drift_vec, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "t-prop-target",
        NodeKind::TurnUser,
        &root,
        None,
        "Prompt near proposed-only exemplars that must not trigger a prototype boost.",
        Visibility::Staged,
        Some(json!({"session_id": "s-proto-3"})),
        base + 1_200,
    );
    vault
        .upsert_semantic_embedding("t-prop-target", &good2_vec, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "t-vo-target",
        NodeKind::TurnUser,
        &root,
        None,
        "Prompt near a meme with only one readable canon exemplar plus one vault_only exemplar.",
        Visibility::Staged,
        Some(json!({"session_id": "s-proto-4"})),
        base + 1_300,
    );
    vault
        .upsert_semantic_embedding("t-vo-target", &good4_vec, TEST_EMBED_MODEL)
        .unwrap();

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(out.semantic_meme_arrows, 1);

    let new_tags: Vec<_> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith && a.source_id.starts_with("t-"))
        .collect();
    assert_eq!(new_tags.len(), 1);
    assert_eq!(new_tags[0].source_id, "t-good");
    assert_eq!(new_tags[0].target_id, "m-proto");
    let meta: Value = serde_json::from_str(&new_tags[0].meta_json).unwrap();
    let rationale = meta.get("rationale").and_then(Value::as_str).unwrap_or("");
    assert!(
        rationale.starts_with("L2.5 semantic meme match (cos=") && rationale.contains("bare=0.60"),
        "expected prototype rationale with bare cosine, got: {rationale}"
    );

    // Re-run is strictly idempotent.
    let rerun = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: false,
            dry_run: false,
            meme_sim_threshold: Some(DEFAULT_MEME_SIM_THRESHOLD),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rerun.semantic_meme_arrows, 0);
}

#[test]
fn prose_semicolons_markdown_tables_new_wrappers_and_junk_meme_filters() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_880_000_000i64;
    let e0 = unit_axis(0);

    // 1 real acronym meme + 4 syntax/numeric artifact memes.
    for (idx, (id, label)) in [
        ("m-btc", "btc"),
        ("m-num-csv", "254, 267"),
        ("m-nostr-e", "e, event-id"),
        ("m-nostr-g", "g, geohash"),
        (
            "m-bracket-code",
            "dispatch [:process-nostr-response event-id",
        ),
    ]
    .iter()
    .enumerate()
    {
        add_node(
            &vault,
            id,
            NodeKind::Meme,
            &root,
            None,
            label,
            Visibility::Public,
            None,
            base + idx as i64,
        );
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    // Human prose with semicolons across 2 lines MUST remain eligible (not dropped as code).
    add_node(
        &vault,
        "prose-semi",
        NodeKind::TurnUser,
        &root,
        None,
        "i disagree with that reading;\nthe fall is the rise of ego and self-consciousness;",
        Visibility::Staged,
        Some(json!({"session_id": "s-filters"})),
        base + 1_000,
    );
    // Markdown table block MUST remain eligible (not dropped as code).
    add_node(
        &vault,
        "prose-table",
        NodeKind::Block,
        &root,
        None,
        "| Model | A5 Compose | MQAR |\n|---|---|---|\n| State-Gated RoPE | 99.1% | 94.2% |",
        Visibility::Public,
        None,
        base + 1_100,
    );
    // Bare Codex slash-skill invocation MUST be skipped as noise (not soft-pruned as wrapper).
    add_node(
        &vault,
        "bare-skill",
        NodeKind::TurnUser,
        &root,
        None,
        "[$plan-eng-review](/Users/example/.gstack/repos/gstack/.agents/skills/gstack-plan-eng-review/SKILL.md)",
        Visibility::Staged,
        Some(json!({"session_id": "s-filters"})),
        base + 1_200,
    );

    // Six newly recognized machine-generated host wrappers.
    let new_wrappers = [
        (
            "w-cron",
            "[IMPORTANT: You are running as a scheduled cron job. DELIVERY: Automatic digest.]",
        ),
        (
            "w-bg",
            "[IMPORTANT: Background process proc_1234 completed normally (exit code 0). Command: cargo test]",
        ),
        (
            "w-async",
            "[ASYNC DELEGATION BATCH COMPLETE — deleg_abcd] Background fan-out finished.",
        ),
        (
            "w-skill",
            "<skill>\n<name>pmb</name>\n<path>/Users/example/.codex/skills/pmb/SKILL.md</path>\n</skill>",
        ),
        (
            "w-subagent",
            "<subagent_notification>\n{\"agent_path\":\"019d786a\",\"status\":\"completed\"}\n</subagent_notification>",
        ),
        (
            "w-talker",
            "<talker_agent_context>\n[2026-12-25] talker transcript flush.\n</talker_agent_context>",
        ),
    ];
    for (idx, (id, body)) in new_wrappers.iter().enumerate() {
        add_node(
            &vault,
            id,
            NodeKind::TurnUser,
            &root,
            None,
            body,
            Visibility::Staged,
            Some(json!({"session_id": "s-filters"})),
            base + 2_000 + idx as i64 * 100,
        );
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }
    for id in ["prose-semi", "prose-table", "bare-skill"] {
        vault
            .upsert_semantic_embedding(id, &e0, TEST_EMBED_MODEL)
            .unwrap();
    }

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: true,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();

    assert_eq!(out.wrappers_found, 6);
    assert_eq!(out.wrappers_pruned, 6);
    assert_eq!(
        out.eligible_nodes, 2,
        "only prose-semi and prose-table are eligible"
    );
    assert_eq!(
        out.semantic_meme_arrows, 2,
        "only real acronym #btc should match"
    );

    let pairs: BTreeSet<(String, String)> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type == ArrowType::TaggedWith)
        .map(|a| (a.source_id, a.target_id))
        .collect();
    assert_eq!(
        pairs,
        BTreeSet::from([
            ("prose-semi".to_owned(), "m-btc".to_owned()),
            ("prose-table".to_owned(), "m-btc".to_owned()),
        ])
    );

    // `bare-skill` stays unpruned (user-typed invocation), while the 6 harness wrappers are pruned.
    let bare_lm: Value =
        serde_json::from_str(&vault.node("bare-skill").unwrap().unwrap().local_meta_json).unwrap();
    assert_ne!(
        bare_lm.get("ui_state").and_then(Value::as_str),
        Some("pruned")
    );
    for (id, _) in &new_wrappers {
        let lm: Value =
            serde_json::from_str(&vault.node(id).unwrap().unwrap().local_meta_json).unwrap();
        assert_eq!(lm.get("ui_state").and_then(Value::as_str), Some("pruned"));
    }
}

#[test]
fn balanced_anchor_retention_preserves_older_blocks_and_archive_sessions_do_not_blur() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let base = 1_766_890_000_000i64;

    let e0 = unit_axis(0);
    let e1 = unit_axis(1);
    let e2 = unit_axis(2);
    let e3 = unit_axis(3);
    let e4 = unit_axis(4);
    let e4_near = unit_mix(4, 0.90, 5, 0.435_889_9);

    // Two older essay `Block` anchors in distinct docs sharing `e0`.
    add_node(
        &vault,
        "old-doc-a",
        NodeKind::Block,
        &root,
        None,
        "Older essay document A articulating relational ontology and extropy invariance across scales.",
        Visibility::Public,
        None,
        base + 1_000,
    );
    add_node(
        &vault,
        "old-doc-b",
        NodeKind::Block,
        &root,
        None,
        "Older essay document B elaborating on relational ontology, phase invariance, and extropy.",
        Visibility::Public,
        None,
        base + 2_000,
    );
    vault
        .upsert_semantic_embedding("old-doc-a", &e0, TEST_EMBED_MODEL)
        .unwrap();
    vault
        .upsert_semantic_embedding("old-doc-b", &e0, TEST_EMBED_MODEL)
        .unwrap();

    // 18 much newer chat turns in distinct sessions (`limit = 16` would evict both old blocks
    // under pure recency truncation, but balanced retention reserves 1/3 for Block anchors!).
    for i in 0..18 {
        let id = format!("new-turn-{i:02}");
        add_node(
            &vault,
            &id,
            NodeKind::TurnUser,
            &root,
            None,
            &format!(
                "Recent interactive coding turn number {i} refactoring layout controls and sidebar menus."
            ),
            Visibility::Staged,
            Some(json!({"session_id": format!("s-new-{i:02}")})),
            base + 1_000_000 + (i as i64) * 60_000,
        );
        vault
            .upsert_semantic_embedding(&id, &e1, TEST_EMBED_MODEL)
            .unwrap();
    }

    let balanced = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: false,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: false,
            limit: Some(16),
            ..Default::default()
        })
        .unwrap();
    let pairs: BTreeSet<(String, String)> = vault
        .list_arrows()
        .unwrap()
        .into_iter()
        .filter(|a| a.arrow_type.as_str() == PRED_SEMANTIC_BRIDGE)
        .map(|a| {
            if a.source_id <= a.target_id {
                (a.source_id, a.target_id)
            } else {
                (a.target_id, a.source_id)
            }
        })
        .collect();
    assert!(
        pairs.contains(&("old-doc-a".to_owned(), "old-doc-b".to_owned())),
        "balanced anchor retention must keep older Block anchors even when chat turns exceed limit (edges={}): {pairs:?}",
        balanced.mutual_knn_arrows
    );

    // Separate vault verifying synthetic Twitter monthly archive sessions split unrelated tweets
    // posted 2 minutes apart (rather than smearing them into one averaged episode) while still
    // grouping genuine rapid threads (`cos >= 0.65`, `gap <= 5m`).
    let tw_vault = open_mem();
    let tw_root = tw_vault.root_actor().unwrap().pubkey;
    let tweets = [
        (
            "tw-1",
            base + 10_000,
            &e2,
            "Unrelated standalone tweet one about spacetime thermodynamics and curvature bounds.",
        ),
        (
            "tw-2",
            base + 70_000,
            &e3,
            "Unrelated standalone tweet two about sourdough hydration ratios and fermentation timing.",
        ),
        (
            "tw-3a",
            base + 130_000,
            &e4,
            "Thread part one explaining how musical compound meter subdivides dotted beats into thirds.",
        ),
        (
            "tw-3b",
            base + 190_000,
            &e4_near,
            "Thread part two continuing the exact same compound meter subdivision explanation cleanly.",
        ),
    ];
    for (id, ts, vec, body) in tweets {
        add_node(
            &tw_vault,
            id,
            NodeKind::TurnUser,
            &tw_root,
            None,
            body,
            Visibility::Staged,
            Some(json!({"host": "twitter", "session_id": "twitter_2025-01"})),
            ts,
        );
        tw_vault
            .upsert_semantic_embedding(id, vec, TEST_EMBED_MODEL)
            .unwrap();
    }
    let tw_out = tw_vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: true,
            wire_semantic_memes: false,
            wire_mutual_knn: true,
            prune_wrappers: false,
            dry_run: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        tw_out.replies_to_created, 0,
        "Pass 2 backfill_replies_to must skip synthetic Twitter archive buckets"
    );
    assert_eq!(
        tw_out.episodes_built, 3,
        "unrelated tweets must stay separate episodes while the rapid high-cosine thread merges"
    );
}

#[test]
fn review_regressions_quarantine_centroid_skill_tail_and_space_nostr_tags() {
    let vault = open_mem();
    let root = vault.root_actor().unwrap().pubkey;
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-ingest")
        .unwrap()
        .pubkey;
    let base = 1_770_000_000_000_i64;

    // 1. Quarantined `context_only` `TurnAssistant` holding an embedded vector + `canon`
    //    `tagged_with` arrow MUST NOT contribute to a meme's hybrid prototype centroid.
    let v_meme = unit_axis(0);
    let v_ex = unit_mix(0, 0.20, 2, 0.98);
    let v_probe = unit_mix(0, 0.62, 2, 0.785); // bare_cos = 0.62 (< 0.72, >= 0.55); hybrid with v_ex would be > 0.78!

    add_node(
        &vault,
        "m-quarantine-guard",
        NodeKind::Meme,
        &root,
        None,
        "sovereign geometry",
        Visibility::Public,
        None,
        base,
    );
    vault
        .upsert_semantic_embedding("m-quarantine-guard", &v_meme, TEST_EMBED_MODEL)
        .unwrap();

    for idx in 0..2 {
        let aid = format!("asst-q-ex-{idx}");
        add_node(
            &vault,
            &aid,
            NodeKind::TurnAssistant,
            &bot,
            None,
            "Quarantined assistant draft discussing sovereign geometry without human endorsement.",
            Visibility::Staged,
            Some(json!({"session_id": "sess-q-ex"})),
            base + 10 + idx,
        );
        vault
            .update_local_meta(&aid, json!({"context_only": true}))
            .unwrap();
        vault
            .upsert_semantic_embedding(&aid, &v_ex, TEST_EMBED_MODEL)
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: format!("a-q-ex-{idx}"),
                source_id: aid,
                target_id: "m-quarantine-guard".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::TaggedWith,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: base + 20 + idx,
                valid_until: None,
                created_at: base + 20 + idx,
            })
            .unwrap();
    }

    // Also verify a substantive prompt after `SKILL.md)` is NOT dropped as bare skill noise,
    // AND space-separated Nostr tag hubs (`r relay`, `p pubkey`) are excluded while `i ching` works.
    add_node(
        &vault,
        "t-skill-with-prose",
        NodeKind::TurnUser,
        &root,
        None,
        "[$plan-eng-review](/path/SKILL.md)\nAudit the hybrid meme centroid quarantine boundary in densify.rs carefully.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-skill"})),
        base + 100,
    );
    vault
        .upsert_semantic_embedding("t-skill-with-prose", &v_probe, TEST_EMBED_MODEL)
        .unwrap();

    let v_iching = unit_axis(3);
    add_node(
        &vault,
        "m-nostr-space",
        NodeKind::Meme,
        &root,
        None,
        "r relay",
        Visibility::Public,
        None,
        base + 110,
    );
    add_node(
        &vault,
        "m-iching",
        NodeKind::Meme,
        &root,
        None,
        "i ching",
        Visibility::Public,
        None,
        base + 111,
    );
    vault
        .upsert_semantic_embedding("m-nostr-space", &v_iching, TEST_EMBED_MODEL)
        .unwrap();
    vault
        .upsert_semantic_embedding("m-iching", &v_iching, TEST_EMBED_MODEL)
        .unwrap();

    add_node(
        &vault,
        "t-iching-probe",
        NodeKind::TurnUser,
        &root,
        None,
        "Studying classical I Ching hexagram transformations alongside relational symmetry.",
        Visibility::Staged,
        Some(json!({"session_id": "sess-iching"})),
        base + 120,
    );
    vault
        .upsert_semantic_embedding("t-iching-probe", &v_iching, TEST_EMBED_MODEL)
        .unwrap();

    let out = vault
        .densify_graph(DensifyGraphRequest {
            backfill_replies_to: false,
            wire_semantic_memes: true,
            wire_mutual_knn: false,
            prune_wrappers: true,
            dry_run: false,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        out.eligible_nodes, 2,
        "both t-skill-with-prose and t-iching-probe must be eligible (not skipped as bare skill noise)"
    );
    let arrows = vault.list_arrows().unwrap();
    assert!(
        !arrows
            .iter()
            .any(|a| a.source_id == "t-skill-with-prose" && a.target_id == "m-quarantine-guard"),
        "quarantined context_only TurnAssistant exemplars must never lift hybrid meme centroid"
    );
    assert!(
        !arrows.iter().any(|a| a.target_id == "m-nostr-space"),
        "space-separated Nostr tag hub `r relay` must be excluded from Pass 3"
    );
    assert!(
        arrows
            .iter()
            .any(|a| a.source_id == "t-iching-probe" && a.target_id == "m-iching"),
        "legitimate `i ching` hub must remain eligible"
    );
}
