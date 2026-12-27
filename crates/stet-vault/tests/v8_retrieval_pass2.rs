//! Pass 2 retrieval integration gates: stopword + 2-tier IDF BM25, cross-session broadcast &
//! pre-fusion block deduplication, Rocchio + intra-session semantic neighbors, future `since`
//! abstention, and `provenance_role` BM25 SQL pushdown.

use std::sync::Arc;

use serde_json::json;

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::embedding::EMBEDDING_DIM;
use stet_vault::v8::{
    now_ms, AuthorRole, NewNode, NodeKind, QueryEmbedder, RootEntropy, SearchFieldExtendedRequest,
    SearchFieldRequest, SetOffTheRecordRequest, ShredScratchpadRequest, TimelineQueryRequest,
    Vault, Visibility,
};

const KEY: [u8; 32] = [0x71; 32];
const ENTROPY: [u8; 32] = [0x31; 32];

fn mem_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn unit_vec(components: &[(usize, f32)]) -> [f32; EMBEDDING_DIM] {
    let mut raw = [0.0_f64; EMBEDDING_DIM];
    for &(idx, val) in components {
        raw[idx] += f64::from(val);
    }
    let norm = raw.iter().map(|v| v * v).sum::<f64>().sqrt();
    assert!(norm > 0.0, "unit_vec requires a non-zero vector");
    let mut out = [0.0_f32; EMBEDDING_DIM];
    for (dst, src) in out.iter_mut().zip(raw.iter()) {
        *dst = (*src / norm) as f32;
    }
    out
}

/// Deterministic in-memory query embedder projecting every query along axis 0 (`e0`).
struct AxisZeroEmbedder;

impl QueryEmbedder for AxisZeroEmbedder {
    fn model(&self) -> &str {
        "test-embed-384"
    }

    fn is_remote(&self) -> bool {
        false
    }

    fn embed_texts(&self, texts: &[String]) -> Result<Vec<[f32; EMBEDDING_DIM]>, String> {
        let e0 = unit_vec(&[(0, 1.0)]);
        Ok(vec![e0; texts.len()])
    }
}

fn insert_public_node(
    vault: &Vault,
    author_pubkey: &str,
    id: &str,
    kind: NodeKind,
    content: &str,
    meta_json: Option<String>,
    created_at: i64,
) {
    vault
        .insert_node(NewNode {
            id: id.into(),
            kind,
            author_pubkey: author_pubkey.into(),
            parent_id: None,
            span: None,
            content: content.into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json,
            created_at,
        })
        .unwrap();
}

#[test]
fn stopword_filtering_and_idf_bm25_prevent_generic_noise_from_burying_domain_docs() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // Short high-frequency noise prompts that previously hijacked BM25 length normalization
    // via Porter-stemmed common words ("existing"/"models"/"insert") and stopword "into".
    insert_public_node(
        &vault,
        &root_pk,
        "noise-models-exist",
        NodeKind::TurnUser,
        "models exist dawg",
        Some(json!({"session_id": "sess-noise-short-1", "turn_index": 1}).to_string()),
        1_000,
    );
    insert_public_node(
        &vault,
        &root_pk,
        "noise-insert-into",
        NodeKind::TurnUser,
        "INSERT INTO ghosts",
        Some(json!({"session_id": "sess-noise-short-2", "turn_index": 1}).to_string()),
        1_001,
    );

    // 70 additional generic prompts containing common query words ("insert", "into",
    // "existing", "models") across distinct sessions so `N >= 80` and common-term df is high.
    for i in 0..35_i64 {
        let id = format!("noise-insert-{i:02}");
        let content = format!(
            "please insert diagnostic batch {i:02} into scratch table for baseline telemetry pipeline review and archival verification"
        );
        let meta = json!({"session_id": format!("sess-noise-ins-{i:02}"), "turn_index": 1});
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::TurnUser,
            &content,
            Some(meta.to_string()),
            1_100 + i,
        );
    }
    for i in 0..35_i64 {
        let id = format!("noise-models-{i:02}");
        let content = format!(
            "benchmark existing transformer weights and baseline models across evaluation shard {i:02} with routine logging enabled"
        );
        let meta = json!({"session_id": format!("sess-noise-mod-{i:02}"), "turn_index": 1});
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::TurnUser,
            &content,
            Some(meta.to_string()),
            1_200 + i,
        );
    }
    for i in 0..10_i64 {
        let id = format!("filler-bg-{i:02}");
        let content =
            format!("archival shipping manifest ledger entry {i:02} for coastal warehouse");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &content,
            None,
            1_300 + i,
        );
    }

    // Two long domain synthesis blocks containing rare domain anchors ("helical", "phaseclock").
    let long_synth_1 = "\
        Architectural synthesis on retrofitting a helical phaseclock oscillator inside pretrained \
        attention stacks without full retraining. When inserting a helical phaseclock adapter \
        layer into existing models, rotary frequency drift stays bounded across long sequences \
        because each helical phaseclock channel decouples radial gain from angular precession. \
        Empirical ablations across synthetic retrieval benchmarks confirm that calibrating the \
        damping schedule prevents spectral collapse while preserving baseline perplexity and \
        downstream reasoning fidelity across extended context windows and multi-hop recall tasks \
        under quantized inference budgets.";
    let long_synth_2 = "\
        Long-horizon stability analysis comparing helical phaseclock synchronization against \
        standard rotary position encodings in existing models. By gating phase velocity with a \
        learned helical phaseclock residual, long documents avoid late-context attention sink \
        saturation while maintaining smooth extrapolation beyond training length. Detailed sweep \
        notes show that inserting the helical phaseclock projection after normalization yields \
        consistent gradient norms, predictable memory overhead, and reproducible convergence \
        across diverse sequence lengths and hierarchical summarization workloads.";

    insert_public_node(
        &vault,
        &root_pk,
        "domain-synth-1",
        NodeKind::Block,
        long_synth_1,
        None,
        2_000,
    );
    insert_public_node(
        &vault,
        &root_pk,
        "domain-synth-2",
        NodeKind::Block,
        long_synth_2,
        None,
        2_001,
    );

    // One substantive user prompt anchoring on the same rare domain terms.
    insert_public_node(
        &vault,
        &root_pk,
        "domain-prompt-1",
        NodeKind::TurnUser,
        "Can we test inserting helical phaseclock modulation into existing models without breaking downstream attention stability?",
        Some(json!({"session_id": "sess-domain", "turn_index": 1}).to_string()),
        2_100,
    );

    let res = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "inserting helical phaseclock into existing models".into(),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();

    assert!(!res.abstained, "domain query must not abstain");
    assert_eq!(
        res.terms, 5,
        "stopword `into` must be stripped, leaving 5 content terms"
    );

    let all_ids: Vec<&str> = res.items.iter().map(|h| h.node.id.as_str()).collect();
    let top3: Vec<&str> = all_ids.iter().copied().take(3).collect();
    assert_eq!(top3.len(), 3, "expected at least 3 hits: {all_ids:?}");
    for expected in ["domain-synth-1", "domain-synth-2", "domain-prompt-1"] {
        assert!(
            top3.contains(&expected),
            "rare-anchor domain node `{expected}` (including long synthesis blocks) must rank in top 3 ahead of short generic noise; got {all_ids:?}"
        );
    }
    assert!(
        !top3.contains(&"noise-insert-into"),
        "stopword `into` must not lift `INSERT INTO ghosts` ahead of domain nodes: {all_ids:?}"
    );
    assert!(
        !top3.contains(&"noise-models-exist"),
        "short generic `models exist dawg` noise must not outrank domain nodes: {all_ids:?}"
    );

    // Pure-stopword queries must fall back to raw tokens cleanly without erroring or panicking.
    let stopword_only = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "into the for".into(),
            dedup: Some(true),
            min_score: Some(0.01),
            limit: Some(5),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        stopword_only.terms, 3,
        "pure-stopword query must preserve raw tokens as fallback"
    );
    assert!(
        !stopword_only.abstained,
        "pure-stopword fallback query should still execute cleanly over matching corpus"
    );
}

