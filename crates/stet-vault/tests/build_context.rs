//! Context packet assembly: abstention, the query → seeds → expansion → rank → budget flow, the
//! why-shown trace, standing labels and the proposed-chain rule, the vote/walk bonus cap, the
//! token budget, privacy, determinism, and parameter validation.
//!
//! Graph fixture (Arrows human `canon` unless noted):
//!
//! ```text
//!  p_claim --e_claim subtag_of--> p_grace          p_far --e_far echoes--> p_claim
//!  p_answer --e_p1 subtag_of (bot, proposed)--> p_p1 --e_p2 subtag_of (bot, proposed)--> p_p2
//!  p_answer --e_ans answers--> p_q --e_next next--> p_answer
//! ```

mod common;

use common::retrieval::{Fixture, HUMAN};
use stet_vault::store::context::*;
use stet_vault::store::*;

const NOW: i64 = 10;

fn graph() -> Fixture {
    let mut f = Fixture::in_memory();
    f.post("p_grace", "Grace is unearned favour.");
    f.post(
        "p_claim",
        "It cannot be earned; <em>only</em> given & received.",
    );
    f.post("p_far", "Zebra stripes are unique.");
    f.post("p_answer", "Grace means unearned favour.");
    f.post("p_q", "What is grace?");
    f.post("p_p1", "A proposal one hop out.");
    f.post("p_p2", "A proposal two hops out.");
    f.edge("e_claim", "subtag_of", "p_claim", "p_grace");
    f.edge("e_far", "echoes", "p_far", "p_claim");
    f.bot_edge("e_p1", "subtag_of", "p_answer", "p_p1");
    f.bot_edge("e_p2", "subtag_of", "p_p1", "p_p2");
    f.edge("e_ans", "answers", "p_answer", "p_q");
    f.edge("e_next", "next", "p_q", "p_answer");
    f
}

fn params(query: Option<&str>, seeds: &[&str]) -> ContextParams {
    ContextParams {
        query: query.map(str::to_string),
        seed_ids: seeds.iter().map(|seed| (*seed).to_string()).collect(),
        now_ms: NOW,
        ..ContextParams::default()
    }
}

fn post_ids(packet: &ContextPacket) -> Vec<String> {
    packet
        .items
        .iter()
        .map(|item| item.post_id.clone())
        .collect()
}

#[test]
fn build_context_abstains_with_an_empty_packet_when_there_is_no_hit_and_no_seed() {
    let mut f = graph();
    f.vault
        .create_post(Fixture::new_post_with("p_private", None, true))
        .unwrap();
    f.append("p_private", None, Fixture::paragraphs("Grace secret."));

    for query in [None, Some("kumquat"), Some("   "), Some("\" --- () *\"")] {
        let packet = f.vault.build_context(params(query, &[])).unwrap();
        assert_eq!(packet.packet, "", "query {query:?}");
        assert!(packet.items.is_empty());
        assert_eq!(packet.stats.tokens, 0);
        assert_eq!(packet.stats.budget, DEFAULT_TOKEN_BUDGET);
        assert_eq!(
            (packet.stats.seeds, packet.stats.nodes, packet.stats.items),
            (0, 0, 0)
        );
    }
    // A private seed is dropped, never quoted.
    let packet = f.vault.build_context(params(None, &["p_private"])).unwrap();
    assert_eq!(packet.packet, "");
    assert_eq!(packet.stats.dropped_seeds, 1);
    // A missing seed is an error, like every other read that names a post.
    match f.vault.build_context(params(None, &["p_nope"])) {
        Err(StoreError::PostNotFound(id)) => assert_eq!(id, "p_nope"),
        other => panic!("expected PostNotFound, got {other:?}"),
    }
}

