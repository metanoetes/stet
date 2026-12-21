//! Scripted WP4 gate: synthetic L2 burst → L3 lineage → taste evidence → one gated margin card,
//! with a stale duplicate dropped and the accepted body change authored only by the human.
//!
//! This is the deterministic/scripted gate only. It proves the component boundaries and human
//! authorship, not a live model provider or a UI workflow.

use std::cell::RefCell;
use std::rc::Rc;

use serde_json::json;
use stet_vault::burst::{
    analyze, BurstEvent, BurstThresholds, DiffSnapshot, L1Edit, StructuralSignals,
};
use stet_vault::lineage::taste::{
    NewTasteEvidence, NewTasteSnapshot, TASTE_ALGORITHM_VERSION, TASTE_PROFILE_SCHEMA,
};
use stet_vault::lineage::{
    lineage_node_from_reply, parse_lineage_reply, select_recipe, ActiveModeRunner,
    ActiveModelRequest, ActiveModelTransport, ActiveProfile, CardDraft, LineageRequest, Recipe,
    RecipeContext,
};
use stet_vault::store::{
    ActorKind, CloseReason as StoreCloseReason, Key, MarginCardStatus, NewActor, NewBurst,
    NewChange, NewMarginCard, NewPost, NodeInput, NodeKind, Vault, Visibility,
};
use tempfile::tempdir;

const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];
const POST: &str = "p_gate";
const NODE: &str = "n_gate";
const TEXT_FINAL: &str = "Final concise line.";

fn make_actor(vault: &Vault, pubkey: [u8; 32], kind: ActorKind, parent: Option<[u8; 32]>) {
    vault
        .create_actor(NewActor {
            pubkey,
            kind,
            label: if kind == ActorKind::Human {
                "gate author"
            } else {
                "gate bot"
            }
            .into(),
            parent_pubkey: parent,
            created_at: 1_000,
        })
        .unwrap();
}

