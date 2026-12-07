// Included into `workers::l3` by `include!`, after `l3_tests.rs`, so it shares that file's `Harness`, `Scripted` and
// helpers. Phase 3 B2: the taste profile, against real rows.
//
// These run on a real vault with real Layer 1 events, real Layer 2 bursts and (after a scripted pass) real Layer 3
// lineage, so "a reset deleted nothing" is a comparison of rows the app itself wrote.

use crate::core::taste::{DocScope, ResetTarget, Scope as TasteScope, TasteError, TraitState};
use crate::store::taste::TraitStatus;
use crate::store::vault::AckRx;

type RowDump = Vec<Vec<rusqlite::types::Value>>;

fn ack(rx: AckRx) {
    rx.blocking_recv().unwrap().unwrap();
}

#[allow(clippy::too_many_arguments)]
fn seed_trait(
    side: &Connection,
    scope: &str,
    doc: Option<&str>,
    statement: &str,
    observed_ms: i64,
    weight: f64,
    state: &str,
    lineage_ids: &[String],
) -> i64 {
    let ranges: Vec<Value> = lineage_ids.iter().map(|_| json!([1, 3])).collect();
    let evidence = json!({ "lineage_ids": lineage_ids, "tx_ranges": ranges }).to_string();
    side.query_row(
        "INSERT INTO taste_traits (scope, doc_id, statement, evidence_json, observed_from_tx, observed_ms, weight, state, state_ms, model_id)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, 'llama3.2:latest') RETURNING trait_id",
        rusqlite::params![scope, doc, statement, evidence, observed_ms, weight, state, (state != "active").then_some(observed_ms + 1)],
        |r| r.get(0),
    )
    .unwrap()
}

/// Every row of the tables a reset must never touch, with their counts.
fn history_snapshot(h: &Harness) -> Vec<(String, i64, RowDump)> {
    let conn = h.reader();
    ["l1_events", "l2_bursts", "l3_lineage", "l3_jobs", "am_changes", "nodes"]
        .iter()
        .map(|t| {
            let mut stmt = conn.prepare(&format!("SELECT * FROM {t}")).unwrap();
            let n = stmt.column_count();
            let rows: RowDump = stmt
                .query_map([], |r| (0..n).map(|i| r.get::<_, rusqlite::types::Value>(i)).collect::<rusqlite::Result<Vec<_>>>())
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            (t.to_string(), rows.len() as i64, rows)
        })
        .collect()
}