#[test]
fn cross_session_broadcast_dedup_and_prefusion_block_hygiene() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;

    // Unrelated filler blocks so FTS5 IDF stays positive across the matching group.
    for i in 0..20_i64 {
        let id = format!("filler-dedup-{i:02}");
        let content = format!("unrelated warehouse shipping manifest item {i:02} archival copy");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &content,
            None,
            10_000 + i,
        );
    }

    // 3 identical TurnUser broadcasts across 3 distinct sessions within 3 seconds (<= 120s).
    // `bcast-t1-rich` carries a richer positive `turn_index > 0` and must win collapse.
    let broadcast_text = "kestrel telemetry dispatch check";
    insert_public_node(
        &vault,
        &root_pk,
        "bcast-t0",
        NodeKind::TurnUser,
        broadcast_text,
        Some(json!({"session_id": "sess-bcast-1", "turn_index": 0}).to_string()),
        100_000,
    );
    insert_public_node(
        &vault,
        &root_pk,
        "bcast-t1-rich",
        NodeKind::TurnUser,
        broadcast_text,
        Some(json!({"session_id": "sess-bcast-2", "turn_index": 4}).to_string()),
        101_000,
    );
    insert_public_node(
        &vault,
        &root_pk,
        "bcast-t2",
        NodeKind::TurnUser,
        broadcast_text,
        Some(json!({"session_id": "sess-bcast-3"}).to_string()),
        102_000,
    );

    // 1 identical repeat in a 4th session 10 minutes later (> 120s): must be preserved.
    insert_public_node(
        &vault,
        &root_pk,
        "bcast-later",
        NodeKind::TurnUser,
        broadcast_text,
        Some(json!({"session_id": "sess-bcast-4", "turn_index": 2}).to_string()),
        700_000,
    );

    // 5 verbatim duplicate Block nodes (e.g., re-ingested Markdown chunks) with high TF.
    for i in 0..5_i64 {
        let id = format!("dup-block-{i}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            "kestrel telemetry dispatch check kestrel telemetry",
            None,
            200_000 + i * 200_000,
        );
    }

    // 1 distinct lower-rank Block that would be starved out of top 4 without pre-fusion dedup.
    insert_public_node(
        &vault,
        &root_pk,
        "distinct-low-block",
        NodeKind::Block,
        "kestrel archival appendix covering auxiliary sensor calibration procedures and historical notes",
        None,
        300_000,
    );

    // Sanity check: without dedup, the duplicates fill all 4 slots and starve `distinct-low-block`.
    let no_dedup = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: broadcast_text.into(),
            dedup: Some(false),
            min_score: Some(0.05),
            limit: Some(4),
            ..Default::default()
        })
        .unwrap();
    let no_dedup_ids: Vec<&str> = no_dedup.items.iter().map(|h| h.node.id.as_str()).collect();
    assert!(
        !no_dedup_ids.contains(&"distinct-low-block"),
        "duplicates should fill top 4 when dedup=false: {no_dedup_ids:?}"
    );

    // With dedup=true, simultaneous broadcasts collapse to the `turn_index > 0` winner,
    // the 10-minute-later repeat survives, and the 5 duplicate blocks collapse BEFORE fusion
    // so `distinct-low-block` enters top 4.
    let res = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: broadcast_text.into(),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(4),
            ..Default::default()
        })
        .unwrap();
    assert!(!res.abstained);
    let ids: Vec<&str> = res.items.iter().map(|h| h.node.id.as_str()).collect();
    assert_eq!(
        ids.len(),
        4,
        "expected 4 unique canonical hits filling limit=4, got {ids:?}"
    );
    assert!(
        ids.contains(&"bcast-t1-rich"),
        "simultaneous 3-session broadcast must collapse preferring richer turn_index > 0: {ids:?}"
    );
    assert!(
        !ids.contains(&"bcast-t0") && !ids.contains(&"bcast-t2"),
        "duplicate simultaneous broadcast turns must not remain: {ids:?}"
    );
    assert!(
        ids.contains(&"bcast-later"),
        "repeat 10 minutes later (>120s) must be preserved: {ids:?}"
    );
    let dup_blocks_present = ids.iter().filter(|id| id.starts_with("dup-block-")).count();
    assert_eq!(
        dup_blocks_present, 1,
        "5 verbatim duplicate blocks must collapse to 1 canonical winner: {ids:?}"
    );
    assert!(
        ids.contains(&"distinct-low-block"),
        "pre-fusion dedup must free room for distinct lower-rank block in top 4: {ids:?}"
    );
}

