use super::context::{assemble, self_context, slice_context, PrefixItem};
use super::ppr::{ppr, PprEdge, PprError, PprOptions};
use super::rrf::{fuse, FuseOptions, Route, RouteCandidate, RouteList};

fn list(route: Route, values: &[(&str, f64)]) -> RouteList {
    RouteList {
        route,
        candidates: values
            .iter()
            .map(|(id, similarity)| RouteCandidate {
                id: (*id).to_string(),
                similarity: *similarity,
            })
            .collect(),
    }
}

#[test]
fn rrf_single_route_preserves_similarity_as_score() {
    let routes = [list(Route::Bm25, &[("a", 0.9), ("b", 0.5)])];
    let result = fuse(&routes, &FuseOptions::default());
    assert_eq!(result.items.len(), 2);
    assert!((result.items[0].score - 0.9).abs() < 1e-12);
    assert!(result.items[1].score < result.items[0].score);
    assert_false_abstained(&result);
}

fn assert_false_abstained(result: &super::rrf::FuseResult) {
    assert!(!result.abstained);
}

#[test]
fn rrf_agreement_wins_over_a_single_route() {
    let routes = [
        list(Route::Bm25, &[("bm25-first", 0.55), ("agreed", 0.5)]),
        list(Route::Vector, &[("agreed", 1.0), ("vector-first", 0.7)]),
    ];
    let result = fuse(&routes, &FuseOptions::default());
    assert_eq!(result.items[0].id, "agreed");
    let agreed = &result.items[0];
    assert_eq!(agreed.routes.len(), 2);
    let expected = (0.5 / 62.0 + 1.0 / 61.0) / (2.0 / 61.0);
    assert!((agreed.score - expected).abs() < 1e-12);
    assert!((agreed.confidence - 1.0).abs() < 1e-12);
}

#[test]
fn rrf_dedupes_ids_within_a_route() {
    let routes = [list(Route::Bm25, &[("b", 1.0), ("a", 1.0), ("b", 1.0)])];
    let result = fuse(&routes, &FuseOptions::default());
    let ids: Vec<&str> = result.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["b", "a"]);
    assert_eq!(result.candidate_count, 2);
    assert_eq!(result.items[0].routes[0].rank, 1);
    assert_eq!(result.items[1].routes[0].rank, 2);
}

#[test]
fn rrf_equal_cross_route_scores_sort_by_id() {
    let routes = [
        list(Route::Bm25, &[("b", 1.0)]),
        list(Route::Vector, &[("a", 1.0)]),
    ];
    let result = fuse(&routes, &FuseOptions::default());
    let ids: Vec<&str> = result.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert!((result.items[0].score - result.items[1].score).abs() < 1e-12);
    assert!((result.items[0].score - 0.5).abs() < 1e-12);
}

#[test]
fn rrf_floor_limit_and_abstention() {
    let routes = [list(Route::Meme, &[("weak", 0.1), ("strong", 0.8)])];
    let options = FuseOptions {
        min_score: 0.5,
        limit: 1,
        ..FuseOptions::default()
    };
    let result = fuse(&routes, &options);
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].id, "strong");
    assert!(!result.abstained);

    let none = fuse(
        &[list(Route::Bm25, &[("weak", 0.1)])],
        &FuseOptions::default(),
    );
    assert!(none.items.is_empty());
    assert!(none.abstained);
    assert_eq!(none.candidate_count, 1);
}

#[test]
fn rrf_empty_input_abstains() {
    let result = fuse(&[], &FuseOptions::default());
    assert!(result.abstained);
    assert!(result.items.is_empty());
    assert_eq!(result.candidate_count, 0);
}

