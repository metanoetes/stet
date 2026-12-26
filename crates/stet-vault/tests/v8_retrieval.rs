//! Stage 1 retrieval gate: three-way RRF, sqlite-vec, PPR, abstention, subgraphs and DAGs.

use stet_vault::store::Key;
use stet_vault::v8::embedding::{hash_embedding_384, EMBEDDING_DIM};
use stet_vault::v8::retrieval::{SearchFieldRequest, WalkArrowsRequest, VECTOR_MIN_SIMILARITY};
use stet_vault::v8::{
    ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewArrowWitness, NewNode, NodeKind,
    RootEntropy, Vault, Visibility,
};

const KEY: [u8; 32] = [0x55; 32];
const ENTROPY: [u8; 32] = [0x09; 32];

fn vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open v8 memory vault")
}

fn root(vault: &Vault) -> String {
    vault.root_actor().expect("root actor").pubkey
}

fn add_node(
    vault: &Vault,
    id: &str,
    content: &str,
    kind: NodeKind,
    visibility: Visibility,
    parent: Option<&str>,
    at: i64,
) -> String {
    vault
        .insert_node(NewNode {
            id: id.into(),
            kind,
            author_pubkey: root(vault),
            parent_id: parent.map(Into::into),
            span: None,
            content: content.into(),
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: at,
        })
        .expect("insert node");
    id.to_string()
}

#[allow(clippy::too_many_arguments)]
fn add_arrow(
    vault: &Vault,
    id: &str,
    source: &str,
    target: &str,
    role: ArrowRole,
    arrow_type: ArrowType,
    status: ArrowStatus,
    valid_from: i64,
    valid_until: Option<i64>,
) -> String {
    vault
        .insert_arrow(NewArrow {
            id: id.into(),
            source_id: source.into(),
            target_id: target.into(),
            role,
            arrow_type,
            author_pubkey: root(vault),
            status,
            rationale: Some("test relation".into()),
            meta_json: None,
            valid_from,
            valid_until,
            created_at: valid_from,
        })
        .expect("insert arrow");
    id.to_string()
}

