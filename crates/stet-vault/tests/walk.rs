//! The bounded Arrow walk: default vocabulary, direction, depth / node / degree caps, cycles,
//! standing, the export filter on seeds and endpoints, determinism, and parameter validation.
//!
//! Graph fixture (every Arrow human `canon` unless noted):
//!
//! ```text
//!  p_b --e_2 answers--> p_seed --e_1 supports--> p_a --e_3 subtag_of (bot, proposed)--> p_c
//!  p_b --e_5 echoes--> p_a            p_c --e_4 next--> p_seed          (two cycles)
//!  p_seed --e_6 follows_up--> p_m     (margin verb: outside the default vocabulary)
//!  p_seed --e_7 supports--> p_x       (pruned Arrow)
//!  p_seed --e_8 supports--> p_hidden  (vault_only post)
//!  p_seed --e_9 supports--> p_gone    (pruned post)
//! ```

mod common;

use common::retrieval::{node_ids, Fixture, HUMAN};
use stet_vault::store::walk::*;
use stet_vault::store::*;

fn graph() -> Fixture {
    let mut f = Fixture::in_memory();
    for (post_id, text) in [
        ("p_seed", "The seed claim.\n\nA second paragraph."),
        ("p_a", "Supported by the seed."),
        ("p_b", "Answers the seed."),
        ("p_c", "Filed under p_a."),
        ("p_m", "A margin follow-up."),
        ("p_x", "Reached only through a pruned Arrow."),
        ("p_gone", "Pruned post."),
    ] {
        f.post(post_id, text);
    }
    f.edge("e_1", "supports", "p_seed", "p_a");
    f.edge("e_2", "answers", "p_b", "p_seed");
    f.bot_edge("e_3", "subtag_of", "p_a", "p_c");
    f.edge("e_4", "next", "p_c", "p_seed");
    f.edge("e_5", "echoes", "p_b", "p_a");
    f.edge("e_6", "follows_up", "p_seed", "p_m");
    f.edge_status("e_7", "supports", "p_seed", "p_x", EdgeStatus::Pruned);
    f.vault
        .create_post(Fixture::new_post_with("p_hidden", None, true))
        .unwrap();
    f.append("p_hidden", None, Fixture::paragraphs("Private."));
    f.edge("e_8", "supports", "p_seed", "p_hidden");
    f.edge("e_9", "supports", "p_seed", "p_gone");
    f.vault
        .set_post_visibility("p_gone", &HUMAN, Visibility::Pruned)
        .unwrap();
    f
}

fn edge_ids(result: &WalkResult) -> Vec<String> {
    result
        .edges
        .iter()
        .map(|edge| edge.edge_id.clone())
        .collect()
}

#[test]
fn walk_follows_the_default_vocabulary_over_active_exportable_arrows_and_terminates_on_cycles() {
    let f = graph();
    let result = f
        .vault
        .walk(WalkParams::new(vec!["p_seed".into()]))
        .unwrap();
    // Breadth-first from the seed: p_a (supports out), p_b (answers in), p_c (next in), then
    // nothing new — the two cycles back into p_seed stop at the visited set.
    assert_eq!(node_ids(&result), vec!["p_seed", "p_a", "p_b", "p_c"]);
    assert_eq!(
        result
            .nodes
            .iter()
            .map(|node| node.depth)
            .collect::<Vec<_>>(),
        vec![0, 1, 1, 1]
    );
    // Only the Arrows that reached a post are returned: e_5 (p_b -> p_a) and e_4 (p_c -> p_seed)
    // were looked at but reached nothing new; e_6 is a margin verb; e_7 is pruned; e_8 / e_9
    // touch a private or pruned post.
    assert_eq!(edge_ids(&result), vec!["e_1", "e_2", "e_4"]);
    let stats = result.stats;
    assert_eq!(
        (stats.seeds, stats.dropped_seeds, stats.nodes, stats.edges),
        (1, 0, 4, 3)
    );
    assert_eq!(
        stats.candidates, 5,
        "active, exportable, default-vocabulary Arrows"
    );
    assert_eq!(stats.max_depth_reached, 1);
    assert!(!stats.truncated_by_nodes);
    assert_eq!(stats.skipped_by_degree, 0);

    // Paths carry the why: hops in travel order with the Arrow's own endpoints.
    let by_post = |post_id: &str| {
        result
            .paths
            .iter()
            .find(|path| path.post_id == post_id)
            .unwrap()
    };
    assert_eq!(by_post("p_seed").depth, 0);
    assert!(by_post("p_seed").hops.is_empty());
    let b = by_post("p_b");
    assert_eq!(b.depth, 1);
    assert_eq!(b.hops.len(), 1);
    assert_eq!(
        (
            b.hops[0].from.as_str(),
            b.hops[0].to.as_str(),
            b.hops[0].edge_id.as_str()
        ),
        ("p_seed", "p_b", "e_2")
    );
    assert_eq!(b.hops[0].edge_type, "answers");
    assert_eq!(b.hops[0].status, EdgeStatus::Canon);
    let c = by_post("p_c");
    assert_eq!(c.hops[0].edge_id, "e_4");
    assert_eq!(c.hops[0].status, EdgeStatus::Canon);
    // Nodes carry the stored post, a plain-text title from the first node, and the via Arrow.
    let seed = &result.nodes[0];
    assert_eq!(seed.post.post_id, "p_seed");
    assert_eq!(seed.title, "The seed claim.");
    assert_eq!(seed.via_edge_id, None);
    assert_eq!(seed.post.role, PostRole::Post);
    assert_eq!(result.nodes[1].via_edge_id.as_deref(), Some("e_1"));
    // Edges are full rows.
    assert_eq!(result.edges[0].edge_type, "supports");
    assert_eq!(result.edges[0].rationale, "why e_1");
    assert_eq!(result.edges[0].author_pubkey, HUMAN);
}