#[test]
fn build_context_from_a_query_seeds_the_hits_expands_and_ranks_with_a_why_trace() {
    let f = graph();
    let packet = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    let items = &packet.items;

    // Three posts carry the term and become the seeds; the graph adds p_claim (one hop, canon
    // subtag_of), p_p1 (one hop, proposed), p_far (two hops) and p_p2 (two hops of proposed
    // Arrows: kept, labelled, and weighted 0.65^2 — proposed chaining is capped, not banned).
    let posts = post_ids(&packet);
    assert_eq!(packet.stats.seeds, 3);
    assert_eq!(
        packet.stats.candidates, 3,
        "one hit per post carrying the term"
    );
    assert_eq!(packet.stats.nodes, 7);
    for expected in [
        "p_grace", "p_answer", "p_q", "p_claim", "p_p1", "p_far", "p_p2",
    ] {
        assert!(
            posts.contains(&expected.to_string()),
            "{expected} missing: {posts:?}"
        );
    }
    assert_eq!(packet.stats.dropped_proposed_chain, 0);
    assert_eq!(packet.stats.items, 7);
    assert_eq!(packet.stats.max_hop, 2);

    // Scores decrease down the list; every seed outranks every neighbour; the canon neighbour
    // outranks the proposed one; two hops decay below one.
    let score = |post_id: &str| {
        items
            .iter()
            .find(|item| item.post_id == post_id)
            .unwrap()
            .score
    };
    for pair in items.windows(2) {
        assert!(pair[0].score >= pair[1].score, "{:?}", post_ids(&packet));
    }
    let min_seed = ["p_grace", "p_answer", "p_q"]
        .iter()
        .map(|id| score(id))
        .fold(f64::INFINITY, f64::min);
    assert!(score("p_claim") < min_seed);
    assert!(score("p_p1") < score("p_claim"));
    assert!(score("p_far") < score("p_p1"));
    // Two proposed hops (0.65^2) weigh less than one canon hop of a weak relation (echoes).
    assert!(score("p_p2") < score("p_far"));
    assert!((0.0..=2.0).contains(&score("p_grace")));

    // Why-shown traces and standing labels.
    let item = |post_id: &str| items.iter().find(|item| item.post_id == post_id).unwrap();
    assert_eq!(item("p_grace").why, "seed (query match)");
    assert_eq!(item("p_grace").hop, 0);
    assert_eq!(item("p_grace").standing, None);
    assert_eq!(item("p_claim").hop, 1);
    assert_eq!(item("p_claim").standing, Some(EdgeStatus::Canon));
    assert_eq!(
        item("p_claim").why,
        "hop 1 via e_claim subtag_of (canon) from p_grace"
    );
    assert_eq!(item("p_p1").standing, Some(EdgeStatus::Proposed));
    assert_eq!(
        item("p_p1").why,
        "hop 1 via e_p1 subtag_of (proposed) from p_answer"
    );
    assert_eq!(item("p_far").hop, 2);
    assert_eq!(
        item("p_far").why,
        "hop 2 via e_claim subtag_of (canon), e_far echoes (canon) from p_grace"
    );
    // A proposed chain is labelled at every hop, never promoted.
    assert_eq!(item("p_p2").hop, 2);
    assert_eq!(item("p_p2").standing, Some(EdgeStatus::Proposed));
    assert_eq!(
        item("p_p2").why,
        "hop 2 via e_p1 subtag_of (proposed), e_p2 subtag_of (proposed) from p_answer"
    );
    let expected_p2 = WEIGHT_GRAPH
        * HOP_DECAY
        * HOP_DECAY
        * relation_weight("subtag_of")
        * relation_weight("subtag_of")
        * STANDING_PROPOSED
        * STANDING_PROPOSED
        + WEIGHT_RECENCY;
    assert!((score("p_p2") - expected_p2).abs() < 1e-9);
    // The excerpt of a seed is the matching node; of a neighbour, its first node.
    assert_eq!(item("p_grace").node_id, "n_0");
    assert_eq!(item("p_grace").excerpt, "Grace is unearned favour.");
    assert_eq!(item("p_far").excerpt, "Zebra stripes are unique.");
    assert_eq!(item("p_q").role, PostRole::Post);

    // The packet: XML-like wrapper, one header line per item citing post#node, escaped text,
    // nothing private, and within the budget.
    let text = &packet.packet;
    assert!(
        text.starts_with("<stet-context items=\"7\" budget=\"1200\" query=\"grace\">\n"),
        "{text}"
    );
    assert!(text.ends_with("</stet-context>\n"));
    assert_eq!(text.matches("<item ").count(), 7);
    assert!(text.contains("<item id=\"p_grace#n_0\" role=\"post\" board=\"stet\" score=\""));
    assert!(text.contains("hop=\"0\" standing=\"seed\" why=\"seed (query match)\"/>"));
    assert!(text.contains(
        "standing=\"proposed\" why=\"hop 1 via e_p1 subtag_of (proposed) from p_answer\""
    ));
    // Excerpt text is escaped; the excerpt itself stays plain.
    assert!(
        text.contains("&lt;em&gt;only&lt;/em&gt; given &amp; received."),
        "{text}"
    );
    assert!(!text.contains("<em>"));
    assert_eq!(
        item("p_claim").excerpt,
        "It cannot be earned; <em>only</em> given & received."
    );
    assert!(packet.stats.tokens <= packet.stats.budget);
    assert!(packet.stats.tokens > 0);
    for item in items {
        assert!(item.tokens <= packet.stats.budget);
        assert!(item.excerpt.chars().count() <= MAX_ITEM_CHARS + 2);
        assert!(!item.excerpt.contains('\n'));
    }
}