#[test]
fn query_timeline_rocchio_and_intrasession_semantic_neighbors_fail_closed() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let model = "test-embed-384";
    vault.set_query_embedder(Some(Arc::new(AxisZeroEmbedder)), false);

    // Background fillers so BM25 IDF is positive while keeping total `N < 64`.
    for i in 0..12_i64 {
        let id = format!("filler-tl-{i:02}");
        let content = format!("routine archival weather log entry {i:02}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &content,
            None,
            1_000 + i,
        );
    }

    // Lexical-only background note (not semantically embedded) occupying direct slot #2 in
    // `limit = 2` so neither `pivot-t0` nor `pivot-t4` enters direct hits before Rocchio runs,
    // allowing Rocchio (`discounted(t0) ~ 0.405 > direct(bg) ~ 0.30`) to promote `pivot-t0`
    // while leaving `pivot-t4` (`discounted ~ 0.373`) strictly for intra-session semantic
    // neighbor expansion.
    insert_public_node(
        &vault,
        &root_pk,
        "bg-lexical-1",
        NodeKind::Block,
        "heliosphere resonance archival baseline overview covering telemetry schedules and instrumentation logs",
        None,
        5_000,
    );

    // Direct seed turn in `s-early` matching query lexically + vector `normalize(0.75*e0 + 0.66*e1)`.
    insert_public_node(
        &vault,
        &root_pk,
        "s-early-seed",
        NodeKind::TurnUser,
        "heliosphere resonance calibration",
        Some(json!({"session_id": "s-early", "turn_index": 1}).to_string()),
        10_000,
    );
    vault
        .upsert_semantic_embedding("s-early-seed", &unit_vec(&[(0, 0.75), (1, 0.66)]), model)
        .unwrap();

    // Unrelated drift node along `e1` (`query_cos = 0.0 < 0.35`, high centroid overlap):
    // must be rejected by the anti-drift dual gate.
    insert_public_node(
        &vault,
        &root_pk,
        "drift-node",
        NodeKind::TurnUser,
        "unrelated commentary on modular phased geometry without topic overlap",
        Some(json!({"session_id": "s-drift", "turn_index": 1}).to_string()),
        15_000,
    );
    vault
        .upsert_semantic_embedding("drift-node", &unit_vec(&[(1, 1.0)]), model)
        .unwrap();

    // Target session `s-pivot`: 5 readable turns + 1 `VaultOnly` turn with a high-cosine vector.
    insert_public_node(
        &vault,
        &root_pk,
        "pivot-t0",
        NodeKind::TurnUser,
        "switching architecture away from old baseline toward modular phased layout",
        Some(json!({"session_id": "s-pivot", "turn_index": 1}).to_string()),
        50_000,
    );
    vault
        .upsert_semantic_embedding("pivot-t0", &unit_vec(&[(0, 0.45), (1, 0.89)]), model)
        .unwrap();

    let e2 = unit_vec(&[(2, 1.0)]);
    for (id, text, turn_idx, ts) in [
        ("pivot-t1", "how to proceed?", 2_i64, 51_000_i64),
        ("pivot-t2", "ok let's check", 3, 52_000),
        ("pivot-t3", "wait a second", 4, 53_000),
    ] {
        insert_public_node(
            &vault,
            &root_pk,
            id,
            NodeKind::TurnUser,
            text,
            Some(json!({"session_id": "s-pivot", "turn_index": turn_idx}).to_string()),
            ts,
        );
        vault.upsert_semantic_embedding(id, &e2, model).unwrap();
    }

    // Non-adjacent reversal (`>= 25` chars) at index 4: out of `±1` positional reach from `t0`,
    // must be surfaced as an intra-session semantic neighbor (`is_neighbor: true`).
    insert_public_node(
        &vault,
        &root_pk,
        "pivot-t4",
        NodeKind::TurnUser,
        "actually after benchmarking I completely reversed that earlier architecture call",
        Some(json!({"session_id": "s-pivot", "turn_index": 5}).to_string()),
        54_000,
    );
    vault
        .upsert_semantic_embedding(
            "pivot-t4",
            &unit_vec(&[(0, 0.42), (1, 0.80), (3, 0.42)]),
            model,
        )
        .unwrap();

    // `t_secret`: embed while public so its high-cosine vector sits in `nodes_semantic_vec`,
    // then flip to `Visibility::VaultOnly` so every retrieval and neighbor gate must fail closed.
    insert_public_node(
        &vault,
        &root_pk,
        "pivot-t-secret",
        NodeKind::TurnUser,
        "private heliosphere resonance confession that must stay strictly vault only",
        Some(json!({"session_id": "s-pivot", "turn_index": 6}).to_string()),
        55_000,
    );
    vault
        .upsert_semantic_embedding("pivot-t-secret", &unit_vec(&[(0, 0.8), (1, 0.6)]), model)
        .unwrap();
    vault
        .set_visibility("pivot-t-secret", Visibility::VaultOnly)
        .unwrap();
    assert_eq!(
        vault.effective_visibility("pivot-t-secret").unwrap(),
        Some(Visibility::VaultOnly)
    );

    // 1. `expand_session_neighbors = 1`: surfaces `s-early-seed`, `pivot-t0` (via Rocchio),
    //    and `pivot-t4` (`is_neighbor: true`, via intra-session semantic neighbor) in strict
    //    chronological order, while rejecting `drift-node` and `pivot-t-secret`.
    let with_neighbors = vault
        .query_timeline(TimelineQueryRequest {
            query: "heliosphere resonance".into(),
            until: Some(100_000),
            expand_session_neighbors: Some(1),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert!(!with_neighbors.abstained);
    let ids_1: Vec<&str> = with_neighbors
        .items
        .iter()
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(
        ids_1,
        vec!["s-early-seed", "pivot-t0", "pivot-t1", "pivot-t4"],
        "expected seed + Rocchio t0 + positional t1 + semantic neighbor t4 in chronological order"
    );
    assert!(
        with_neighbors
            .items
            .windows(2)
            .all(|w| w[0].created_at <= w[1].created_at),
        "timeline items must be strictly chronological"
    );
    assert!(!ids_1.contains(&"drift-node"));
    assert!(!ids_1.contains(&"pivot-t-secret"));

    let t0_item = with_neighbors
        .items
        .iter()
        .find(|i| i.id == "pivot-t0")
        .unwrap();
    assert!(!t0_item.is_neighbor);
    assert!(
        (0.35..=0.45).contains(&t0_item.score),
        "pivot-t0 should carry Rocchio discounted score, got {}",
        t0_item.score
    );

    let t4_item = with_neighbors
        .items
        .iter()
        .find(|i| i.id == "pivot-t4")
        .unwrap();
    assert!(
        t4_item.is_neighbor,
        "pivot-t4 must be marked is_neighbor=true"
    );
    assert!(
        t4_item.score >= 0.60,
        "pivot-t4 must carry intra-session semantic rocchio cosine >= 0.60, got {}",
        t4_item.score
    );

    // 2. `expand_session_neighbors = 0`: strictly omits `pivot-t4` and returns zero neighbors.
    let no_neighbors = vault
        .query_timeline(TimelineQueryRequest {
            query: "heliosphere resonance".into(),
            until: Some(100_000),
            expand_session_neighbors: Some(0),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(2),
            ..Default::default()
        })
        .unwrap();
    assert!(!no_neighbors.abstained);
    assert_eq!(no_neighbors.neighbor_count, 0);
    let ids_0: Vec<&str> = no_neighbors
        .items
        .iter()
        .map(|item| item.id.as_str())
        .collect();
    assert_eq!(ids_0, vec!["s-early-seed", "pivot-t0"]);
    assert!(!ids_0.contains(&"pivot-t4"));
    assert!(!ids_0.contains(&"drift-node"));
    assert!(!ids_0.contains(&"pivot-t-secret"));
    assert!(no_neighbors.items.iter().all(|item| !item.is_neighbor));
}

#[test]
fn query_timeline_future_since_abstains_cleanly_and_explicit_since_gt_until_errors() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    insert_public_node(
        &vault,
        &root_pk,
        "past-anchor",
        NodeKind::Block,
        "chronological baseline anchor note",
        None,
        1_000,
    );

    let future_since = now_ms() + 86_400_000;
    let future = vault
        .query_timeline(TimelineQueryRequest {
            query: "chronological baseline".into(),
            since: Some(future_since),
            until: None,
            ..Default::default()
        })
        .unwrap();
    assert!(
        future.abstained,
        "future since with omitted until must abstain cleanly"
    );
    assert!(future.items.is_empty());
    assert_eq!(future.primary_count, 0);
    assert_eq!(future.neighbor_count, 0);
    assert_eq!(future.since, Some(future_since));
    assert!(future.until < future_since);

    let invalid = vault.query_timeline(TimelineQueryRequest {
        query: "chronological baseline".into(),
        since: Some(5_000),
        until: Some(4_000),
        ..Default::default()
    });
    assert!(
        matches!(invalid, Err(StoreError::InvalidInput(_))),
        "explicit since > until must return Err(InvalidInput), got {invalid:?}"
    );
}