fn lineage_ids(h: &Harness) -> Vec<String> {
    let conn = h.reader();
    let mut stmt = conn.prepare("SELECT lineage_id FROM l3_lineage ORDER BY lineage_id").unwrap();
    stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Three paragraphs extracted: 3 jobs done, 3 lineage rows.
fn harness_with_lineage() -> Harness {
    let h = harness(3);
    h.enable(true);
    let t = Scripted::new([good_reply(B, 2), good_reply(A, 1), good_reply(C, 3)]);
    assert_eq!(run_pass(&h.env(&t, L3Config::default()), 700).unwrap().done, 3);
    assert_eq!(h.count("l3_lineage"), 3);
    h
}

fn status_of(p: &crate::store::taste::TasteProfileOut, id: i64) -> TraitStatus {
    p.traits.iter().find(|t| t.trait_id == id).unwrap().status
}

fn docs_reset_column(h: &Harness) -> Option<i64> {
    h.reader().query_row("SELECT taste_reset_at FROM docs WHERE doc_id = ?1", [&h.doc_id], |r| r.get(0)).unwrap()
}

#[test]
fn reset_is_a_watermark_not_a_delete() {
    let h = harness_with_lineage();
    let side = h.side_writer();
    let cited = lineage_ids(&h);
    // Traits observed at 1_000 / 1_500 / 2_000, citing the REAL lineage rows the pass wrote.
    let a = seed_trait(&side, "global", None, "tightens openings", 1_000, 1.0, "active", &cited[..2]);
    let b = seed_trait(&side, "global", None, "prefers concrete nouns", 2_000, 2.0, "pinned", &cited[1..]);
    let c = seed_trait(&side, "global", None, "avoids adverbs", 1_500, 1.0, "muted", &cited[..1]);
    drop(side);

    let before = history_snapshot(&h);
    assert!(
        before.iter().all(|(_, n, _)| *n > 0),
        "every history table is populated, or this proves nothing: {:?}",
        before.iter().map(|(t, n, _)| (t.as_str(), *n)).collect::<Vec<_>>()
    );
    let p0 = h.vault.taste_profile(&h.doc_id, 5_000).unwrap();
    assert_eq!(p0.effective.traits.len(), 2, "before the reset the active and the pinned trait are in force");
    assert_eq!((p0.settings.global_reset_at_ms, docs_reset_column(&h)), (None, None));

    // ---- the global reset
    ack(h.vault.taste_reset(ResetTarget::Global, 9_000).unwrap());

    // 1. Not one history row changed, was added or went missing: same counts, same rows, value for value.
    assert_eq!(history_snapshot(&h), before, "l1_events / l2_bursts / l3_lineage / l3_jobs / am_changes / nodes are untouched");
    for (table, n, _) in &before {
        assert_eq!(h.count(table), *n, "{table} row count");
    }
    // 2. Every trait is still there (present but filtered), with its evidence, and the evidence still resolves.
    assert_eq!(h.count("taste_traits"), 3);
    let p = h.vault.taste_profile(&h.doc_id, 10_000).unwrap();
    assert_eq!(p.settings.global_reset_at_ms, Some(9_000), "the watermark moved");
    assert!(p.effective.traits.is_empty(), "no trait is in force after the reset");
    assert_eq!((status_of(&p, a), status_of(&p, b), status_of(&p, c)), (TraitStatus::SetAside, TraitStatus::SetAside, TraitStatus::Muted));
    let state_of = |id: i64| -> String { h.reader().query_row("SELECT state FROM taste_traits WHERE trait_id = ?1", [id], |r| r.get(0)).unwrap() };
    assert_eq!((state_of(a).as_str(), state_of(b).as_str(), state_of(c).as_str()), ("active", "pinned", "muted"), "a reset changes no trait's state");
    for t in &p.traits {
        assert!(t.evidence_count > 0, "evidence survives the reset");
        for id in &t.evidence.lineage_ids {
            assert!(cited.contains(id), "{id} is a real lineage row");
        }
    }
    let ghost = lineage_for_node(&h.reader(), &h.doc_id, A).unwrap();
    assert_eq!(ghost.len(), 1, "Ghost View's per-paragraph lineage resolves exactly as before");
    // 3. Reversible in the only sense that matters: put the watermark back and the traits that satisfy the predicate return.
    h.side_writer().execute("UPDATE taste_settings SET reset_at_ms = 500 WHERE scope = 'global'", []).unwrap();
    assert_eq!(h.vault.taste_profile(&h.doc_id, 10_000).unwrap().effective.traits.len(), 2);
    h.side_writer().execute("UPDATE taste_settings SET reset_at_ms = 9000 WHERE scope = 'global'", []).unwrap();

    // ---- `docs.taste_reset_at` is the DOCUMENT watermark: a document reset moves it (and mirrors taste_settings);
    //      a global reset deliberately does not, which is what keeps document traits out of a global reset's reach.
    assert_eq!(docs_reset_column(&h), None, "the global reset above left the per-document watermark alone");
    ack(h.vault.taste_reset(ResetTarget::Document(h.doc_id.clone()), 9_500).unwrap());
    assert_eq!(docs_reset_column(&h), Some(9_500), "docs.taste_reset_at moved with the document reset");
    assert_eq!(h.vault.taste_profile(&h.doc_id, 10_000).unwrap().settings.doc_reset_at_ms, Some(9_500));
    assert_eq!(history_snapshot(&h), before, "and neither reset deleted anything");
}

#[test]
fn doc_reset_is_scoped() {
    let seed = |h: &Harness| {
        let side = h.side_writer();
        let g = seed_trait(&side, "global", None, "a global voice", 100, 1.0, "active", &[]);
        let d = seed_trait(&side, "document", Some(&h.doc_id), "this essay's voice", 100, 1.0, "active", &[]);
        (g, d)
    };

    // (a) a DOCUMENT reset does not deactivate global traits
    let h = harness(1);
    let (g, d) = seed(&h);
    assert_eq!(h.vault.taste_profile(&h.doc_id, 1_000).unwrap().effective.traits.len(), 2);
    ack(h.vault.taste_reset(ResetTarget::Document(h.doc_id.clone()), 500).unwrap());
    let p = h.vault.taste_profile(&h.doc_id, 1_000).unwrap();
    assert_eq!(p.effective.traits.iter().map(|t| t.trait_id).collect::<Vec<_>>(), vec![g], "the global trait is still in force");
    assert_eq!((p.settings.global_reset_at_ms, p.settings.doc_reset_at_ms), (None, Some(500)));
    assert_eq!(status_of(&p, d), TraitStatus::SetAside);

    // (b) ...and a GLOBAL reset does not deactivate document traits
    let h = harness(1);
    let (g, d) = seed(&h);
    ack(h.vault.taste_reset(ResetTarget::Global, 500).unwrap());
    let p = h.vault.taste_profile(&h.doc_id, 1_000).unwrap();
    assert_eq!(p.effective.traits.iter().map(|t| t.trait_id).collect::<Vec<_>>(), vec![d], "the document trait is still in force");
    assert_eq!(status_of(&p, g), TraitStatus::SetAside);

    // (c) another document's reset is another document's business
    let other = crate::core::doc_id_from_bytes([0x55; 16]);
    ack(h.vault.taste_reset(ResetTarget::Document(other.clone()), 9_999).unwrap());
    assert_eq!(h.vault.taste_profile(&h.doc_id, 10_000).unwrap().settings.doc_reset_at_ms, None);
    assert_eq!(h.vault.taste_profile(&other, 10_000).unwrap().settings.doc_reset_at_ms, Some(9_999));
}

#[test]
fn rule_retire_is_soft() {
    let h = harness(1);
    let add = |text: &str, prio: i64, now: i64| ack(h.vault.taste_add_rule(&h.doc_id, TasteScope::Global, text, prio, now).unwrap());
    add("never use the word \"suddenly\"", 5, 100);
    add("third person only", 9, 101);
    let p = h.vault.taste_profile(&h.doc_id, 1_000).unwrap();
    let texts = |p: &crate::store::taste::TasteProfileOut| p.effective.rules.iter().map(|r| r.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&p), vec!["third person only".to_string(), "never use the word \"suddenly\"".to_string()]);

    let rule_id = p.rules.iter().find(|r| r.text.starts_with("never")).unwrap().rule_id;
    ack(h.vault.taste_retire_rule(rule_id, 2_000).unwrap().expect("a live rule retires"));
    let p = h.vault.taste_profile(&h.doc_id, 3_000).unwrap();
    assert_eq!(texts(&p), vec!["third person only".to_string()], "a retired rule is not in the context");
    assert_eq!(h.count("author_rules"), 2, "the row remains");
    let kept = p.rules.iter().find(|r| r.rule_id == rule_id).unwrap();
    assert_eq!((kept.retired_ms, kept.live, kept.text.as_str()), (Some(2_000), false, "never use the word \"suddenly\""));

    // Idempotent: retiring again writes nothing and keeps the first retirement time.
    let seq = h.commit_seq();
    assert!(h.vault.taste_retire_rule(rule_id, 4_000).unwrap().is_none());
    assert_eq!(h.commit_seq(), seq, "no commit for a no-op");
    assert!(matches!(h.vault.taste_retire_rule(9_999, 5), Err(StoreError::Taste(TasteError::RuleNotFound(9_999)))));
    // A reset does not retire or hide an Author Rule.
    ack(h.vault.taste_reset(ResetTarget::Global, 9_000).unwrap());
    assert_eq!(h.vault.taste_profile(&h.doc_id, 10_000).unwrap().effective.rules.len(), 1);
}