fn append_node(vault: &Vault, tx_base: Option<i64>, hash_byte: u8, text: &str) -> i64 {
    vault
        .append_change(NewChange {
            post_id: POST.into(),
            author_pubkey: HUMAN,
            change_hash: [hash_byte; 32],
            heads: vec![format!("h-{hash_byte}")],
            change_bytes: vec![hash_byte, 1, 2, 3],
            created_at: 1_100 + hash_byte as i64,
            base_tx_id: tx_base,
            nodes: Some(vec![NodeInput {
                node_id: NODE.into(),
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

fn delete_burst(tx_id: i64) -> DiffSnapshot {
    let event = BurstEvent {
        post_id: POST.into(),
        node_id: Some(NODE.into()),
        tx_id: Some(tx_id),
        hw_ts_us: 100,
        pulse: None,
        edit: Some(L1Edit {
            inserted: String::new(),
            deleted: "x".repeat(21),
        }),
        signals: StructuralSignals::default(),
    };
    let snapshots = analyze(&[event], &BurstThresholds::default(), 100);
    assert_eq!(snapshots.len(), 1, "one big-delete burst");
    snapshots[0].clone()
}

fn store_burst(vault: &Vault, snapshot: &DiffSnapshot) -> i64 {
    let close_reason = StoreCloseReason::parse(
        serde_json::to_value(snapshot.close_reason)
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    vault
        .insert_burst(NewBurst {
            post_id: snapshot.post_id.clone(),
            node_id: snapshot.node_id.clone().unwrap(),
            tx_first: snapshot.tx_first.unwrap(),
            tx_last: snapshot.tx_last.unwrap(),
            t_start_hw_us: snapshot.t_start_hw_us as i64,
            t_end_hw_us: snapshot.t_end_hw_us as i64,
            close_reason,
            high_friction: snapshot.high_friction,
            snapshot_json: serde_json::to_string(snapshot).unwrap(),
            created_at: 2_000,
        })
        .unwrap();
    vault.list_bursts(POST).unwrap()[0].burst_id
}

fn card_json(burst_id: i64, lineage_id: &str) -> String {
    json!({
        "action": "CARD",
        "card": {
            "kind": "comment",
            "target_node_id": NODE,
            "body": "The abandoned branch offered a quieter contrast.",
            "rationale": "It is still available without restoring it automatically.",
            "evidence": {"lineage_ids": [lineage_id], "burst_ids": [burst_id]}
        }
    })
    .to_string()
}

struct Scripted {
    gate: String,
    draft: String,
    gate_calls: usize,
    draft_calls: usize,
}

impl Scripted {
    fn new(gate: String, draft: String) -> Self {
        Self {
            gate,
            draft,
            gate_calls: 0,
            draft_calls: 0,
        }
    }
}

impl ActiveModelTransport for Scripted {
    fn gate(&mut self, _request: &ActiveModelRequest) -> Result<String, String> {
        self.gate_calls += 1;
        Ok(self.gate.clone())
    }

    fn draft(
        &mut self,
        _request: &ActiveModelRequest,
        _gate_card: &CardDraft,
    ) -> Result<String, String> {
        self.draft_calls += 1;
        Ok(self.draft.clone())
    }
}

struct StaleGate {
    state: Rc<RefCell<(i64, Option<String>)>>,
    gate_reply: String,
    gate_calls: usize,
    draft_calls: usize,
}

impl ActiveModelTransport for StaleGate {
    fn gate(&mut self, _request: &ActiveModelRequest) -> Result<String, String> {
        self.gate_calls += 1;
        self.state.borrow_mut().0 += 1; // simulate a human edit while the gate is in flight
        Ok(self.gate_reply.clone())
    }

    fn draft(
        &mut self,
        _request: &ActiveModelRequest,
        _gate_card: &CardDraft,
    ) -> Result<String, String> {
        self.draft_calls += 1;
        panic!("a stale gate must never call draft");
    }
}

#[test]
fn scripted_wp4_gate_persists_one_gated_card_after_drop_and_records_human_taste_update() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("wp4-gate.sqlite");
    let vault = Vault::open(&path, Key::from_bytes([0x77; 32])).unwrap();
    make_actor(&vault, HUMAN, ActorKind::Human, None);
    make_actor(&vault, BOT, ActorKind::Bot, Some(HUMAN));

    vault
        .create_post(NewPost {
            post_id: POST.into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "gate".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 1_000,
        })
        .unwrap();
    let tx1 = append_node(&vault, None, 1, "First draft with a phrase.");
    let tx2 = append_node(&vault, Some(tx1), 2, "A better turn of phrase.");
    let tx3 = append_node(&vault, Some(tx2), 3, TEXT_FINAL);

    // L2: real deterministic burst from a synthetic editing event.
    let snapshot = delete_burst(tx2);
    assert_eq!(snapshot.chars_deleted, 21);
    let burst_id = store_burst(&vault, &snapshot);
    assert_eq!(vault.list_bursts(POST).unwrap()[0].burst_id, burst_id);
    assert_eq!(vault.list_bursts(POST).unwrap().len(), 1);

    // L3: the model reply passes through the strict parser and immutable lineage store.
    let request = LineageRequest {
        post_id: POST.into(),
        node_id: NODE.into(),
        burst_id,
        tx_id: tx2,
        before_text: "First draft with a phrase.".into(),
        after_text: "A quieter branch, not the current line.".into(),
        burst_json: vault.list_bursts(POST).unwrap()[0].snapshot_json.clone(),
    };
    let reply = parse_lineage_reply(
        r#"{"action":"lineage","kind":"abandoned_branch","summary":"A quieter earlier branch still exists.","detail":"{\"scripted\":true}"}"#,
    )
    .unwrap()
    .unwrap();
    let lineage = lineage_node_from_reply(&request, Some(reply), "l_gate", 3_000).unwrap();
    vault.add_lineage_node(lineage).unwrap();
    assert_eq!(vault.list_lineage_nodes(POST).unwrap().len(), 1);

    // The four recipe facts are read back from storage, not manufactured from a separate fixture.
    let stored_burst = vault.list_bursts(POST).unwrap()[0].clone();
    let stored_snapshot: DiffSnapshot = serde_json::from_str(&stored_burst.snapshot_json).unwrap();
    let mut context = RecipeContext::new(POST, NODE, &stored_snapshot);
    context.current_text = Some(TEXT_FINAL.into());
    context.current_tx_id = tx3;
    context.lineage = vault.list_lineage_nodes(POST).unwrap();
    context.now_ms = 3_500;
    assert_eq!(
        select_recipe(&context, ActiveProfile::Revising),
        Some(Recipe::UndoFork)
    );

    let gate_card = card_json(burst_id, "l_gate");

    // A stale result is dropped as stale_tx and persists no card.
    let state = Rc::new(RefCell::new((tx3, Some(TEXT_FINAL.to_string()))));
    let mut stale_transport = StaleGate {
        state: state.clone(),
        gate_reply: gate_card.clone(),
        gate_calls: 0,
        draft_calls: 0,
    };
    let mut current = {
        let state = state.clone();
        move || state.borrow().clone()
    };
    let mut stale_runner = ActiveModeRunner::new(ActiveProfile::Revising);
    let stale = stale_runner.run_automatic(&context, &mut stale_transport, &mut current);
    assert!(matches!(
        stale,
        stet_vault::lineage::RunOutcome::StaleTx {
            recipe: Recipe::UndoFork
        }
    ));
    assert_eq!(stale_transport.gate_calls, 1);
    assert_eq!(stale_transport.draft_calls, 0);
    assert!(vault.list_margin_cards(POST).unwrap().is_empty());

    // Fresh arbitration: one gate CARD → one draft CARD → one persisted proposal.
    let mut runner = ActiveModeRunner::new(ActiveProfile::Revising);
    let mut transport = Scripted::new(gate_card.clone(), gate_card);
    let mut current = move || (tx3, Some(TEXT_FINAL.to_string()));
    let outcome = runner.run_automatic(&context, &mut transport, &mut current);
    let (recipe, card_id) = match outcome {
        stet_vault::lineage::RunOutcome::Proposed { recipe, card_id } => (recipe, card_id),
        other => panic!("expected one proposed card, got {other:?}"),
    };
    assert_eq!(recipe, Recipe::UndoFork);
    assert_eq!(transport.gate_calls, 1);
    assert_eq!(transport.draft_calls, 1);
    let draft = runner.card_draft(card_id).unwrap().clone();
    vault
        .add_margin_card(NewMarginCard {
            card_id: "mc_gate".into(),
            post_id: POST.into(),
            target_node_id: NODE.into(),
            author_pubkey: BOT,
            recipe: recipe.as_str().into(),
            kind: draft.kind.as_str().into(),
            body: draft.body.clone(),
            diff_from: draft.diff.as_ref().map(|diff| diff.from.clone()),
            diff_to: draft.diff.as_ref().map(|diff| diff.to.clone()),
            rationale: draft.rationale.clone(),
            evidence_json: json!({
                "lineage_ids": draft.lineage_ids,
                "burst_ids": draft.burst_ids
            })
            .to_string(),
            created_at: context.now_ms,
        })
        .unwrap();
    assert!(runner.link_persistent_card(card_id, "mc_gate"));
    assert_eq!(vault.list_margin_cards(POST).unwrap().len(), 1);
    assert_eq!(vault.count_unresolved_margin_cards(POST).unwrap(), 1);

    // Human Accept: the only new body change is human-authored and references a real tx.
    let accept_tx = vault
        .append_change(NewChange {
            post_id: POST.into(),
            author_pubkey: HUMAN,
            change_hash: [0xAA; 32],
            heads: vec!["human-accept".into()],
            change_bytes: vec![0xAA, 1, 2],
            created_at: 4_000,
            base_tx_id: Some(tx3),
            nodes: Some(vec![NodeInput {
                node_id: NODE.into(),
                ordinal: 0,
                kind: NodeKind::Paragraph,
                text: "Final concise line, accepted by the author.".into(),
                attribution_json: "[]".into(),
            }]),
        })
        .unwrap()
        .tx_id()
        .unwrap();
    vault
        .resolve_margin_card(
            "mc_gate",
            &HUMAN,
            MarginCardStatus::Accepted,
            Some(accept_tx),
            4_100,
        )
        .unwrap();
    assert!(runner.mark_persistent_card_resolved("mc_gate", false));
    assert_eq!(vault.count_unresolved_margin_cards(POST).unwrap(), 0);
    assert_eq!(
        vault.list_margin_cards(POST).unwrap()[0].status,
        MarginCardStatus::Accepted
    );

    // The accepted card records positive, human-adopted taste evidence and a new snapshot.
    vault
        .add_taste_evidence(NewTasteEvidence {
            evidence_id: "ev_gate_accept".into(),
            kind: "acceptance".into(),
            polarity: "positive".into(),
            scope: "document".into(),
            scope_ref: POST.into(),
            subject: "mc_gate:undo_fork".into(),
            detail_json: json!({"card_id":"mc_gate","recipe":"undo_fork"}).to_string(),
            post_id: Some(POST.into()),
            node_id: Some(NODE.into()),
            tx_id: Some(accept_tx),
            origin: "human_adopted".into(),
            observed_at: 4_200,
        })
        .unwrap();
    let profile = vault.analyze_taste_corpus("document", POST).unwrap();
    assert!(profile
        .evidence_summary
        .iter()
        .any(|row| row.kind == "acceptance" && row.polarity == "positive" && row.count == 1));
    vault
        .save_taste_snapshot(NewTasteSnapshot {
            snapshot_id: "ts_gate".into(),
            scope: "document".into(),
            scope_ref: POST.into(),
            schema: TASTE_PROFILE_SCHEMA.into(),
            algorithm_version: TASTE_ALGORITHM_VERSION.into(),
            corpus_watermark: profile.corpus.corpus_watermark.clone(),
            profile_json: serde_json::to_string(&profile).unwrap(),
            created_at: 4_300,
        })
        .unwrap();
    assert_eq!(
        vault
            .latest_taste_snapshot("document", POST)
            .unwrap()
            .unwrap()
            .corpus_watermark,
        profile.corpus.corpus_watermark
    );

    // Every persisted body change is human-authored.
    let changes = vault.list_changes(POST, None).unwrap();
    assert!(changes.iter().all(|change| change.author_pubkey == HUMAN));
    assert!(changes.iter().any(|change| change.tx_id == accept_tx));
    let nodes = vault.list_nodes(POST).unwrap();
    assert_eq!(nodes[0].text, "Final concise line, accepted by the author.");
    vault.close().unwrap();
}
