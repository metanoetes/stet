//! Routine full-corpus taste reanalysis policy tests.

use stet_vault::lineage::{ReanalysisPolicy, ReanalysisReason};
use stet_vault::store::*;

const HUMAN: [u8; 32] = [0x11; 32];
const KEY_BYTES: [u8; 32] = [0x71; 32];

fn setup() -> Vault {
    let vault = Vault::open_in_memory(Key::from_bytes(KEY_BYTES)).unwrap();
    vault
        .create_actor(NewActor {
            pubkey: HUMAN,
            kind: ActorKind::Human,
            label: "author".into(),
            parent_pubkey: None,
            created_at: 1,
        })
        .unwrap();
    vault
        .create_post(NewPost {
            post_id: "p_voice".into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "stet".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 10,
        })
        .unwrap();
    append_text(&vault, None, 1, "A first sentence.");
    vault
}

fn append_text(vault: &Vault, base: Option<i64>, hash: u8, text: &str) -> i64 {
    vault
        .append_change(NewChange {
            post_id: "p_voice".into(),
            author_pubkey: HUMAN,
            change_hash: [hash; 32],
            heads: vec![format!("h-{hash}")],
            change_bytes: vec![hash],
            created_at: 20 + hash as i64,
            base_tx_id: base,
            nodes: Some(vec![NodeInput {
                node_id: "n_voice".into(),
                ordinal: 0,
                kind: NodeKind::Paragraph,
                text: text.into(),
                attribution_json: "[]".into(),
            }]),
        })
        .unwrap()
        .tx_id()
        .unwrap()
}

#[test]
fn reanalysis_is_debounced_on_corpus_change_and_ages_out_daily() {
    let vault = setup();
    let policy = ReanalysisPolicy::default();

    // First pass: no snapshot yet.
    let first = vault
        .reanalyze_taste_if_due("document", "p_voice", 1_000_000, "ts_1", &policy, false)
        .unwrap()
        .expect("first pass is due");
    assert_eq!(first.created_at, 1_000_000);
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 1);

    // Same corpus inside the debounce window is not re-run.
    assert!(vault
        .reanalyze_taste_if_due("document", "p_voice", 1_000_001, "ts_1b", &policy, false)
        .unwrap()
        .is_none());

    // Editing the corpus changes the watermark but the 5-minute debounce still holds.
    append_text(
        &vault,
        Some(1),
        2,
        "A much clearer sentence with new diction.",
    );
    assert!(vault
        .reanalyze_taste_if_due("document", "p_voice", 1_100_000, "ts_2", &policy, false)
        .unwrap()
        .is_none());
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 1);

    // At the gate the new watermark earns a fresh snapshot.
    let second = vault
        .reanalyze_taste_if_due("document", "p_voice", 1_300_000, "ts_2", &policy, false)
        .unwrap()
        .expect("corpus change is due after debounce");
    assert_eq!(second.snapshot_id, "ts_2");
    assert_ne!(first.corpus_watermark, second.corpus_watermark);
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 2);

    // Unchanged corpus: the next routine pass is a day later, not sooner.
    assert!(vault
        .reanalyze_taste_if_due(
            "document",
            "p_voice",
            1_300_000 + 86_399_999,
            "ts_3",
            &policy,
            false,
        )
        .unwrap()
        .is_none());
    let third = vault
        .reanalyze_taste_if_due(
            "document",
            "p_voice",
            1_300_000 + 86_400_000,
            "ts_3",
            &policy,
            false,
        )
        .unwrap()
        .expect("daily max-age re-check returns the immutable profile");
    assert_eq!(third.snapshot_id, "ts_2");
    assert_eq!(third.created_at, 1_300_000);
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 2);

    // A manual request with identical content returns the existing immutable snapshot, no duplicate.
    let manual = vault
        .reanalyze_taste_if_due("document", "p_voice", 1_400_000, "ts_manual", &policy, true)
        .unwrap()
        .expect("manual succeeds with the current snapshot");
    assert_eq!(manual.snapshot_id, "ts_2");
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 2);
    assert_eq!(manual.corpus_watermark, third.corpus_watermark);

    // The pure decision's reason is observable for the due paths.
    let decision = stet_vault::lineage::decide_taste_reanalysis(
        1_000_000,
        Some(&first),
        &first.corpus_watermark,
        &policy,
        false,
    );
    assert_eq!(
        decision,
        stet_vault::lineage::ReanalysisDecision::NotDue {
            next_due_ms: Some(1_000_000 + 86_400_000)
        }
    );
    let decision = stet_vault::lineage::decide_taste_reanalysis(
        1_300_000,
        Some(&first),
        &second.corpus_watermark,
        &policy,
        false,
    );
    assert_eq!(
        decision,
        stet_vault::lineage::ReanalysisDecision::Due(ReanalysisReason::CorpusChanged)
    );
    vault.close().unwrap();
}