#[test]
fn a_document_rule_can_be_written_before_the_documents_first_keystroke() {
    // The default document id is minted at launch but its `docs` row only exists once a change is appended.
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(&dir.path().join("stet.db"), Key::from_bytes([0x42; 32]), &MemKs::default(), 100, [0x09; 16]).unwrap();
    let doc = vault.default_doc_id().to_string();
    assert_eq!(vault.taste_profile(&doc, 1).unwrap().settings.doc_scope, "global", "no row yet reads as the default");
    ack(vault.doc_set_taste_scope(&doc, DocScope::DocumentOnly, 10).unwrap().unwrap());
    ack(vault.taste_add_rule(&doc, TasteScope::Document, "no em-dashes", 0, 11).unwrap());
    ack(vault.taste_reset(ResetTarget::Document(doc.clone()), 12).unwrap());
    let p = vault.taste_profile(&doc, 20).unwrap();
    assert_eq!((p.settings.doc_scope, p.settings.doc_reset_at_ms, p.effective.rules.len()), ("document_only", Some(12), 1));
}

#[test]
fn taste_writes_are_idempotent_and_a_refusal_costs_no_commit() {
    let h = harness(1);
    let side = h.side_writer();
    let g = seed_trait(&side, "global", None, "a global voice", 100, 1.0, "active", &[]);
    let other = crate::core::doc_id_from_bytes([0x66; 16]);
    side.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, '', 1)", [&other]).unwrap();
    let foreign = seed_trait(&side, "document", Some(&other), "someone else's voice", 100, 1.0, "active", &[]);
    drop(side);

    let seq = h.commit_seq();
    let set = |id: i64, to: TraitState, now: i64| h.vault.taste_set_trait_state(&h.doc_id, id, to, now);
    ack(set(g, TraitState::Pinned, 200).unwrap().expect("first pin writes"));
    assert_eq!(h.commit_seq(), seq + 1);
    assert!(set(g, TraitState::Pinned, 300).unwrap().is_none(), "pinning a pinned trait is a no-op");
    ack(set(g, TraitState::Active, 300).unwrap().unwrap());
    assert!(set(g, TraitState::Active, 400).unwrap().is_none(), "unpinning an active trait is a no-op");
    let row = |id: i64| -> (String, Option<i64>) {
        h.reader().query_row("SELECT state, state_ms FROM taste_traits WHERE trait_id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    assert_eq!(row(g), ("active".to_string(), None), "an active trait has no state_ms");
    ack(set(g, TraitState::Muted, 500).unwrap().unwrap());
    assert_eq!(row(g), ("muted".to_string(), Some(500)), "state_ms records when");
    assert!(set(g, TraitState::Muted, 600).unwrap().is_none());

    let seq = h.commit_seq();
    assert!(matches!(set(foreign, TraitState::Muted, 1), Err(StoreError::Taste(TasteError::CrossScope(_)))), "another document's trait");
    assert!(matches!(set(12_345, TraitState::Muted, 1), Err(StoreError::Taste(TasteError::TraitNotFound(12_345)))));
    assert!(matches!(h.vault.taste_add_rule(&h.doc_id, TasteScope::Global, "   ", 0, 1), Err(StoreError::Taste(TasteError::EmptyText))));
    assert_eq!(h.commit_seq(), seq, "a refused request queues nothing");
    assert_eq!(h.count("taste_traits"), 2);

    // Scope: setting the scope a document already has writes nothing.
    assert!(h.vault.doc_set_taste_scope(&h.doc_id, DocScope::Global, 1).unwrap().is_none());
    ack(h.vault.doc_set_taste_scope(&h.doc_id, DocScope::DocumentOnly, 2).unwrap().unwrap());
    assert!(h.vault.doc_set_taste_scope(&h.doc_id, DocScope::DocumentOnly, 3).unwrap().is_none());
    // Under document_only the global trait is no longer part of this document's profile, so it cannot be acted on from here.
    assert!(matches!(set(g, TraitState::Active, 9), Err(StoreError::Taste(TasteError::CrossScope(_)))));
}

#[test]
fn scope_excluded_blocks_extraction() {
    // Owed by B1, which gated on the column before it existed. It exists now, through the REAL migration and the REAL
    // command path (`doc_set_taste_scope`), not a side-connection ALTER.
    let h = harness(3);
    h.enable(true);
    let col: (String, i64, Option<String>) = h
        .reader()
        .query_row(
            "SELECT type, \"notnull\", dflt_value FROM pragma_table_info('docs') WHERE name = 'taste_scope'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(col, ("TEXT".into(), 1, Some("'global'".into())), "the column B1's gates switch on is the one 0004 created, named exactly that");
    assert!(crate::store::lineage::docs_have_taste_scope(&h.reader()).unwrap());

    ack(h.vault.doc_set_taste_scope(&h.doc_id, DocScope::Excluded, 50).unwrap().unwrap());
    let t = Scripted::new([]);
    let env = h.env(&t, L3Config::default());
    let seq = h.commit_seq();
    let report = run_pass(&env, 1).unwrap();
    assert_eq!(report, PassReport::default());
    assert_eq!(
        (h.count("l3_jobs"), h.count("l3_lineage"), t.calls(), h.commit_seq()),
        (0, 0, 0, seq),
        "an excluded document gets no l3_jobs row and nothing is sent"
    );

    // Revocable: back to global and it extracts.
    ack(h.vault.doc_set_taste_scope(&h.doc_id, DocScope::Global, 60).unwrap().unwrap());
    t.push(good_reply(B, 2));
    t.push(good_reply(A, 1));
    t.push(good_reply(C, 3));
    assert_eq!(run_pass(&env, 2).unwrap().done, 3);
}

#[test]
fn a_muted_trait_reaches_the_extractor_as_a_negative_constraint_and_unmuting_withdraws_it() {
    let h = harness(3);
    h.enable(true);
    let side = h.side_writer();
    let id = seed_trait(&side, "global", None, "favours long periodic sentences", 100, 1.0, "active", &[]);
    drop(side);

    let t = Scripted::new([good_reply(B, 2)]);
    let env = h.env(&t, L3Config { max_jobs_per_pass: 1, ..L3Config::default() });
    run_pass(&env, 1).unwrap();
    assert!(!t.prompt_text(0).contains("favours long periodic sentences"), "an active trait is not sent to Layer 3 (§2: sent: nothing)");

    ack(h.vault.taste_set_trait_state(&h.doc_id, id, TraitState::Muted, 10).unwrap().unwrap());
    t.push(good_reply(A, 1));
    run_pass(&env, 2).unwrap();
    let prompt = t.prompt_text(1);
    assert!(prompt.contains("Do not conclude that: favours long periodic sentences"), "the mute reached the very next call:\n{prompt}");

    ack(h.vault.taste_set_trait_state(&h.doc_id, id, TraitState::Active, 11).unwrap().unwrap());
    t.push(good_reply(C, 3));
    run_pass(&env, 3).unwrap();
    assert!(!t.prompt_text(2).contains("favours long periodic sentences"), "unmuting withdraws the constraint");
}