#[test]
fn search_field_provenance_role_bm25_sql_pushdown_not_starved() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "test:bot-chronicle")
        .unwrap()
        .pubkey;

    // 300 unrelated filler blocks so total `N > 2 * df("chronicle")` and FTS5 IDF is strictly
    // positive (ensuring the 270 high-TF human nodes genuinely outrank the single-TF bot node
    // in raw BM25, so an unpushed LIMIT 256 would starve the bot node).
    for i in 0..300_i64 {
        let id = format!("filler-prov-{i:03}");
        let content = format!("unrelated background ledger record {i:03} for routine archive");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &content,
            None,
            1_000 + i,
        );
    }

    // 270 Human nodes (> 256 BM25 pool cap) with high BM25 term frequency for "chronicle".
    for i in 0..270_i64 {
        let id = format!("human-chronicle-{i:03}");
        let content = format!("chronicle chronicle chronicle human log {i:03}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &content,
            None,
            2_000 + i,
        );
    }

    // 1 readable Bot node with lower term frequency + longer text.
    insert_public_node(
        &vault,
        &bot_pk,
        "bot-chronicle-readable",
        NodeKind::Block,
        "automated synthesis mentioning chronicle once among lengthy diagnostic telemetry commentary and archival notes",
        None,
        3_000,
    );

    // 1 VaultOnly Bot node that must never surface.
    vault
        .insert_node(NewNode {
            id: "bot-chronicle-secret".into(),
            kind: NodeKind::Block,
            author_pubkey: bot_pk,
            parent_id: None,
            span: None,
            content: "chronicle chronicle secret vault only bot note".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 3_001,
        })
        .unwrap();

    let res = vault
        .search_field_with_options(SearchFieldExtendedRequest {
            query: "chronicle".into(),
            provenance_role: Some("bot".into()),
            min_score: Some(0.01),
            limit: Some(5),
            ..Default::default()
        })
        .unwrap();

    assert!(!res.abstained, "bot-filtered query must not abstain");
    assert_eq!(res.items.len(), 1, "expected only the readable bot node");
    assert_eq!(res.items[0].node.id, "bot-chronicle-readable");
    assert!(
        res.items[0].routes.iter().any(|r| r.route == "bm25"),
        "readable bot node must be found via pushed-down bm25 route: {:?}",
        res.items[0].routes
    );
    assert!(
        !res.items
            .iter()
            .any(|h| h.node.id == "bot-chronicle-secret"),
        "vault_only bot node must be excluded"
    );
}