#[test]
fn search_fuses_text_vector_and_meme_routes_and_abstains_on_empty() {
    let vault = vault();
    add_node(
        &vault,
        "text-node",
        "alpha beta gamma",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "vector-node",
        "completely different payload",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_001,
    );
    add_node(
        &vault,
        "meme-node",
        "quantum",
        NodeKind::Meme,
        Visibility::Public,
        None,
        1_002,
    );
    add_node(
        &vault,
        "tagged-node",
        "plain prose without the keyword",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_003,
    );
    add_arrow(
        &vault,
        "tag-arrow",
        "tagged-node",
        "meme-node",
        ArrowRole::Associative,
        ArrowType::TaggedWith,
        ArrowStatus::Canon,
        1_000,
        None,
    );

    // No embeddings yet: FTS and meme tag routes still work.
    let text = vault
        .search_field(SearchFieldRequest {
            query: "alpha".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(!text.abstained);
    assert_eq!(text.items[0].node.id, "text-node");
    assert!(text.items[0]
        .routes
        .iter()
        .any(|route| route.route == "bm25"));

    let tagged = vault
        .search_field(SearchFieldRequest {
            query: "quantum".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    let meme_hit = tagged
        .items
        .iter()
        .find(|hit| hit.node.id == "tagged-node")
        .expect("meme tag route should recall the tagged content node");
    assert!(meme_hit.routes.iter().any(|route| route.route == "meme"));

    // A vector close to vector-node's own text must surface the vector route even when the query
    // has no lexical FTS hit for that node.
    let vector_target = "completely different payload";
    vault
        .upsert_embedding("vector-node", &hash_embedding_384(vector_target))
        .unwrap();
    let vector = vault
        .search_field(SearchFieldRequest {
            query: "completely different payload".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: Some(hash_embedding_384(vector_target).to_vec()),
        })
        .unwrap();
    let vector_hit = vector
        .items
        .iter()
        .find(|hit| hit.node.id == "vector-node")
        .expect("vector candidate");
    assert!(vector_hit
        .routes
        .iter()
        .any(|route| route.route == "vector"));

    let empty = vault
        .search_field(SearchFieldRequest {
            query: "zzzxxyyzz".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.95),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(empty.abstained);
    assert!(empty.items.is_empty());
}

#[test]
fn search_honours_kind_as_of_limit_visibility_and_pruned_nodes() {
    let vault = vault();
    add_node(
        &vault,
        "early",
        "needle early",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "late",
        "needle late",
        NodeKind::Block,
        Visibility::Public,
        None,
        2_000,
    );
    add_node(
        &vault,
        "secret",
        "needle secret",
        NodeKind::Block,
        Visibility::VaultOnly,
        None,
        1_000,
    );
    add_node(
        &vault,
        "secret-child",
        "needle secret child",
        NodeKind::Block,
        Visibility::Public,
        Some("secret"),
        1_001,
    );
    for index in 0..6 {
        add_node(
            &vault,
            &format!("filler-{index}"),
            "unrelated filler prose",
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }
    vault
        .insert_node(NewNode {
            id: "pruned".into(),
            kind: NodeKind::Block,
            author_pubkey: root(&vault),
            parent_id: None,
            span: None,
            content: "needle pruned".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: Some(r#"{"ui_state":"pruned"}"#.into()),
            created_at: 1_000,
        })
        .unwrap();

    let early = vault
        .search_field(SearchFieldRequest {
            query: "needle".into(),
            kinds: None,
            as_of: Some(1_500),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(early.items[0].node.id, "early");
    assert!(!early.items.iter().any(|hit| hit.node.id == "late"));
    assert!(!early.items.iter().any(|hit| hit.node.id == "secret"));
    assert!(!early.items.iter().any(|hit| hit.node.id == "secret-child"));
    assert!(!early.items.iter().any(|hit| hit.node.id == "pruned"));

    let blocks = vault
        .search_field(SearchFieldRequest {
            query: "needle".into(),
            kinds: Some(vec![NodeKind::Meme]),
            as_of: Some(3_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(blocks.abstained);

    let capped = vault
        .search_field(SearchFieldRequest {
            query: "needle".into(),
            kinds: None,
            as_of: Some(3_000),
            min_score: Some(0.01),
            limit: Some(1),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(capped.items.len(), 1);
}

#[test]
fn walk_ppr_is_bi_temporal_filtered_and_uses_witness_provenance() {
    let vault = vault();
    for (id, text, at) in [
        ("a", "seed", 1_000),
        ("b", "middle", 1_001),
        ("c", "leaf", 1_002),
        ("d", "other", 1_003),
    ] {
        add_node(
            &vault,
            id,
            text,
            NodeKind::Block,
            Visibility::Public,
            None,
            at,
        );
    }
    add_arrow(
        &vault,
        "e1",
        "a",
        "b",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    add_arrow(
        &vault,
        "e2",
        "b",
        "c",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    add_arrow(
        &vault,
        "e3",
        "b",
        "d",
        ArrowRole::Associative,
        ArrowType::Contradicts,
        ArrowStatus::Pruned,
        1_000,
        None,
    );
    // This canon arrow is outside the valid window at the old query time.
    add_arrow(
        &vault,
        "e4",
        "a",
        "d",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        2_000,
        Some(3_000),
    );
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "a".into(),
            arrow_id: "e1".into(),
            survived: true,
            session_day: "2026-12-22".into(),
            created_at: 1_100,
        })
        .unwrap();

    let result = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["a".into()],
            roles: None,
            types: None,
            lens: None,
            as_of: Some(1_500),
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    assert!(!result.abstained);
    let a = result.nodes.iter().find(|n| n.node.id == "a").unwrap();
    let b = result.nodes.iter().find(|n| n.node.id == "b").unwrap();
    assert!(a.score > 0.0);
    let c = result.nodes.iter().find(|n| n.node.id == "c").unwrap();
    assert!(b.score > c.score);
    assert_eq!(b.path.node_ids, vec!["a", "b"]);
    assert_eq!(b.path.arrow_ids, vec!["e1"]);
    assert!(!result.nodes.iter().any(|n| n.node.id == "d"));
    assert!(result.arrows.iter().any(|arrow| arrow.id == "e1"));
    assert!(result.arrows.iter().any(|arrow| arrow.id == "e2"));
    assert!(!result.arrows.iter().any(|arrow| arrow.id == "e3"));
    assert!(!result.arrows.iter().any(|arrow| arrow.id == "e4"));
    assert!(result
        .witnesses
        .iter()
        .any(|witness| witness.arrow_id == "e1" && witness.session_day == "2026-12-22"));

    let old = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["a".into()],
            roles: None,
            types: None,
            lens: None,
            as_of: Some(2_500),
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    assert!(old.nodes.iter().any(|n| n.node.id == "d"));

    let dropped = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["missing".into()],
            roles: None,
            types: None,
            lens: None,
            as_of: Some(1_500),
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    assert!(dropped.abstained);
    assert_eq!(dropped.dropped_seeds, 1);

    let filtered = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["a".into()],
            roles: Some(vec![ArrowRole::Causal]),
            types: None,
            lens: None,
            as_of: Some(1_500),
            min_score: Some(0.001),
            limit: Some(20),
        })
        .unwrap();
    assert_eq!(filtered.nodes.len(), 1);
    assert_eq!(filtered.nodes[0].node.id, "a");
    assert!(filtered.arrows.is_empty());
}

#[test]
fn node_subgraph_returns_local_arrows_and_witnesses() {
    let vault = vault();
    for id in ["a", "b"] {
        add_node(
            &vault,
            id,
            &format!("body {id}"),
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }
    add_node(
        &vault,
        "secret",
        "hidden body",
        NodeKind::Block,
        Visibility::VaultOnly,
        None,
        1_000,
    );
    add_arrow(
        &vault,
        "e1",
        "a",
        "b",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    add_arrow(
        &vault,
        "e-hidden",
        "a",
        "secret",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "a".into(),
            arrow_id: "e1".into(),
            survived: true,
            session_day: "2026-12-22".into(),
            created_at: 1_100,
        })
        .unwrap();
    let graph = vault.get_node_subgraph("a").unwrap().unwrap();
    assert_eq!(graph.node.id, "a");
    assert_eq!(graph.arrows.len(), 1);
    assert_eq!(graph.arrows[0].arrow.id, "e1");
    assert_eq!(graph.arrows[0].direction, "out");
    assert_eq!(graph.session_days, vec!["2026-12-22"]);
    assert!(vault.get_node_subgraph("missing").unwrap().is_none());
}

#[test]
fn causal_dag_rejects_cycles_but_associative_cycles_are_legal() {
    let vault = vault();
    for id in ["a", "b", "c"] {
        add_node(
            &vault,
            id,
            id,
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }
    add_arrow(
        &vault,
        "c1",
        "a",
        "b",
        ArrowRole::Causal,
        ArrowType::RepliesTo,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    let cycle = vault.insert_arrow(NewArrow {
        id: "c2".into(),
        source_id: "b".into(),
        target_id: "a".into(),
        role: ArrowRole::Causal,
        arrow_type: ArrowType::RepliesTo,
        author_pubkey: root(&vault),
        status: ArrowStatus::Canon,
        rationale: None,
        meta_json: None,
        valid_from: 1_000,
        valid_until: None,
        created_at: 1_000,
    });
    assert!(cycle.is_err(), "causal cycle must be rejected");

    add_arrow(
        &vault,
        "a1",
        "a",
        "b",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    add_arrow(
        &vault,
        "a2",
        "b",
        "a",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    assert_eq!(vault.list_arrows().unwrap().len(), 3);
}

#[test]
fn arrow_to_arrow_endpoints_are_supported_and_validated() {
    let vault = vault();
    for id in ["a", "b"] {
        add_node(
            &vault,
            id,
            id,
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }
    add_arrow(
        &vault,
        "meta",
        "a",
        "b",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    add_arrow(
        &vault,
        "about-meta",
        "meta",
        "b",
        ArrowRole::Associative,
        ArrowType::Supports,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    let dangling = vault.insert_arrow(NewArrow {
        id: "bad".into(),
        source_id: "nope".into(),
        target_id: "a".into(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Supports,
        author_pubkey: root(&vault),
        status: ArrowStatus::Canon,
        rationale: None,
        meta_json: None,
        valid_from: 1_000,
        valid_until: None,
        created_at: 1_000,
    });
    assert!(dangling.is_err());
}

#[test]
fn derived_bot_can_only_propose() {
    let vault = vault();
    add_node(
        &vault,
        "a",
        "a",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "b",
        "b",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "probe")
        .expect("bot");
    let canon = vault.insert_arrow(NewArrow {
        id: "bot-canon".into(),
        source_id: "a".into(),
        target_id: "b".into(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Supports,
        author_pubkey: bot.pubkey.clone(),
        status: ArrowStatus::Canon,
        rationale: None,
        meta_json: None,
        valid_from: 1_000,
        valid_until: None,
        created_at: 1_000,
    });
    assert!(canon.is_err());
    let proposed = vault.insert_arrow(NewArrow {
        id: "bot-proposed".into(),
        source_id: "a".into(),
        target_id: "b".into(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Supports,
        author_pubkey: bot.pubkey.clone(),
        status: ArrowStatus::Proposed,
        rationale: None,
        meta_json: None,
        valid_from: 1_000,
        valid_until: None,
        created_at: 1_000,
    });
    assert!(proposed.is_ok());
}

#[test]
fn vault_only_witnesses_are_not_leaked_by_walk_or_subgraph() {
    let vault = vault();
    for (id, visibility) in [
        ("seed", Visibility::Public),
        ("target", Visibility::Public),
        ("hidden", Visibility::VaultOnly),
    ] {
        add_node(&vault, id, id, NodeKind::Block, visibility, None, 1_000);
    }
    add_arrow(
        &vault,
        "a",
        "seed",
        "target",
        ArrowRole::Structural,
        ArrowType::Contains,
        ArrowStatus::Canon,
        1_000,
        None,
    );
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "hidden".into(),
            arrow_id: "a".into(),
            survived: true,
            session_day: "2026-12-22".into(),
            created_at: 1_000,
        })
        .unwrap();

    let walked = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["seed".into()],
            roles: None,
            types: None,
            lens: None,
            as_of: Some(2_000),
            min_score: Some(0.0),
            limit: Some(10),
        })
        .unwrap();
    assert!(walked
        .witnesses
        .iter()
        .all(|w| w.content_node_id != "hidden"));

    let subgraph = vault.get_node_subgraph("seed").unwrap().unwrap();
    assert!(subgraph
        .arrows
        .iter()
        .all(|a| a.witnesses.iter().all(|w| w.content_node_id != "hidden")));
    assert!(!subgraph.session_days.iter().any(|day| day == "2026-12-22"));
}

#[test]
fn canonized_supersedes_retires_the_targets_outgoing_arrows_at_its_valid_from() {
    let vault = vault();
    for id in ["new-claim", "old-claim", "older-fact"] {
        add_node(
            &vault,
            id,
            id,
            NodeKind::Block,
            Visibility::Public,
            None,
            100,
        );
    }
    add_arrow(
        &vault,
        "old-outgoing",
        "old-claim",
        "older-fact",
        ArrowRole::Structural,
        ArrowType::Contains,
        ArrowStatus::Canon,
        100,
        None,
    );
    add_arrow(
        &vault,
        "replacement",
        "new-claim",
        "old-claim",
        ArrowRole::Associative,
        ArrowType::Supersedes,
        ArrowStatus::Canon,
        200,
        None,
    );
    assert_eq!(
        vault.arrow("old-outgoing").unwrap().unwrap().valid_until,
        Some(200)
    );
    let after = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["old-claim".into()],
            roles: None,
            types: Some(vec![ArrowType::Contains]),
            lens: None,
            as_of: Some(250),
            min_score: Some(0.0),
            limit: Some(10),
        })
        .unwrap();
    assert!(after.nodes.iter().all(|n| n.node.id != "older-fact"));
}

// ---- vector route: auto-population and the cosine gate -------------------------------------

/// A `search_field` request with the production defaults (floor 0.20, limit 10).
fn lexical_search(
    vault: &Vault,
    query: &str,
    min_score: Option<f64>,
) -> stet_vault::v8::retrieval::SearchFieldResult {
    vault
        .search_field(SearchFieldRequest {
            query: query.into(),
            kinds: None,
            as_of: Some(3_000),
            min_score,
            limit: None,
            query_embedding: None,
        })
        .unwrap()
}

fn route_similarity(hit: &stet_vault::v8::retrieval::SearchHit, route: &str) -> Option<f64> {
    hit.routes
        .iter()
        .find(|rank| rank.route == route)
        .map(|rank| rank.similarity)
}

#[test]
fn fresh_nodes_reach_the_vector_route_without_a_manual_upsert() {
    let vault = vault();
    add_node(
        &vault,
        "visible",
        "alpha visible content",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "secret",
        "alpha private content",
        NodeKind::Block,
        Visibility::VaultOnly,
        None,
        1_001,
    );
    for index in 0..6 {
        add_node(
            &vault,
            &format!("filler-{index}"),
            "unrelated filler text",
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }

    // No `upsert_embedding` call anywhere: the first search indexes the nodes itself and the
    // lexical match is then also a vector hit, with the true cosine as its similarity.
    let result = lexical_search(&vault, "alpha", None);
    assert_eq!(result.min_score, 0.20, "production floor");
    let ids: Vec<&str> = result
        .items
        .iter()
        .map(|hit| hit.node.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec!["visible"],
        "only the lexical/vector match clears the floor"
    );
    let similarity = route_similarity(&result.items[0], "vector").expect("vector route");
    assert!(
        (VECTOR_MIN_SIMILARITY..1.0).contains(&similarity),
        "{similarity}"
    );

    // The second search is served from the populated index and agrees.
    let again = lexical_search(&vault, "alpha", None);
    assert_eq!(
        route_similarity(&again.items[0], "vector"),
        Some(similarity)
    );

    // Multi-token queries share unigrams and bigrams with the document, so the cosine rises.
    let phrase = lexical_search(&vault, "alpha visible", None);
    assert!(route_similarity(&phrase.items[0], "vector").unwrap() > similarity);

    // A wordless query has no direction: it abstains rather than matching everything.
    assert!(lexical_search(&vault, "!!!", None).abstained);
}

#[test]
fn unrelated_filler_is_gated_by_the_cosine_floor_not_the_l2_rank() {
    let vault = vault();
    add_node(
        &vault,
        "visible",
        "alpha visible content",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    for index in 0..6 {
        add_node(
            &vault,
            &format!("filler-{index}"),
            "unrelated filler text",
            NodeKind::Block,
            Visibility::Public,
            None,
            1_000,
        );
    }

    // Fillers are the six nearest L2 neighbours after the match (they share no feature, so
    // their cosine is 0). Before the gate they entered RRF through the vector route and the
    // `1/(1+distance)` mapping pushed filler-0/1 over the 0.20 floor.
    for min_score in [None, Some(0.01)] {
        let result = lexical_search(&vault, "alpha", min_score);
        assert!(
            result.items.iter().all(|hit| hit.node.id == "visible"),
            "filler recalled at min_score {min_score:?}: {:?}",
            result
                .items
                .iter()
                .map(|hit| hit.node.id.as_str())
                .collect::<Vec<_>>()
        );
    }

    // Even with the floor removed entirely, an orthogonal vector never reaches the route: the
    // gate is on the cosine, not on the fused score.
    let query = hash_embedding_384("alpha");
    let mut occupied = query;
    for text in ["alpha visible content", "unrelated filler text"] {
        for (index, value) in hash_embedding_384(text).into_iter().enumerate() {
            if value != 0.0 {
                occupied[index] = 1.0;
            }
        }
    }
    let free = (0..EMBEDDING_DIM)
        .find(|index| occupied[*index] == 0.0)
        .unwrap();
    let mut orthogonal = [0.0_f32; EMBEDDING_DIM];
    orthogonal[free] = 1.0;
    vault.upsert_embedding("filler-0", &orthogonal).unwrap();
    let gated = lexical_search(&vault, "alpha", Some(0.0));
    assert!(gated.items.iter().all(|hit| hit.node.id == "visible"));

    // The same stored vector is recalled when the query *is* that vector: a host embedding
    // supplied through `query_embedding` still reaches its `upsert_embedding` row (cosine 1),
    // and the auto-index never overwrote it.
    let host = vault
        .search_field(SearchFieldRequest {
            query: "anything".into(),
            kinds: None,
            as_of: Some(3_000),
            min_score: Some(0.0),
            limit: Some(10),
            query_embedding: Some(orthogonal.to_vec()),
        })
        .unwrap();
    let hit = host
        .items
        .iter()
        .find(|hit| hit.node.id == "filler-0")
        .expect("host vector recalled");
    assert_eq!(route_similarity(hit, "vector"), Some(1.0));
    assert!(
        host.items.iter().all(|hit| hit.node.id == "filler-0"),
        "only the parallel vector clears the cosine floor"
    );
}

#[test]
fn vault_only_nodes_are_indexed_but_never_recalled_through_the_vector_route() {
    let vault = vault();
    add_node(
        &vault,
        "public",
        "shared public words",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "hidden",
        "shared hidden words",
        NodeKind::Block,
        Visibility::VaultOnly,
        None,
        1_001,
    );
    add_node(
        &vault,
        "inherited",
        "shared inherited words",
        NodeKind::Block,
        Visibility::Public,
        Some("hidden"),
        1_002,
    );
    let result = lexical_search(&vault, "shared", None);
    let ids: Vec<&str> = result
        .items
        .iter()
        .map(|hit| hit.node.id.as_str())
        .collect();
    assert_eq!(ids, vec!["public"]);
    assert!(route_similarity(&result.items[0], "vector").is_some());
}

#[test]
fn semantic_embedding_backfill_blocks_vault_only_recalls_zero_shared_words_and_keeps_offline_fallback(
) {
    use stet_vault::v8::ListUnembeddedNodesRequest;

    let vault = vault();
    add_node(
        &vault,
        "note_startup",
        "Leaving the startup was the hardest decision of the decade.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "note_secret",
        "Private diary entry never sent to any external embedder.",
        NodeKind::Block,
        Visibility::VaultOnly,
        None,
        1_001,
    );

    let pending = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "test-mrl-384".into(),
            limit: Some(16),
        })
        .unwrap();
    assert_eq!(pending.items.len(), 1);
    assert_eq!(pending.items[0].node_id, "note_startup");

    let mut sem_doc = [0.0_f32; EMBEDDING_DIM];
    sem_doc[0] = 1.0;
    vault
        .upsert_semantic_embedding("note_startup", &sem_doc, "test-mrl-384")
        .unwrap();

    let pending_after = vault
        .list_unembedded_nodes(ListUnembeddedNodesRequest {
            model: "test-mrl-384".into(),
            limit: Some(16),
        })
        .unwrap();
    assert!(pending_after.items.is_empty());

    let mut sem_query = [0.0_f32; EMBEDDING_DIM];
    sem_query[0] = 0.96;
    sem_query[1] = 0.28;
    let neural_hit = vault
        .search_field(SearchFieldRequest {
            query: "walking away from my cofounder".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: Some(sem_query.to_vec()),
        })
        .unwrap();
    assert_eq!(neural_hit.items.len(), 1);
    assert_eq!(neural_hit.items[0].node.id, "note_startup");

    let offline_hit = vault
        .search_field(SearchFieldRequest {
            query: "leaving the startup hardest decision".into(),
            kinds: None,
            as_of: Some(2_000),
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert_eq!(offline_hit.items.len(), 1);
    assert_eq!(offline_hit.items[0].node.id, "note_startup");
    assert!(route_similarity(&offline_hit.items[0], "vector").is_some());
}

#[test]
fn stance_polarity_ppr_separates_endorsed_contested_and_superseded_and_align_memes_consolidates() {
    use stet_vault::field::context::self_context_partitioned;
    use stet_vault::v8::{
        AlignMemesRequest, ArrowRole, ArrowStatus, ArrowType, EnsureMemeRequest, NewArrow,
        NewArrowWitness, ProposeArrowRequest,
    };

    let vault = vault();
    let root_pk = root(&vault);
    add_node(
        &vault,
        "seed_claim",
        "Local-first encryption preserves epistemic agency.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    add_node(
        &vault,
        "ally_claim",
        "Client-side keys eliminate server trust bottlenecks.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_001,
    );
    add_node(
        &vault,
        "rival_claim",
        "Centralized key escrow simplifies enterprise compliance.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_002,
    );
    add_node(
        &vault,
        "old_draft",
        "Early unrefined framing of local storage.",
        NodeKind::Block,
        Visibility::Public,
        None,
        900,
    );

    vault
        .insert_arrow(NewArrow {
            id: "arr_sup".into(),
            source_id: "ally_claim".into(),
            target_id: "seed_claim".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_010,
            valid_until: None,
            created_at: 1_010,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_contra".into(),
            source_id: "seed_claim".into(),
            target_id: "rival_claim".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Contradicts,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_011,
            valid_until: None,
            created_at: 1_011,
        })
        .unwrap();
    vault
        .insert_arrow(NewArrow {
            id: "arr_supersede".into(),
            source_id: "seed_claim".into(),
            target_id: "old_draft".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_012,
            valid_until: None,
            created_at: 1_012,
        })
        .unwrap();

    let walked = vault
        .walk_arrows(WalkArrowsRequest {
            seed_ids: vec!["seed_claim".into()],
            roles: None,
            types: None,
            lens: None,
            as_of: Some(2_000),
            min_score: Some(0.01),
            limit: Some(10),
        })
        .unwrap();
    let stance_of = |id: &str| -> String {
        walked
            .nodes
            .iter()
            .find(|n| n.node.id == id)
            .expect(id)
            .stance
            .clone()
    };
    assert_eq!(stance_of("ally_claim"), "endorsed");
    assert_eq!(stance_of("rival_claim"), "contested");
    assert_eq!(stance_of("old_draft"), "superseded");

    let fenced = self_context_partitioned(
        "public",
        &["Client-side keys eliminate server trust bottlenecks."],
        &["Centralized key escrow simplifies enterprise compliance."],
        &["Early unrefined framing of local storage."],
    )
    .unwrap();
    assert!(fenced.contains("<active_commitments>"));
    assert!(fenced.contains("<contested_counterarguments>"));
    assert!(fenced.contains("<superseded_drafts>"));

    // 2. Test `align_memes` sleep cycle:
    //    - `#ai-safety` (canon tag) and `#ai safeties` (proposed tag) fold onto `#ai-safety`,
    //      pooling `arrow_witnesses` onto `#ai-safety` and creating an `associative.aliases` arrow!
    //    - `#one-off-noise` (single aged proposed tag) decays weight by 0.5!
    let m_canon = vault
        .ensure_meme(EnsureMemeRequest {
            label: "ai-safety".into(),
            by_human: true,
            formula: None,
        })
        .unwrap()
        .node;
    let m_dup = vault
        .ensure_meme(EnsureMemeRequest {
            label: "ai safeties".into(),
            by_human: false,
            formula: None,
        })
        .unwrap()
        .node;
    let m_noise = vault
        .ensure_meme(EnsureMemeRequest {
            label: "one-off-ephemeral-noise".into(),
            by_human: false,
            formula: None,
        })
        .unwrap()
        .node;

    vault
        .insert_arrow(NewArrow {
            id: "tag_canon".into(),
            source_id: "seed_claim".into(),
            target_id: m_canon.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            author_pubkey: root_pk.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_100,
            valid_until: None,
            created_at: 1_100,
        })
        .unwrap();
    let dup_tag = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: "ally_claim".into(),
            target_id: m_dup.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: "duplicate plural tag".into(),
        })
        .unwrap();
    vault
        .upsert_arrow_witness(NewArrowWitness {
            content_node_id: "ally_claim".into(),
            arrow_id: dup_tag.id.clone(),
            survived: true,
            session_day: "2026-12-20".into(),
            created_at: 1_200,
        })
        .unwrap();

    let noise_tag = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: "rival_claim".into(),
            target_id: m_noise.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::TaggedWith,
            rationale: "unreinforced 1-off noise".into(),
        })
        .unwrap();

    let sleep_out = vault
        .align_memes(AlignMemesRequest {
            similarity_threshold: Some(0.68),
            noise_min_age_ms: Some(0),
            auto_fold: Some(true),
            dry_run: false,
        })
        .unwrap();
    assert_eq!(sleep_out.aligned_pairs.len(), 1);
    assert_eq!(sleep_out.aligned_pairs[0].canonical_meme_id, m_canon.id);
    assert_eq!(sleep_out.aligned_pairs[0].duplicate_meme_id, m_dup.id);
    assert_eq!(sleep_out.aligned_pairs[0].rehomed_tag_count, 1);
    assert!(
        sleep_out.decayed_arrow_ids.contains(&noise_tag.id)
            || sleep_out.retired_noise_arrow_ids.contains(&noise_tag.id),
        "1-off proposed noise arrow decayed during sleep cycle"
    );

    // Confirm `ally_claim` now actively points to `m_canon` with pooled witness!
    let sub = vault.get_node_subgraph("ally_claim").unwrap().unwrap();
    assert!(sub.arrows.iter().any(|sa| {
        sa.arrow.target_id == m_canon.id
            && sa.arrow.arrow_type == ArrowType::TaggedWith
            && sa.arrow.valid_until.is_none()
    }));
}

#[test]
fn reader_pool_external_epoch_invalidates_topology_on_every_external_commit() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("vault.db");

    let vault_a = Vault::open_with_entropy(
        &db_path,
        Key::from_bytes(KEY),
        RootEntropy::from_bytes(ENTROPY),
    )
    .expect("open vault A");
    let root_pk = root(&vault_a);

    // Seed two visible nodes and advance Vault A's reader pool with sequential reads + writes.
    add_node(
        &vault_a,
        "ext_n1",
        "zephyr first visibility target",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    let r1 = vault_a
        .search_field(SearchFieldRequest {
            query: "zephyr".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(r1.items.iter().any(|h| h.node.id == "ext_n1"));

    // Additional in-process write + sequential reads on A advance pooled connection data_versions
    // unevenly across the LIFO pool (the exact precondition that masked external commits before).
    add_node(
        &vault_a,
        "ext_n2",
        "quasar second visibility target",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_001,
    );
    for q in ["zephyr", "quasar", "zephyr"] {
        let _ = vault_a
            .search_field(SearchFieldRequest {
                query: q.into(),
                kinds: None,
                as_of: Some(10_000),
                min_score: Some(0.05),
                limit: Some(10),
                query_embedding: None,
            })
            .unwrap();
    }

    // Open external Vault B on the same SQLCipher file and mutate visibility + insert a new node.
    let vault_b = Vault::open(&db_path, Key::from_bytes(KEY)).expect("open external vault B");
    vault_b
        .set_visibility("ext_n1", Visibility::VaultOnly)
        .expect("external set_visibility vault_only");
    vault_b
        .insert_node(NewNode {
            id: "ext_n3".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk.clone(),
            parent_id: None,
            span: None,
            content: "solstice external addition one".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_002,
        })
        .expect("external insert ext_n3");

    // Immediately on the VERY NEXT read, Vault A must observe both mutations!
    let after_hide = vault_a
        .search_field(SearchFieldRequest {
            query: "zephyr".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        !after_hide.items.iter().any(|h| h.node.id == "ext_n1"),
        "external vault_only flip must invalidate TopologySnapshot immediately on next read"
    );
    let after_add = vault_a
        .search_field(SearchFieldRequest {
            query: "solstice".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        after_add.items.iter().any(|h| h.node.id == "ext_n3"),
        "external node insert must appear immediately on next read"
    );

    // Repeat a second external mutation after Vault A's reads to prove repeated bumps stay reliable.
    vault_b
        .set_visibility("ext_n2", Visibility::VaultOnly)
        .expect("external hide ext_n2");
    vault_b
        .insert_node(NewNode {
            id: "ext_n4".into(),
            kind: NodeKind::Block,
            author_pubkey: root_pk,
            parent_id: None,
            span: None,
            content: "equinox external addition two".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_003,
        })
        .expect("external insert ext_n4");

    let after_hide_2 = vault_a
        .search_field(SearchFieldRequest {
            query: "quasar".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        !after_hide_2.items.iter().any(|h| h.node.id == "ext_n2"),
        "second external vault_only flip must invalidate TopologySnapshot immediately"
    );
    let after_add_2 = vault_a
        .search_field(SearchFieldRequest {
            query: "equinox".into(),
            kinds: None,
            as_of: Some(10_000),
            min_score: Some(0.05),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        after_add_2.items.iter().any(|h| h.node.id == "ext_n4"),
        "second external node insert must appear immediately"
    );

    vault_b.close().unwrap();
    vault_a.close().unwrap();
}

#[test]
fn search_field_three_active_routes_recalls_pure_semantic_hit_and_abstains_off_topic() {
    let vault = vault();

    // 1. Lexical BM25-only hit for query `"lantern"`.
    add_node(
        &vault,
        "bm25_distractor",
        "A brief note mentioning lantern once in passing.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_000,
    );
    // 2. Active `#meme` route hit for `"lantern"` tagging a disjoint block.
    add_node(
        &vault,
        "meme_lantern",
        "lantern",
        NodeKind::Meme,
        Visibility::Public,
        None,
        1_001,
    );
    add_node(
        &vault,
        "meme_tagged_block",
        "Quiet architectural reflection tagged for review.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_002,
    );
    add_arrow(
        &vault,
        "tag_lantern",
        "meme_tagged_block",
        "meme_lantern",
        ArrowRole::Associative,
        ArrowType::TaggedWith,
        ArrowStatus::Canon,
        1_002,
        None,
    );
    // 3. Pure semantic paraphrase hit (ZERO shared lexical tokens with `"lantern"`).
    add_node(
        &vault,
        "semantic_paraphrase",
        "Portable oil illumination guiding evening travelers through mountain fog.",
        NodeKind::Block,
        Visibility::Public,
        None,
        1_003,
    );

    // Embed `semantic_paraphrase` on axis 0; query vector has cosine exactly 0.50 with axis 0.
    let mut doc_vec = [0.0_f32; EMBEDDING_DIM];
    doc_vec[0] = 1.0;
    vault
        .upsert_semantic_embedding("semantic_paraphrase", &doc_vec, "test-sem-384")
        .unwrap();

    let mut query_vec = [0.0_f32; EMBEDDING_DIM];
    query_vec[0] = 0.50;
    query_vec[1] = (1.0_f32 - 0.50_f32 * 0.50_f32).sqrt();

    // Default MCP floor (`min_score: None` -> 0.20) with all 3 routes active!
    let result = vault
        .search_field(SearchFieldRequest {
            query: "lantern".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: None,
            limit: Some(10),
            query_embedding: Some(query_vec.to_vec()),
        })
        .unwrap();
    assert_eq!(result.min_score, 0.20);
    assert!(
        !result.abstained,
        "3 active routes must not falsely abstain on rank-#1 pure semantic hit (cosine 0.50)"
    );
    let sem_hit = result
        .items
        .iter()
        .find(|h| h.node.id == "semantic_paraphrase")
        .expect("pure semantic paraphrase hit must clear default min_score");
    assert_eq!(sem_hit.routes.len(), 1);
    assert_eq!(sem_hit.routes[0].route, "vector");
    assert!((sem_hit.routes[0].similarity - 0.50).abs() < 1e-4);

    // Genuinely off-topic query (no BM25/meme match, orthogonal vector below cosine floor) abstains.
    let mut off_topic_vec = [0.0_f32; EMBEDDING_DIM];
    off_topic_vec[5] = 1.0;
    let off_topic = vault
        .search_field(SearchFieldRequest {
            query: "xkcdqwertyunrelated".into(),
            kinds: None,
            as_of: Some(5_000),
            min_score: None,
            limit: Some(10),
            query_embedding: Some(off_topic_vec.to_vec()),
        })
        .unwrap();
    assert!(off_topic.abstained);
    assert!(off_topic.items.is_empty());
}