#[test]
fn build_context_from_seeds_without_a_query_expands_the_neighbourhood() {
    let f = graph();
    let packet = f.vault.build_context(params(None, &["p_grace"])).unwrap();
    assert_eq!(post_ids(&packet), vec!["p_grace", "p_claim", "p_far"]);
    assert_eq!(packet.stats.seeds, 1);
    assert_eq!(packet.stats.candidates, 0);
    assert_eq!(packet.items[0].why, "seed (requested)");
    assert_eq!(packet.items[0].hop, 0);
    assert!(packet
        .packet
        .starts_with("<stet-context items=\"3\" budget=\"1200\">\n"));
    assert!(!packet.packet.contains("query match"));
    // Scores: graph term 0.8 * 0.6^hop * relation, plus recency 0.1 (every post is "new" at NOW).
    let close = (packet.items[0].score - 0.9).abs();
    assert!(close < 1e-9, "{}", packet.items[0].score);
    let expected_claim = WEIGHT_GRAPH * HOP_DECAY * relation_weight("subtag_of") + WEIGHT_RECENCY;
    assert!((packet.items[1].score - expected_claim).abs() < 1e-9);
    let expected_far = WEIGHT_GRAPH
        * HOP_DECAY
        * HOP_DECAY
        * relation_weight("subtag_of")
        * relation_weight("echoes")
        + WEIGHT_RECENCY;
    assert!((packet.items[2].score - expected_far).abs() < 1e-9);
    assert_eq!(
        relation_weight("answers"),
        1.0,
        "answers is the strongest relation; unlisted types are 0.5"
    );
    assert_eq!(relation_weight("follows_up"), 0.5);

    // Recency is mild and explicit: half a year older costs 0.05 per item (recency 1 -> 0.5).
    let aged = f
        .vault
        .build_context(ContextParams {
            now_ms: NOW + (RECENCY_HALF_LIFE_MS as i64),
            ..params(None, &["p_grace"])
        })
        .unwrap();
    assert!((aged.items[0].score - (0.8 + 0.05)).abs() < 1e-9);
    // Explicit seeds and a query combine: both become seeds; the one that also matches the
    // query carries the extra text term and ranks first.
    let both = f
        .vault
        .build_context(params(Some("zebra"), &["p_grace"]))
        .unwrap();
    assert_eq!(both.stats.seeds, 2);
    assert_eq!(post_ids(&both), vec!["p_far", "p_grace", "p_claim"]);
    assert_eq!(both.items[0].why, "seed (query match)");
    assert_eq!(both.items[1].why, "seed (requested)");
    assert!(both.items[0].score > both.items[1].score);
    // include_proposed = false keeps proposed-only paths out of the expansion.
    let canon = f
        .vault
        .build_context(ContextParams {
            include_proposed: false,
            ..params(Some("grace"), &[])
        })
        .unwrap();
    assert!(!post_ids(&canon).contains(&"p_p1".to_string()));
}