#[test]
fn idf_bm25_has_zero_existence_oracle_for_private_and_future_nodes() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let as_of = 10_000_i64;

    // Seed >= 64 readable nodes at <= as_of (70 total) so the 2-tier IDF BM25 path activates:
    // - Readable doc `D` contains rare readable term `R = "kestrelian"` (df=2) and common term
    //   `C = "telemetry"` (df=35), with longer text so Tier-2 AND boost measurably lifts its
    //   score and rank.
    insert_public_node(
        &vault,
        &root_pk,
        "readable-doc-d",
        NodeKind::Block,
        "Comprehensive synthesis discussing kestrelian calibration alongside baseline telemetry verification procedures, archival stability analyses, and extended diagnostic instrumentation across multi-stage workflows",
        None,
        1_000,
    );
    // Second readable doc containing `R` (so readable `df("kestrelian") == 2`).
    insert_public_node(
        &vault,
        &root_pk,
        "readable-doc-r2",
        NodeKind::Block,
        "Auxiliary architecture memo referencing kestrelian alignment notes for archival records",
        None,
        1_001,
    );
    // 34 short readable docs containing `C` (so readable `df("telemetry") == 35`).
    for i in 0..34_i64 {
        insert_public_node(
            &vault,
            &root_pk,
            &format!("common-c-{i:02}"),
            NodeKind::Block,
            &format!("telemetry log {i:02}"),
            None,
            1_100 + i,
        );
    }
    // 34 unrelated readable fillers (total readable at <= as_of = 70 >= 64).
    for i in 0..34_i64 {
        insert_public_node(
            &vault,
            &root_pk,
            &format!("filler-oracle-{i:02}"),
            NodeKind::Block,
            &format!("unrelated coastal warehouse manifest entry {i:02}"),
            None,
            1_200 + i,
        );
    }

    // 1. VaultOnly node containing a distinct secret token.
    vault
        .insert_node(NewNode {
            id: "hidden-vault-only".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "secret_vault_only_oracle_alpha confidential diary note".into(),
            visibility: Visibility::VaultOnly,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 2_000,
        })
        .unwrap();

    // 2. Off-the-record node containing a distinct secret token.
    insert_public_node(
        &vault,
        &root_pk,
        "hidden-otr",
        NodeKind::Block,
        "secret_otr_oracle_beta private off the record scratch",
        None,
        2_001,
    );
    vault
        .set_off_the_record(SetOffTheRecordRequest {
            doc_id: "hidden-otr".into(),
            enabled: true,
        })
        .unwrap();

    // 3. Shredded node containing a distinct secret token.
    insert_public_node(
        &vault,
        &root_pk,
        "hidden-shredded",
        NodeKind::Block,
        "secret_shredded_oracle_gamma shredded scratchpad draft",
        None,
        2_002,
    );
    vault
        .shred_scratchpad(ShredScratchpadRequest {
            doc_id: "hidden-shredded".into(),
        })
        .unwrap();

    // 4. Pruned node (public visibility, hidden strictly via `local_meta_json.ui_state = "pruned"`).
    insert_public_node(
        &vault,
        &root_pk,
        "hidden-pruned",
        NodeKind::Block,
        "secret_pruned_oracle_delta discarded pruned draft",
        None,
        2_003,
    );
    vault
        .update_local_meta("hidden-pruned", json!({ "ui_state": "pruned" }))
        .unwrap();

    // 5. Post-`as_of` future node (public & readable later, strictly hidden at `as_of`).
    insert_public_node(
        &vault,
        &root_pk,
        "hidden-future",
        NodeKind::Block,
        "secret_future_oracle_epsilon upcoming unpublished milestone",
        None,
        as_of + 5_000,
    );

    let zero_vec = vec![0.0_f32; EMBEDDING_DIM];
    let run_query = |token: &str| {
        vault
            .search_field(SearchFieldRequest {
                query: format!("{token} kestrelian telemetry"),
                as_of: Some(as_of),
                min_score: Some(0.01),
                limit: Some(15),
                query_embedding: Some(zero_vec.clone()),
                ..Default::default()
            })
            .unwrap()
    };

    let baseline = run_query("totally_absent_xyz");
    assert!(!baseline.abstained, "baseline query must not abstain");
    assert_eq!(
        baseline.items[0].node.id, "readable-doc-d",
        "Tier-2 IDF AND boost must rank readable doc D first in baseline"
    );

    let hidden_ids = [
        "hidden-vault-only",
        "hidden-otr",
        "hidden-shredded",
        "hidden-pruned",
        "hidden-future",
    ];
    for (class_label, secret_token) in [
        ("vault_only", "secret_vault_only_oracle_alpha"),
        ("off_the_record", "secret_otr_oracle_beta"),
        ("shredded", "secret_shredded_oracle_gamma"),
        ("pruned", "secret_pruned_oracle_delta"),
        ("post_as_of_future", "secret_future_oracle_epsilon"),
    ] {
        let res = run_query(secret_token);
        assert_eq!(
            res.abstained, baseline.abstained,
            "{class_label}: abstained flag differed from absent-token baseline"
        );
        assert_eq!(
            res.candidate_count, baseline.candidate_count,
            "{class_label}: candidate_count differed from absent-token baseline"
        );
        assert_eq!(
            res.items.len(),
            baseline.items.len(),
            "{class_label}: result length differed from absent-token baseline"
        );
        for (idx, (got, want)) in res.items.iter().zip(baseline.items.iter()).enumerate() {
            assert!(
                !hidden_ids.contains(&got.node.id.as_str()),
                "{class_label}: hidden node `{}` leaked into results",
                got.node.id
            );
            assert_eq!(
                got.node.id, want.node.id,
                "{class_label}: rank {idx} node id differed ({} vs {})",
                got.node.id, want.node.id
            );
            assert_eq!(
                got.score.to_bits(),
                want.score.to_bits(),
                "{class_label}: rank {idx} score differed bit-for-bit ({} vs {})",
                got.score,
                want.score
            );
            assert_eq!(
                got.confidence.to_bits(),
                want.confidence.to_bits(),
                "{class_label}: rank {idx} confidence differed bit-for-bit ({} vs {})",
                got.confidence,
                want.confidence
            );
            assert_eq!(
                got.routes.len(),
                want.routes.len(),
                "{class_label}: rank {idx} route count differed"
            );
            for (gr, wr) in got.routes.iter().zip(want.routes.iter()) {
                assert_eq!(
                    gr.route, wr.route,
                    "{class_label}: rank {idx} route differed"
                );
                assert_eq!(
                    gr.rank, wr.rank,
                    "{class_label}: rank {idx} route rank differed"
                );
                assert_eq!(
                    gr.similarity.to_bits(),
                    wr.similarity.to_bits(),
                    "{class_label}: rank {idx} route similarity differed bit-for-bit"
                );
            }
        }
    }
}