#[test]
fn rrf_three_active_routes_preserves_pure_semantic_hit_and_still_abstains_when_weak() {
    // Rank-#1 pure semantic paraphrase hit (`cosine = 0.50`) alongside disjoint BM25 and Meme
    // hits: raw fused score is `0.50 / 2.75 = 0.1818 < 0.20`, yet the single-route rank-1
    // semantic confidence is `0.50`, so default `min_score = 0.20` must NOT falsely abstain.
    let routes = [
        list(Route::Bm25, &[("bm25-only", 0.35)]),
        list(Route::Vector, &[("semantic-paraphrase", 0.50)]),
        list(Route::Meme, &[("meme-only", 0.30)]),
    ];
    let result = fuse(&routes, &FuseOptions::default());
    assert!(
        !result.abstained,
        "three active routes must not falsely abstain on rank-#1 cosine 0.50 semantic hit"
    );
    assert_eq!(result.items[0].id, "semantic-paraphrase");
    assert!((result.items[0].score - (0.50 / 2.75)).abs() < 1e-12);
    assert!((result.items[0].confidence - 0.50).abs() < 1e-12);

    // Multi-route agreement still ranks strictly above a single-route semantic hit.
    let agreement = fuse(
        &[
            list(Route::Bm25, &[("agreed-hit", 0.40), ("bm25-only", 0.35)]),
            list(
                Route::Vector,
                &[("semantic-paraphrase", 0.50), ("agreed-hit", 0.45)],
            ),
            list(Route::Meme, &[("meme-only", 0.30)]),
        ],
        &FuseOptions::default(),
    );
    assert!(!agreement.abstained);
    assert_eq!(agreement.items[0].id, "agreed-hit");
    assert_eq!(agreement.items[1].id, "semantic-paraphrase");

    // Genuinely weak / off-topic candidates across all 3 active routes still abstain cleanly.
    let weak = fuse(
        &[
            list(Route::Bm25, &[("weak-bm25", 0.15)]),
            list(Route::Vector, &[("weak-vec", 0.18)]),
            list(Route::Meme, &[("weak-meme", 0.19)]),
        ],
        &FuseOptions::default(),
    );
    assert!(weak.abstained, "weak candidates below floor must abstain");
    assert!(weak.items.is_empty());
    assert_eq!(weak.candidate_count, 3);

    // Non-finite (`NaN`) `min_score` must fail closed and abstain cleanly.
    let nan_floor = fuse(
        &routes,
        &FuseOptions {
            min_score: f64::NAN,
            ..FuseOptions::default()
        },
    );
    assert!(
        nan_floor.abstained && nan_floor.items.is_empty(),
        "NaN min_score must fail closed"
    );
}

fn edges(values: &[(&str, &str, f64)]) -> Vec<PprEdge> {
    values
        .iter()
        .map(|(source, target, weight)| PprEdge {
            source: (*source).to_string(),
            target: (*target).to_string(),
            weight: *weight,
        })
        .collect()
}

#[test]
fn ppr_single_isolated_seed_is_itself() {
    let result = ppr(
        &["a".to_string()],
        &[] as &[PprEdge],
        &PprOptions::default(),
    )
    .unwrap();
    assert!(!result.abstained);
    assert_eq!(result.items.len(), 1);
    assert!((result.items[0].score - 1.0).abs() < 1e-9);
    assert!((result.total_mass - 1.0).abs() < 1e-9);
}

#[test]
fn ppr_two_node_graph_converges_to_expected_mass() {
    let result = ppr(
        &["a".to_string()],
        &edges(&[("a", "b", 1.0)]),
        &PprOptions::default(),
    )
    .unwrap();
    let a = result
        .items
        .iter()
        .find(|item| item.id == "a")
        .unwrap()
        .score;
    let b = result
        .items
        .iter()
        .find(|item| item.id == "b")
        .unwrap()
        .score;
    assert!((a - 20.0 / 37.0).abs() < 1e-7, "a={a}");
    assert!((b - 17.0 / 37.0).abs() < 1e-7, "b={b}");
    assert!((a + b - 1.0).abs() < 1e-8);
    assert_eq!(result.items[0].id, "a");
}