#[test]
fn build_context_drops_proposed_chains_longer_than_two_at_deeper_expansion() {
    let mut f = Fixture::in_memory();
    f.post("p_s", "The seed claim about grace.");
    f.post("p_1", "One proposed hop.");
    f.post("p_2", "Two proposed hops.");
    f.post("p_3", "Three proposed hops in a row.");
    f.post("p_4", "Two proposed hops, then a canon answer.");
    f.bot_edge("e_1", "subtag_of", "p_s", "p_1");
    f.bot_edge("e_2", "supports", "p_1", "p_2");
    f.bot_edge("e_3", "echoes", "p_2", "p_3");
    f.edge("e_4", "answers", "p_2", "p_4");

    // Default depth two: p_3 and p_4 are simply out of reach.
    let shallow = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    assert_eq!(post_ids(&shallow), vec!["p_s", "p_1", "p_2"]);
    assert_eq!(shallow.stats.dropped_proposed_chain, 0);
    assert_eq!(shallow.stats.max_hop, 2);

    // Depth three: p_4 is kept (one canon hop in its path); p_3, resting on three unreviewed
    // proposals in a row, is dropped and counted.
    let deep = f
        .vault
        .build_context(ContextParams {
            expansion_depth: 3,
            ..params(Some("grace"), &[])
        })
        .unwrap();
    assert_eq!(post_ids(&deep), vec!["p_s", "p_1", "p_2", "p_4"]);
    assert_eq!(deep.stats.nodes, 5);
    assert_eq!(deep.stats.dropped_proposed_chain, 1);
    assert_eq!(deep.stats.max_hop, 3);
    let p4 = deep
        .items
        .iter()
        .find(|item| item.post_id == "p_4")
        .unwrap();
    assert_eq!(p4.standing, Some(EdgeStatus::Canon));
    assert_eq!(
        p4.why,
        "hop 3 via e_1 subtag_of (proposed), e_2 supports (proposed), e_4 answers (canon) from p_s"
    );
    // Depth one keeps only the immediate neighbourhood.
    let one = f
        .vault
        .build_context(ContextParams {
            expansion_depth: 1,
            ..params(Some("grace"), &[])
        })
        .unwrap();
    assert_eq!(post_ids(&one), vec!["p_s", "p_1"]);
}