#[test]
fn query_timeline_rocchio_minority_provenance_role_not_starved() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let bot_pk = vault
        .ensure_derived_actor(AuthorRole::Bot, "test:bot-rocchio-minority")
        .unwrap()
        .pubkey;
    let model = "test-embed-384";
    vault.set_query_embedder(Some(Arc::new(AxisZeroEmbedder)), false);

    // Unrelated fillers so FTS5 IDF stays strictly positive.
    for i in 0..15_i64 {
        insert_public_node(
            &vault,
            &root_pk,
            &format!("filler-bot-rocchio-{i:02}"),
            NodeKind::Block,
            &format!("routine warehouse ledger entry {i:02}"),
            None,
            1_000 + i,
        );
    }

    // 4 direct Bot hits filling `limit = 4` (BM25 + vector cosine ~0.75 -> high RRF > 0.55)
    // so `bot-rocchio-target` (vector-only, rank 5, RRF ~0.19) is NOT in direct `primary_hits`
    // and can ONLY be surfaced via Rocchio expansion.
    for i in 0..4_i64 {
        let id = format!("bot-direct-{i}");
        insert_public_node(
            &vault,
            &bot_pk,
            &id,
            NodeKind::Block,
            &format!("astrolabe orbital roadmap synthesis {i}"),
            Some(json!({"source_ref": format!("bot:direct-{i}.md")}).to_string()),
            10_000 + i * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &unit_vec(&[(0, 0.75), (1, 0.66)]), model)
            .unwrap();
    }

    // 25 higher-Rocchio Human nodes (`rocchio_cos ~ 0.9999 > bot-rocchio-target ~ 0.698`,
    // exceeding `fetch_limit = 16`): without `provenance_role` pushdown inside
    // `rocchio_expand_semantic_candidates_in_conn`, these 25 Human nodes would completely fill
    // the truncated Rocchio pool and starve the Bot block.
    for i in 0..25_i64 {
        let id = format!("human-competitor-{i:02}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::TurnUser,
            &format!("general human planning discussion note {i:02}"),
            Some(
                json!({"session_id": format!("sess-human-comp-{i:02}"), "turn_index": 1})
                    .to_string(),
            ),
            20_000 + i,
        );
        vault
            .upsert_semantic_embedding(&id, &unit_vec(&[(0, 0.93), (1, 0.36)]), model)
            .unwrap();
    }

    // 1 readable Bot block with zero lexical overlap and lower Rocchio cosine (~0.698 >= 0.55,
    // query_cos = 0.40 >= 0.35): must survive `provenance_role = "bot"` pushdown and enter the
    // timeline via a reserved Rocchio slot.
    insert_public_node(
        &vault,
        &bot_pk,
        "bot-rocchio-target",
        NodeKind::Block,
        "long-term engineering milestone blueprint covering phased deployment",
        Some(json!({"source_ref": "bot:roadmap-blueprint.md"}).to_string()),
        30_000,
    );
    vault
        .upsert_semantic_embedding(
            "bot-rocchio-target",
            &unit_vec(&[(0, 0.40), (1, 0.9165)]),
            model,
        )
        .unwrap();

    // 1 VaultOnly Bot block with higher Rocchio cosine: must remain strictly excluded.
    insert_public_node(
        &vault,
        &bot_pk,
        "bot-rocchio-secret",
        NodeKind::Block,
        "confidential vault only engineering blueprint",
        Some(json!({"source_ref": "bot:secret-blueprint.md"}).to_string()),
        31_000,
    );
    vault
        .upsert_semantic_embedding(
            "bot-rocchio-secret",
            &unit_vec(&[(0, 0.93), (1, 0.36)]),
            model,
        )
        .unwrap();
    vault
        .set_visibility("bot-rocchio-secret", Visibility::VaultOnly)
        .unwrap();

    let res = vault
        .query_timeline(TimelineQueryRequest {
            query: "astrolabe orbital".into(),
            until: Some(100_000),
            provenance_role: Some("bot".into()),
            expand_session_neighbors: Some(0),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(4),
            ..Default::default()
        })
        .unwrap();

    assert!(!res.abstained, "bot timeline query must not abstain");
    let ids: Vec<&str> = res.items.iter().map(|i| i.id.as_str()).collect();
    assert!(
        ids.contains(&"bot-rocchio-target"),
        "Rocchio-matched bot block must not be starved by 25 higher-Rocchio human nodes: {ids:?}"
    );
    assert!(
        !ids.contains(&"bot-rocchio-secret"),
        "vault_only bot block must never leak: {ids:?}"
    );
    assert!(
        res.items.iter().all(|i| i.provenance_role == "bot"),
        "all returned timeline items must honor provenance_role=bot: {ids:?}"
    );
    let target = res
        .items
        .iter()
        .find(|i| i.id == "bot-rocchio-target")
        .unwrap();
    assert!(!target.is_neighbor);
    assert!(
        (0.30..=0.45).contains(&target.score),
        "bot-rocchio-target should carry discounted Rocchio score (not direct RRF ~0.19), got {}",
        target.score
    );
}