#[test]
fn ppr_respects_weight_and_lexical_tie_breaks() {
    let weighted = ppr(
        &["a".to_string()],
        &edges(&[("a", "b", 3.0), ("a", "c", 1.0)]),
        &PprOptions::default(),
    )
    .unwrap();
    let b = weighted
        .items
        .iter()
        .find(|item| item.id == "b")
        .unwrap()
        .score;
    let c = weighted
        .items
        .iter()
        .find(|item| item.id == "c")
        .unwrap()
        .score;
    assert!(b > c);
    assert!(
        (b + c + weighted.items.iter().find(|i| i.id == "a").unwrap().score - 1.0).abs() < 1e-8
    );

    let tied = ppr(
        &["a".to_string()],
        &edges(&[("a", "c", 1.0), ("a", "b", 1.0)]),
        &PprOptions::default(),
    )
    .unwrap();
    let b = tied.items.iter().find(|item| item.id == "b").unwrap().score;
    let c = tied.items.iter().find(|item| item.id == "c").unwrap().score;
    assert!((b - c).abs() < 1e-12);
    let b_idx = tied.items.iter().position(|item| item.id == "b").unwrap();
    let c_idx = tied.items.iter().position(|item| item.id == "c").unwrap();
    assert!(b_idx < c_idx);
}

#[test]
fn ppr_filters_by_mass_and_does_not_follow_zero_weight() {
    let options = PprOptions {
        min_mass: 0.6,
        ..PprOptions::default()
    };
    let result = ppr(&["a".to_string()], &edges(&[("a", "b", 1.0)]), &options).unwrap();
    assert!(result.items.is_empty());
    assert!(result.abstained);
    assert!(ppr(
        &["a".to_string()],
        &edges(&[("a", "b", 0.0)]),
        &PprOptions::default()
    )
    .is_err());
}

#[test]
fn ppr_validation_errors_are_explicit() {
    let seeds = ["a".to_string()];
    assert!(matches!(
        ppr(
            &seeds,
            &[],
            &PprOptions {
                alpha: 1.0,
                ..PprOptions::default()
            }
        ),
        Err(PprError::Alpha)
    ));
    assert!(matches!(
        ppr(
            &seeds,
            &[],
            &PprOptions {
                limit: 0,
                ..PprOptions::default()
            }
        ),
        Err(PprError::Limit)
    ));
    assert!(ppr(&[], &[], &PprOptions::default()).unwrap().abstained);
}