#[test]
fn build_context_caps_the_vote_and_walk_bonus() {
    let mut f = Fixture::in_memory();
    f.post("p_s", "The seed claim about grace.");
    f.post("p_t", "A supported neighbour.");
    f.bot_edge("e_t", "supports", "p_s", "p_t");
    let baseline = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    let base = baseline
        .items
        .iter()
        .find(|item| item.post_id == "p_t")
        .unwrap()
        .score;

    // Ten upvotes (ten human actors) and five walks would be 0.25 raw bonus.
    for index in 0..10u8 {
        let voter = [0x80 + index; 32];
        f.vault
            .create_actor(NewActor {
                pubkey: voter,
                kind: ActorKind::Human,
                label: format!("voter {index}"),
                parent_pubkey: None,
                created_at: 1,
            })
            .unwrap();
        f.vault.vote_edge("e_t", &voter, 1, 40).unwrap();
        f.vault.record_edge_walk("e_t", &HUMAN, "out", 41).unwrap();
    }
    let boosted = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    let bumped = boosted
        .items
        .iter()
        .find(|item| item.post_id == "p_t")
        .unwrap()
        .score;
    assert!(
        (bumped - base - BONUS_CAP).abs() < 1e-9,
        "hard cap at {BONUS_CAP}"
    );
    // A downvoted Arrow never gets a negative bonus (the vote score is floored at zero).
    f.vault
        .set_edge_status("e_t", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    f.bot_edge("e_t2", "supports", "p_s", "p_t");
    f.vault.vote_edge("e_t2", &HUMAN, -1, 60).unwrap();
    let down = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    assert_eq!(
        down.items
            .iter()
            .find(|item| item.post_id == "p_t")
            .unwrap()
            .score,
        base,
        "a net-negative vote score adds nothing"
    );
}

#[test]
fn build_context_respects_the_token_budget_and_no_item_exceeds_it() {
    let mut f = Fixture::in_memory();
    // Eight single-node posts whose matching node is far longer than one item: every excerpt is
    // cut to MAX_ITEM_CHARS (~150 tokens), so the minimum budget holds exactly one.
    let long = (0..16)
        .map(|index| format!("Sentence {index} of this grace note is long and repeats itself."))
        .collect::<Vec<_>>()
        .join(" ");
    for index in 0..8 {
        f.post(
            &format!("p_{index}"),
            &format!("Grace note {index}: {long}"),
        );
    }
    let packet = f
        .vault
        .build_context(ContextParams {
            token_budget: MIN_TOKEN_BUDGET,
            ..params(Some("grace"), &[])
        })
        .unwrap();
    assert_eq!(
        packet.items.len(),
        1,
        "exactly one item fits the minimum budget"
    );
    assert!(
        packet.stats.tokens <= MIN_TOKEN_BUDGET,
        "{}",
        packet.stats.tokens
    );
    assert_eq!(
        packet.stats.dropped_budget, 3,
        "the other three seeds did not fit"
    );
    assert_eq!(packet.stats.seeds, 4);
    // The one item was shortened to the room the budget left after its header line (the term
    // sits at the start of the text, so only the trailing cut is marked).
    assert!(packet.items[0].excerpt.ends_with('…'));
    assert!(
        packet.items[0].excerpt.chars().count() < MAX_ITEM_CHARS,
        "{}",
        packet.items[0].excerpt.chars().count()
    );
    assert!(packet.items[0].excerpt.contains("grace note"));
    for item in &packet.items {
        assert!(item.tokens <= MIN_TOKEN_BUDGET);
        assert!(item.excerpt.chars().count() <= MAX_ITEM_CHARS + 2);
    }
    // A generous budget keeps far more.
    let roomy = f
        .vault
        .build_context(ContextParams {
            token_budget: MAX_TOKEN_BUDGET,
            ..params(Some("grace"), &[])
        })
        .unwrap();
    assert!(roomy.items.len() > packet.items.len());
    assert!(roomy.stats.tokens <= MAX_TOKEN_BUDGET);
    // Every selected excerpt is cut to the item limit, so no single item dominates.
    assert!(roomy
        .items
        .iter()
        .all(|item| item.excerpt.chars().count() <= MAX_ITEM_CHARS + 2));
}

#[test]
fn build_context_never_returns_private_or_pruned_content() {
    let mut f = graph();
    f.vault
        .create_post(Fixture::new_post_with("p_private", None, true))
        .unwrap();
    f.append("p_private", None, Fixture::paragraphs("Grace secret one."));
    f.vault
        .create_post(Fixture::new_post_with(
            "p_private_child",
            Some("p_private"),
            false,
        ))
        .unwrap();
    f.append(
        "p_private_child",
        None,
        Fixture::paragraphs("Grace secret two."),
    );
    f.post("p_gone", "Grace pruned away.");
    f.edge("e_leak", "supports", "p_grace", "p_private");
    f.edge("e_leak2", "supports", "p_grace", "p_private_child");
    f.vault
        .set_post_visibility("p_gone", &HUMAN, Visibility::Pruned)
        .unwrap();

    let packet = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    let text = &packet.packet;
    assert!(!text.contains("secret"), "{text}");
    assert!(!text.contains("pruned away"));
    assert_eq!(packet.stats.candidates, 3, "hidden posts are not hits");
    for hidden in ["p_private", "p_private_child", "p_gone"] {
        assert!(!post_ids(&packet).iter().any(|id| id == hidden));
        let seeded = f.vault.build_context(params(None, &[hidden])).unwrap();
        assert_eq!(seeded.packet, "", "{hidden} as a seed yields nothing");
        assert!(seeded.packet.is_empty());
    }
    // The private Arrows were never candidates.
    assert!(packet.stats.nodes <= 7);
}

#[test]
fn build_context_is_deterministic_and_validates_its_parameters() {
    let f = graph();
    let first = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    let second = f.vault.build_context(params(Some("grace"), &[])).unwrap();
    assert_eq!(first, second);

    let invalid = |params: ContextParams| match f.vault.build_context(params) {
        Err(StoreError::InvalidInput(_)) => {}
        other => panic!("expected InvalidInput, got {other:?}"),
    };
    invalid(ContextParams {
        token_budget: MIN_TOKEN_BUDGET - 1,
        ..params(None, &[])
    });
    invalid(ContextParams {
        token_budget: MAX_TOKEN_BUDGET + 1,
        ..params(None, &[])
    });
    invalid(ContextParams {
        candidate_limit: 0,
        ..params(None, &[])
    });
    invalid(ContextParams {
        candidate_limit: MAX_CANDIDATES + 1,
        ..params(None, &[])
    });
    invalid(ContextParams {
        expansion_depth: 0,
        ..params(None, &[])
    });
    invalid(ContextParams {
        expansion_depth: MAX_EXPANSION_DEPTH + 1,
        ..params(None, &[])
    });
    invalid(params(
        Some(&"a".repeat(stet_vault::store::search::MAX_QUERY_CHARS + 1)),
        &[],
    ));
    // Defaults.
    let defaults = ContextParams::default();
    assert_eq!(defaults.token_budget, DEFAULT_TOKEN_BUDGET);
    assert_eq!(defaults.candidate_limit, DEFAULT_CANDIDATES);
    assert_eq!(defaults.expansion_depth, EXPANSION_DEPTH);
    assert!(defaults.include_proposed);
    assert_eq!(defaults.query, None);
}