#[test]
fn query_timeline_caps_single_doc_blocks_reserves_novel_rocchio_slots_and_dedups_sem_neighbors() {
    let vault = mem_vault();
    let root_pk = vault.root_actor().unwrap().pubkey;
    let model = "test-embed-384";
    vault.set_query_embedder(Some(Arc::new(AxisZeroEmbedder)), false);

    // Unrelated fillers so FTS5 IDF stays positive.
    for i in 0..15_i64 {
        insert_public_node(
            &vault,
            &root_pk,
            &format!("filler-cap-{i:02}"),
            NodeKind::Block,
            &format!("archival shipping receipt entry {i:02}"),
            None,
            1_000 + i,
        );
    }

    // 5 distinct high-BM25 chunks from ONE Obsidian file: when `dedup == true`, at most 2 may
    // occupy direct timeline slots so single-document chunk flooding cannot starve distinct turns.
    for i in 0..5_i64 {
        let id = format!("helical-doc-chunk-{i}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &format!("helical gauge helical gauge section {i} detailing rotary coupling geometry"),
            Some(json!({"source_ref": "obsidian:/vault/Helical-M-RoPE.md"}).to_string()),
            10_000 + i * 100,
        );
        vault
            .upsert_semantic_embedding(&id, &unit_vec(&[(0, 0.75), (1, 0.66)]), model)
            .unwrap();
    }

    // 6 distinct direct TurnUser sessions with high RRF (> 0.55) that previously starved all
    // Rocchio hits (`discounted <= 0.45`) in score competition.
    for i in 0..6_i64 {
        let id = format!("direct-turn-{i}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::TurnUser,
            &format!("evaluating helical gauge stability experiment run {i}"),
            Some(json!({"session_id": format!("sess-direct-{i}"), "turn_index": 1}).to_string()),
            20_000 + i * 1_000,
        );
        vault
            .upsert_semantic_embedding(&id, &unit_vec(&[(0, 0.72), (1, 0.69)]), model)
            .unwrap();
    }

    // 3 higher-Rocchio blocks from the ALREADY-FLOODED Obsidian doc (`rocchio_cos ~ 0.78`):
    // must be blocked from exceeding the 2-block-per-doc cap during Rocchio merge.
    for i in 0..3_i64 {
        let id = format!("helical-rocchio-extra-{i}");
        insert_public_node(
            &vault,
            &root_pk,
            &id,
            NodeKind::Block,
            &format!(
                "appendix {i} on modular phased oscillatory projections without lexical overlap"
            ),
            Some(json!({"source_ref": "obsidian:/vault/Helical-M-RoPE.md"}).to_string()),
            30_000 + i * 100,
        );
        vault
            .upsert_semantic_embedding(&id, &unit_vec(&[(0, 0.50), (1, 0.866)]), model)
            .unwrap();
    }

    // Novel-scope Rocchio TurnUser session (zero lexical overlap with "helical gauge"), plus:
    // - 2 short filler turns separating later turns from positional ±1 reach
    // - 1 verbatim repeat > 120s later (300s apart) with high cosine that must NOT consume the
    //   intra-session semantic neighbor slot
    // - 1 distinct reversal turn that MUST win the intra-session semantic neighbor slot.
    let alt_text = "switching architecture toward modular phased oscillators";
    insert_public_node(
        &vault,
        &root_pk,
        "rocchio-novel-session",
        NodeKind::TurnUser,
        alt_text,
        Some(json!({"session_id": "sess-alt-vocab", "turn_index": 1}).to_string()),
        50_000,
    );
    vault
        .upsert_semantic_embedding(
            "rocchio-novel-session",
            &unit_vec(&[(0, 0.44), (1, 0.898)]),
            model,
        )
        .unwrap();

    let e2 = unit_vec(&[(2, 1.0)]);
    for (id, text, turn_idx, ts) in [
        ("alt-filler-1", "ok checking", 2_i64, 51_000_i64),
        ("alt-filler-2", "let us continue", 3, 52_000),
    ] {
        insert_public_node(
            &vault,
            &root_pk,
            id,
            NodeKind::TurnUser,
            text,
            Some(json!({"session_id": "sess-alt-vocab", "turn_index": turn_idx}).to_string()),
            ts,
        );
        vault.upsert_semantic_embedding(id, &e2, model).unwrap();
    }

    insert_public_node(
        &vault,
        &root_pk,
        "rocchio-novel-session-repeat",
        NodeKind::TurnUser,
        alt_text,
        Some(json!({"session_id": "sess-alt-vocab", "turn_index": 4}).to_string()),
        350_000,
    );
    vault
        .upsert_semantic_embedding(
            "rocchio-novel-session-repeat",
            &unit_vec(&[(0, 0.43), (1, 0.903)]),
            model,
        )
        .unwrap();

    insert_public_node(
        &vault,
        &root_pk,
        "rocchio-novel-session-reversal",
        NodeKind::TurnUser,
        "actually after running ablations we abandoned modular phased oscillators",
        Some(json!({"session_id": "sess-alt-vocab", "turn_index": 5}).to_string()),
        360_000,
    );
    vault
        .upsert_semantic_embedding(
            "rocchio-novel-session-reversal",
            &unit_vec(&[(0, 0.42), (1, 0.80), (3, 0.42)]),
            model,
        )
        .unwrap();

    // Novel-scope Rocchio synthesis Block from a distinct document.
    insert_public_node(
        &vault,
        &root_pk,
        "rocchio-novel-doc",
        NodeKind::Block,
        "strategic synthesis comparing phased oscillator roadmaps and deployment phases",
        Some(json!({"source_ref": "obsidian:/vault/Roadmap-Synthesis.md"}).to_string()),
        60_000,
    );
    vault
        .upsert_semantic_embedding(
            "rocchio-novel-doc",
            &unit_vec(&[(0, 0.40), (1, 0.9165)]),
            model,
        )
        .unwrap();

    let res = vault
        .query_timeline(TimelineQueryRequest {
            query: "helical gauge".into(),
            until: Some(400_000),
            expand_session_neighbors: Some(1),
            dedup: Some(true),
            min_score: Some(0.05),
            limit: Some(8),
            ..Default::default()
        })
        .unwrap();

    assert!(!res.abstained);
    assert_eq!(
        res.primary_count, 8,
        "expected 6 direct + 2 reserved Rocchio primary hits"
    );

    let primary_ids: Vec<&str> = res
        .items
        .iter()
        .filter(|i| !i.is_neighbor)
        .map(|i| i.id.as_str())
        .collect();
    let helical_doc_count = primary_ids
        .iter()
        .filter(|id| {
            id.starts_with("helical-doc-chunk-") || id.starts_with("helical-rocchio-extra-")
        })
        .count();
    assert_eq!(
        helical_doc_count, 2,
        "single root doc must be capped at <= 2 blocks across direct + Rocchio hits: {primary_ids:?}"
    );
    let direct_turn_count = primary_ids
        .iter()
        .filter(|id| id.starts_with("direct-turn-"))
        .count();
    assert_eq!(
        direct_turn_count, 4,
        "capping flooded doc chunks must preserve >= 75% direct slots (2 doc + 4 distinct turns): {primary_ids:?}"
    );
    assert!(
        primary_ids.contains(&"rocchio-novel-session"),
        "dedicated Rocchio slot must surface novel-vocab session despite high-RRF direct tail: {primary_ids:?}"
    );
    assert!(
        primary_ids.contains(&"rocchio-novel-doc"),
        "dedicated Rocchio slot must surface novel synthesis doc ahead of flooded doc blocks: {primary_ids:?}"
    );

    let all_ids: Vec<&str> = res.items.iter().map(|i| i.id.as_str()).collect();
    assert!(
        !all_ids.contains(&"rocchio-novel-session-repeat"),
        "verbatim same-session repeat (>120s apart) must not consume intra-session semantic neighbor slot: {all_ids:?}"
    );
    let reversal = res
        .items
        .iter()
        .find(|i| i.id == "rocchio-novel-session-reversal")
        .expect("distinct intra-session semantic neighbor reversal must be surfaced");
    assert!(reversal.is_neighbor);
    assert!(reversal.score >= 0.50);
}