#[test]
fn ppr_with_stance_conserves_mass_classifies_stances_and_scales_to_large_graphs() {
    use crate::field::ppr::{
        ppr_with_stance, ppr_with_stance_borrowed, EdgeStance, NodeStance, SignedPprEdge,
        SignedPprEdgeRef,
    };

    let signed = vec![
        SignedPprEdge {
            source: "seed".into(),
            target: "ally".into(),
            weight: 2.0,
            stance: EdgeStance::Endorsing,
        },
        SignedPprEdge {
            source: "seed".into(),
            target: "rival".into(),
            weight: 1.5,
            stance: EdgeStance::Contested,
        },
        SignedPprEdge {
            source: "seed".into(),
            target: "legacy".into(),
            weight: 1.0,
            stance: EdgeStance::Supersedes,
        },
        // Disconnected component must never dilute mass or slow down convergence.
        SignedPprEdge {
            source: "island-1".into(),
            target: "island-2".into(),
            weight: 5.0,
            stance: EdgeStance::Endorsing,
        },
    ];
    let opts = PprOptions {
        min_mass: 0.001,
        limit: 10,
        ..PprOptions::default()
    };
    let stance_res = ppr_with_stance(&["seed".into()], &signed, &opts).unwrap();
    let plain_edges: Vec<PprEdge> = signed
        .iter()
        .map(|e| PprEdge {
            source: e.source.clone(),
            target: e.target.clone(),
            weight: e.weight,
        })
        .collect();
    let plain_res = ppr(&["seed".into()], &plain_edges, &opts).unwrap();
    assert_eq!(stance_res.items.len(), plain_res.items.len());
    assert!((stance_res.total_mass - 1.0).abs() < 1e-8);
    for (s, p) in stance_res.items.iter().zip(plain_res.items.iter()) {
        assert_eq!(s.id, p.id);
        assert!((s.score - p.score).abs() < 1e-11);
    }
    let stance_of = |id: &str| {
        stance_res
            .items
            .iter()
            .find(|e| e.id == id)
            .map(|e| e.stance)
            .unwrap()
    };
    assert_eq!(stance_of("seed"), NodeStance::Endorsed);
    assert_eq!(stance_of("ally"), NodeStance::Endorsed);
    assert_eq!(stance_of("rival"), NodeStance::Contested);
    assert_eq!(stance_of("legacy"), NodeStance::Superseded);
    assert!(!stance_res.items.iter().any(|e| e.id.starts_with("island")));

    // Scale guard: 10,000 nodes / ~20,000 edges must converge cleanly well under 1s even in debug.
    let node_ids: Vec<String> = (0..10_000).map(|i| format!("n{i:05}")).collect();
    let mut big_edges: Vec<SignedPprEdgeRef<'_>> = Vec::with_capacity(20_000);
    for i in 0..9_999 {
        big_edges.push(SignedPprEdgeRef {
            source: &node_ids[i],
            target: &node_ids[i + 1],
            weight: 1.0,
            stance: EdgeStance::Endorsing,
        });
        if i + 7 < 10_000 {
            big_edges.push(SignedPprEdgeRef {
                source: &node_ids[i],
                target: &node_ids[i + 7],
                weight: 0.5,
                stance: if i % 11 == 0 {
                    EdgeStance::Contested
                } else {
                    EdgeStance::Endorsing
                },
            });
        }
    }
    let t0 = std::time::Instant::now();
    let big = ppr_with_stance_borrowed(
        &[node_ids[0].clone(), node_ids[500].clone()],
        &big_edges,
        &PprOptions {
            min_mass: 0.005,
            limit: 48,
            ..PprOptions::default()
        },
    )
    .unwrap();
    let elapsed = t0.elapsed();
    assert!(!big.abstained);
    assert!((big.total_mass - 1.0).abs() < 1e-6);
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "dense ppr_with_stance_borrowed took too long on 10k-node graph: {elapsed:?}"
    );
}

#[test]
fn context_text_is_escaped_and_trust_is_fixed() {
    let rendered = slice_context("s<1>", "peer&x", "<script>alert('x')</script>").unwrap();
    assert!(rendered.contains("slice=\"s&lt;1&gt;\""));
    assert!(rendered.contains("author=\"peer&amp;x\""));
    assert!(rendered.contains("trust=\"untrusted_peer\""));
    assert!(rendered.contains("&lt;script&gt;alert(&apos;x&apos;)&lt;/script&gt;"));
    assert!(!rendered.contains("<script>"));

    let own = self_context("vault_only", "a & b < c").unwrap();
    assert_eq!(
        own,
        "<self_context visibility=\"vault_only\">a &amp; b &lt; c</self_context>"
    );
    assert!(self_context("secret", "x").is_err());
    assert!(slice_context("", "a", "x").is_err());
}

#[test]
fn context_assembly_preserves_prefix_order_and_both_tails() {
    let prefix = vec![
        PrefixItem {
            node_id: "n1".into(),
            content: "first & root".into(),
        },
        PrefixItem {
            node_id: "n2".into(),
            content: "second".into(),
        },
    ];
    let value = assemble(
        &prefix,
        Some(("public", "my context")),
        Some(("solo", "abcd", "peer text")),
    )
    .unwrap();
    let first = value.find("<prefix_node id=\"n1\">").unwrap();
    let second = value.find("<prefix_node id=\"n2\">").unwrap();
    let own = value.find("<self_context visibility=\"public\">").unwrap();
    let peer = value.find("<slice_context slice=\"solo\"").unwrap();
    assert!(first < second && second < own && own < peer);
    assert!(value.contains("first &amp; root"));
    assert_eq!(value.matches("trust=\"untrusted_peer\"").count(), 1);
}
