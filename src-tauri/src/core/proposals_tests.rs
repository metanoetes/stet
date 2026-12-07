// Included into `core::proposals` by `include!`, so the tests are addressable as `core::proposals::<name>`.

fn h(c: char) -> String {
    c.to_string().repeat(64)
}

#[test]
fn staleness_fires_on_changed_heads() {
    assert_eq!(staleness(&[h('a')], "text", &[h('b')], Some("text")), Some(Staleness::HeadsChanged));
    assert_eq!(staleness(&[h('a')], "text", &[h('a'), h('b')], Some("text")), Some(Staleness::HeadsChanged));
}

#[test]
fn staleness_fires_on_changed_node_text_even_when_heads_match() {
    assert_eq!(staleness(&[h('a')], "text", &[h('a')], Some("other")), Some(Staleness::NodeTextChanged));
    // A node that is not a live paragraph any more is a changed node.
    assert_eq!(staleness(&[h('a')], "text", &[h('a')], None), Some(Staleness::NodeTextChanged));
}

#[test]
fn fresh_when_heads_and_text_match_and_heads_are_order_insensitive() {
    assert_eq!(staleness(&[h('a'), h('b')], "t", &[h('b'), h('a')], Some("t")), None);
}

#[test]
fn modify_needs_a_different_final_text() {
    assert_eq!(validate_resolution(Resolution::Modified, "p", Some("p")), Err(ProposalError::ModifyNeedsDifferentText));
    assert_eq!(validate_resolution(Resolution::Modified, "p", None), Err(ProposalError::ModifyNeedsDifferentText));
    assert_eq!(validate_resolution(Resolution::Modified, "p", Some("q")), Ok(Some("q".into())));
    assert_eq!(validate_resolution(Resolution::Accepted, "p", Some("q")), Err(ProposalError::FinalTextNotAllowed));
    assert_eq!(validate_resolution(Resolution::Dismissed, "p", Some("q")), Err(ProposalError::FinalTextNotAllowed));
    assert_eq!(validate_resolution(Resolution::Accepted, "p", None), Ok(None));
}

#[test]
fn a_proposal_is_one_paragraph() {
    assert_eq!(validate_paragraph_text("one\ntwo"), Ok(()));
    assert_eq!(validate_paragraph_text("one\n\ntwo"), Err(ProposalError::NotOneParagraph));
    assert_eq!(validate_paragraph_text("one\n \ntwo"), Err(ProposalError::NotOneParagraph));
    assert_eq!(validate_paragraph_text("   "), Err(ProposalError::EmptyText));
    assert_eq!(validate_new("same", "same", ""), Err(ProposalError::NothingToPropose));
    assert_eq!(validate_new("a", "b", ""), Ok(()));
}

#[test]
fn an_applied_change_must_be_human_and_built_on_the_base_heads() {
    let human = [7u8; 32];
    let agent = [9u8; 32];
    let ok = AppliedChange { doc_id: "d".into(), author: Some(human), deps: vec![h('a')] };
    assert_eq!(check_applied_change(&ok, "d", &human, &[h('a')]), Ok(()));
    let by_agent = AppliedChange { author: Some(agent), ..ok.clone() };
    assert_eq!(check_applied_change(&by_agent, "d", &human, &[h('a')]), Err(ProposalError::ChangeNotHuman));
    let unsigned = AppliedChange { author: None, ..ok.clone() };
    assert_eq!(check_applied_change(&unsigned, "d", &human, &[h('a')]), Err(ProposalError::ChangeNotHuman));
    assert_eq!(check_applied_change(&ok, "d", &human, &[h('b')]), Err(ProposalError::Stale(Staleness::HeadsChanged)));
    assert_eq!(check_applied_change(&ok, "other", &human, &[h('a')]), Err(ProposalError::ChangeMissing));
}

#[test]
fn text_diff_keeps_prefix_and_suffix_and_handles_multibyte() {
    let d = text_diff("the quick fox", "the slow fox");
    assert_eq!((d.prefix_chars, d.suffix_chars), (4, 4));
    assert_eq!((d.removed.as_str(), d.inserted.as_str()), ("quick", "slow"));
    let d = text_diff("café au lait", "café noir");
    assert_eq!(d.prefix_chars, 5);
    assert_eq!(text_diff("same", "same"), TextDiff { prefix_chars: 4, suffix_chars: 0, removed: String::new(), inserted: String::new() });
    // Overlap between prefix and suffix must not be counted twice.
    let d = text_diff("aa", "aaa");
    assert_eq!((d.prefix_chars + d.suffix_chars, d.removed.len(), d.inserted.len()), (2, 0, 1));
}

#[test]
fn both_diffs_of_a_modify_are_derivable_and_distinct() {
    let (before, proposed, fin) = ("the quick fox", "the slow fox", "the sluggish fox");
    let wanted = text_diff(before, proposed);
    let corrected = text_diff(proposed, fin);
    assert_eq!((wanted.removed.as_str(), wanted.inserted.as_str()), ("quick", "slow"));
    // "slow" → "sluggish" shares the prefix "sl", so the minimal span is "ow" → "uggish".
    assert_eq!((corrected.removed.as_str(), corrected.inserted.as_str()), ("ow", "uggish"));
    assert_ne!(wanted, corrected);
}

#[test]
fn the_l1_payload_names_the_right_texts() {
    assert_eq!(l1_payload(Resolution::Accepted, "b", "p", None), ("p".into(), "b".into()));
    assert_eq!(l1_payload(Resolution::Modified, "b", "p", Some("f")), ("f".into(), "p".into()));
    assert_eq!(l1_payload(Resolution::Dismissed, "b", "p", None), (String::new(), "p".into()));
}

#[test]
fn a_reply_is_parsed_strictly() {
    assert_eq!(parse_edit_reply("  better text \n", "old"), Ok("better text".into()));
    assert_eq!(parse_edit_reply("```\nbetter text\n```", "old"), Ok("better text".into()));
    assert_eq!(parse_edit_reply("```markdown\nbetter text\n```", "old"), Ok("better text".into()));
    assert!(matches!(parse_edit_reply("", "old"), Err(ProposalError::BadReply(_))));
    assert!(matches!(parse_edit_reply("one\n\ntwo", "old"), Err(ProposalError::BadReply(_))));
    assert_eq!(parse_edit_reply("old", "old"), Err(ProposalError::NothingToPropose));
}

#[test]
fn the_prompt_carries_the_paragraph_and_only_the_context_it_is_given() {
    let p = build_edit_prompt("tighten", "the paragraph", None);
    let all: String = p.messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("the paragraph") && all.contains("tighten"));
    assert!(!all.contains("known about this author"));
    let p = build_edit_prompt("tighten", "x", Some("prefers short sentences"));
    let all: String = p.messages.iter().map(|m| m.content.clone()).collect::<Vec<_>>().join("\n");
    assert!(all.contains("prefers short sentences"));
}