#[test]
fn walk_records_the_full_path_of_every_hop() {
    let mut f = Fixture::in_memory();
    for post_id in ["p_s", "p_1", "p_2", "p_3"] {
        f.post(post_id, &format!("Body of {post_id}."));
    }
    f.edge("e_1", "subtag_of", "p_s", "p_1");
    f.bot_edge("e_2", "supports", "p_1", "p_2");
    f.edge("e_3", "answers", "p_3", "p_2");

    // At the default depth of two, p_3 (three hops away) is out of reach.
    let shallow = f.vault.walk(WalkParams::new(vec!["p_s".into()])).unwrap();
    assert_eq!(node_ids(&shallow), vec!["p_s", "p_1", "p_2"]);
    assert_eq!(edge_ids(&shallow), vec!["e_1", "e_2"]);
    assert_eq!(shallow.stats.max_depth_reached, 2);

    let result = f
        .vault
        .walk(WalkParams {
            max_depth: 3,
            ..WalkParams::new(vec!["p_s".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&result), vec!["p_s", "p_1", "p_2", "p_3"]);
    assert_eq!(
        result
            .nodes
            .iter()
            .map(|node| node.depth)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let p2 = result
        .paths
        .iter()
        .find(|path| path.post_id == "p_2")
        .unwrap();
    assert_eq!(p2.depth, 2);
    assert_eq!(
        p2.hops
            .iter()
            .map(|hop| (hop.edge_id.as_str(), hop.edge_type.as_str(), hop.status))
            .collect::<Vec<_>>(),
        vec![
            ("e_1", "subtag_of", EdgeStatus::Canon),
            ("e_2", "supports", EdgeStatus::Proposed)
        ]
    );
    // p_3 answers p_2: travelled target -> source, recorded in travel order.
    let p3 = result
        .paths
        .iter()
        .find(|path| path.post_id == "p_3")
        .unwrap();
    assert_eq!(p3.depth, 3);
    assert_eq!(
        p3.hops
            .iter()
            .map(|hop| (hop.from.as_str(), hop.to.as_str(), hop.edge_id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("p_s", "p_1", "e_1"),
            ("p_1", "p_2", "e_2"),
            ("p_2", "p_3", "e_3")
        ]
    );
    assert_eq!(result.stats.max_depth_reached, 3);
    assert_eq!(edge_ids(&result), vec!["e_1", "e_2", "e_3"]);
}

#[test]
fn walk_direction_decides_which_end_of_an_arrow_is_travelled() {
    let f = graph();
    let out = f
        .vault
        .walk(WalkParams {
            direction: WalkDirection::Out,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    // Outgoing from the seed: e_1 -> p_a; then p_a's outgoing e_3 (proposed) -> p_c.
    assert_eq!(node_ids(&out), vec!["p_seed", "p_a", "p_c"]);
    assert_eq!(edge_ids(&out), vec!["e_1", "e_3"]);
    let inb = f
        .vault
        .walk(WalkParams {
            direction: WalkDirection::In,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    // Incoming to the seed: e_2 from p_b and e_4 from p_c; then e_3 into p_c brings p_a at hop 2.
    assert_eq!(node_ids(&inb), vec!["p_seed", "p_b", "p_c", "p_a"]);
    assert_eq!(edge_ids(&inb), vec!["e_2", "e_4", "e_3"]);
    assert_eq!(
        inb.paths
            .iter()
            .find(|path| path.post_id == "p_a")
            .unwrap()
            .depth,
        2
    );
    assert_eq!(WalkDirection::parse("out"), Some(WalkDirection::Out));
    assert_eq!(WalkDirection::parse("in"), Some(WalkDirection::In));
    assert_eq!(WalkDirection::parse("both"), Some(WalkDirection::Both));
    assert_eq!(WalkDirection::parse("sideways"), None);
    assert_eq!(WalkDirection::In.as_str(), "in");
}

#[test]
fn walk_respects_depth_node_and_degree_caps() {
    let f = graph();
    // Depth 1 never expands p_a / p_b / p_c.
    let depth1 = f
        .vault
        .walk(WalkParams {
            max_depth: 1,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&depth1), vec!["p_seed", "p_a", "p_b", "p_c"]);
    assert_eq!(edge_ids(&depth1), vec!["e_1", "e_2", "e_4"]);

    // Node cap 2: the seed and the first neighbour only (canon before proposed, then
    // created_at, then edge_id: e_1 precedes e_2 precedes e_4).
    let capped = f
        .vault
        .walk(WalkParams {
            max_nodes: 2,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&capped), vec!["p_seed", "p_a"]);
    assert!(capped.stats.truncated_by_nodes);
    assert_eq!(capped.stats.edges, 1);

    // Degree 1: one Arrow per node. From the seed only e_1 is followed (e_2, e_4 skipped); at
    // p_a the first Arrow is e_1 again (canon, same created_at, lowest edge id) which leads back
    // to the visited seed, so e_5 and the proposed e_3 are never considered.
    let degree = f
        .vault
        .walk(WalkParams {
            max_degree: 1,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&degree), vec!["p_seed", "p_a"]);
    assert_eq!(edge_ids(&degree), vec!["e_1"]);
    assert_eq!(degree.stats.skipped_by_degree, 4, "2 at the seed, 2 at p_a");
    assert!(!degree.stats.truncated_by_nodes);

    // Degree 2 lets the seed reach p_a and p_b, and p_a reach p_b through e_5 (visited) — the
    // proposed e_3 is still beyond the cap.
    let degree2 = f
        .vault
        .walk(WalkParams {
            max_degree: 2,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&degree2), vec!["p_seed", "p_a", "p_b"]);
    assert_eq!(edge_ids(&degree2), vec!["e_1", "e_2"]);
    assert_eq!(
        degree2.stats.skipped_by_degree, 2,
        "1 at the seed, 1 at p_a, 0 at p_b"
    );

    // max_nodes 1 is the seed alone.
    let alone = f
        .vault
        .walk(WalkParams {
            max_nodes: 1,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&alone), vec!["p_seed"]);
    assert!(alone.stats.truncated_by_nodes);
}

#[test]
fn walk_include_proposed_false_follows_only_canon_arrows() {
    let f = graph();
    let canon = f
        .vault
        .walk(WalkParams {
            include_proposed: false,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    // The proposed e_3 is gone: p_c is still reached, but only through the canon e_4.
    assert_eq!(node_ids(&canon), vec!["p_seed", "p_a", "p_b", "p_c"]);
    assert_eq!(edge_ids(&canon), vec!["e_1", "e_2", "e_4"]);
    assert_eq!(canon.stats.candidates, 4);
    assert!(canon
        .edges
        .iter()
        .all(|edge| edge.status == EdgeStatus::Canon));
    let c = canon
        .paths
        .iter()
        .find(|path| path.post_id == "p_c")
        .unwrap();
    assert_eq!(c.hops[0].edge_id, "e_4");
    // Out-only, canon-only: p_c is now unreachable.
    let out = f
        .vault
        .walk(WalkParams {
            include_proposed: false,
            direction: WalkDirection::Out,
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&out), vec!["p_seed", "p_a"]);
}

#[test]
fn walk_edge_types_all_or_explicit_lift_or_narrow_the_default_vocabulary() {
    let f = graph();
    let all = f
        .vault
        .walk(WalkParams {
            edge_types: Some(vec!["all".into()]),
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert!(
        node_ids(&all).contains(&"p_m".to_string()),
        "margin verbs follow under all"
    );
    assert!(node_ids(&all).contains(&"p_c".to_string()));
    assert!(
        !node_ids(&all).contains(&"p_x".to_string()),
        "a pruned Arrow never follows"
    );
    let narrow = f
        .vault
        .walk(WalkParams {
            edge_types: Some(vec!["follows_up".into()]),
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&narrow), vec!["p_seed", "p_m"]);
    assert_eq!(edge_ids(&narrow), vec!["e_6"]);
    let none = f
        .vault
        .walk(WalkParams {
            edge_types: Some(vec!["asks_about".into()]),
            ..WalkParams::new(vec!["p_seed".into()])
        })
        .unwrap();
    assert_eq!(node_ids(&none), vec!["p_seed"]);
    assert_eq!(none.stats.candidates, 0);
    assert_eq!(
        DEFAULT_WALK_EDGE_TYPES,
        vec![
            "subtag_of",
            "alias_of",
            "answers",
            "next",
            "supports",
            "contradicts",
            "depends_on",
            "synthesizes",
            "echoes"
        ]
    );
}

#[test]
fn walk_drops_non_exportable_seeds_and_refuses_missing_ones() {
    let f = graph();
    for hidden in ["p_hidden", "p_gone"] {
        let result = f.vault.walk(WalkParams::new(vec![hidden.into()])).unwrap();
        assert!(result.nodes.is_empty(), "{hidden} must not be returned");
        assert_eq!((result.stats.seeds, result.stats.dropped_seeds), (0, 1));
    }
    match f.vault.walk(WalkParams::new(vec!["p_nope".into()])) {
        Err(StoreError::PostNotFound(id)) => assert_eq!(id, "p_nope"),
        other => panic!("expected PostNotFound, got {other:?}"),
    }
    let mixed = f
        .vault
        .walk(WalkParams::new(vec![
            "p_hidden".into(),
            "p_seed".into(),
            "p_seed".into(),
        ]))
        .unwrap();
    assert_eq!(node_ids(&mixed), vec!["p_seed", "p_a", "p_b", "p_c"]);
    assert_eq!((mixed.stats.seeds, mixed.stats.dropped_seeds), (1, 1));
    // Arrows into a private or pruned post are not candidates at all.
    assert_eq!(mixed.stats.candidates, 5);
    assert!(mixed
        .edges
        .iter()
        .all(|edge| !matches!(edge.edge_id.as_str(), "e_8" | "e_9")));
    // The private post itself, as a seed, leaks nothing through titles or paths.
    let private = f
        .vault
        .walk(WalkParams::new(vec!["p_hidden".into()]))
        .unwrap();
    assert!(private.paths.is_empty());
}

#[test]
fn walk_from_several_seeds_keeps_seed_order_and_deduplicates() {
    let mut f = Fixture::in_memory();
    for post_id in ["p_1", "p_2", "p_3"] {
        f.post(post_id, &format!("Body of {post_id}."));
    }
    f.edge("e_1", "supports", "p_1", "p_3");
    f.edge("e_2", "supports", "p_2", "p_3");
    let result = f
        .vault
        .walk(WalkParams::new(vec!["p_2".into(), "p_1".into()]))
        .unwrap();
    assert_eq!(node_ids(&result), vec!["p_2", "p_1", "p_3"]);
    // p_3 was first reached from p_2 (the first seed in BFS order).
    let p3 = result
        .paths
        .iter()
        .find(|path| path.post_id == "p_3")
        .unwrap();
    assert_eq!(p3.hops[0].from, "p_2");
    assert_eq!(edge_ids(&result), vec!["e_2"]);
    assert_eq!(result.stats.seeds, 2);
}

#[test]
fn walk_follows_a_dsh_conversation_through_answers_and_next() {
    let f = Fixture::in_memory();
    let mut ids = Vec::new();
    for turn in 0..3 {
        let result = f
            .vault
            .import_dsh_turn(DshTurnImport {
                session_id: "s_walk".into(),
                turn,
                prompt_text: format!("Question number {turn} about grace."),
                response_text: format!("Answer number {turn}: grace is unearned."),
                prompt_event_seqs: vec![turn * 2],
                response_event_seqs: vec![turn * 2 + 1],
                prompt_message_ids: vec![format!("pm_{turn}")],
                response_message_ids: vec![format!("rm_{turn}")],
                started_at_ms: 1_000 * (turn + 1),
                ended_at_ms: 2_000 * (turn + 1),
                outcome: "completed".into(),
                provider: None,
                model: None,
                parent_session_id: None,
                extractor_version: "test".into(),
                human_pubkey: HUMAN,
                bot_pubkey: common::retrieval::BOT,
                imported_at_ms: 9_000,
            })
            .unwrap();
        ids.push(result);
    }
    // From turn 1's response, breadth-first: its prompt (answers, out) and turn 2's prompt (the
    // import's `next` chain, out) at hop 1; then turn 0's response (next chain into turn 1's
    // prompt) and turn 2's response (turn 2's pair) at hop 2.
    let result = f
        .vault
        .walk(WalkParams::new(vec![ids[1].response_post_id.clone()]))
        .unwrap();
    let reached = node_ids(&result);
    assert_eq!(
        reached,
        vec![
            ids[1].response_post_id.clone(),
            ids[1].prompt_post_id.clone(),
            ids[2].prompt_post_id.clone(),
            ids[0].response_post_id.clone(),
            ids[2].response_post_id.clone(),
        ]
    );
    let followed = edge_ids(&result);
    for expected in [
        ids[1].answer_edge_id.as_str(),
        ids[2].next_edge_ids[1].as_str(),
        ids[1].next_edge_ids[1].as_str(),
    ] {
        assert!(
            followed.iter().any(|id| id == expected),
            "missing {expected}: {followed:?}"
        );
    }
    let turn2_response = result
        .paths
        .iter()
        .find(|path| path.post_id == ids[2].response_post_id)
        .unwrap();
    assert_eq!(turn2_response.depth, 2);
    assert_eq!(turn2_response.hops[0].edge_id, ids[2].next_edge_ids[1]);
    assert!(
        turn2_response.hops[1].edge_type == "answers" || turn2_response.hops[1].edge_type == "next"
    );
    assert!(result
        .edges
        .iter()
        .all(|edge| edge.status == EdgeStatus::Canon));
    let prompt = &result.nodes[1];
    assert_eq!(prompt.post.role, PostRole::DshPrompt);
    assert_eq!(prompt.post.board, DSH_BOARD);
    assert_eq!(prompt.title, "Question number 1 about grace.");
    assert_eq!(
        result.nodes[0].post.source_ref.as_deref(),
        Some("dsh:v1:s_walk:t1:response")
    );
}

#[test]
fn walk_is_deterministic_and_validates_its_parameters() {
    let f = graph();
    let first = f
        .vault
        .walk(WalkParams::new(vec!["p_seed".into()]))
        .unwrap();
    let second = f
        .vault
        .walk(WalkParams::new(vec!["p_seed".into()]))
        .unwrap();
    assert_eq!(node_ids(&first), node_ids(&second));
    assert_eq!(edge_ids(&first), edge_ids(&second));
    assert_eq!(first.paths, second.paths);
    assert_eq!(first.stats, second.stats);

    let invalid = |params: WalkParams| match f.vault.walk(params) {
        Err(StoreError::InvalidInput(_)) => {}
        other => panic!("expected InvalidInput, got {other:?}"),
    };
    invalid(WalkParams::new(vec![]));
    invalid(WalkParams::new(vec!["  ".into()]));
    invalid(WalkParams::new(
        (0..=MAX_WALK_SEEDS).map(|i| format!("p_{i}")).collect(),
    ));
    invalid(WalkParams {
        max_depth: 0,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        max_depth: MAX_WALK_DEPTH + 1,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        max_nodes: 0,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        max_nodes: MAX_WALK_NODES + 1,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        max_degree: 0,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        max_degree: MAX_WALK_DEGREE + 1,
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        edge_types: Some(vec![" ".into()]),
        ..WalkParams::new(vec!["p_seed".into()])
    });
    invalid(WalkParams {
        edge_types: Some(vec!["x".repeat(65)]),
        ..WalkParams::new(vec!["p_seed".into()])
    });
    // Sixteen seeds are accepted (all of them missing here, so PostNotFound, not InvalidInput).
    let sixteen: Vec<String> = (0..MAX_WALK_SEEDS).map(|i| format!("p_{i}")).collect();
    assert!(matches!(
        f.vault.walk(WalkParams::new(sixteen)),
        Err(StoreError::PostNotFound(_))
    ));
}
