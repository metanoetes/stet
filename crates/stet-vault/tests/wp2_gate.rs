use stet_vault::burst::{analyze, BurstEvent, BurstThresholds, L1Edit, StructuralSignals};
use stet_vault::store::{
    ActorKind, CloseReason as StoreCloseReason, Key, NewActor, NewBurst, NewChange, NewPost,
    NodeInput, NodeKind, Vault, Visibility,
};

#[test]
fn an_analyzer_draft_persists_through_the_vault_and_reloads_with_a_matching_burst() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("wp2-gate.sqlite");
    let key = Key::from_bytes([0x42; 32]);
    let vault = Vault::open(&path, key.clone()).expect("open vault");

    let human = [0x11; 32];
    vault
        .create_actor(NewActor {
            pubkey: human,
            kind: ActorKind::Human,
            label: "WP2 gate author".into(),
            parent_pubkey: None,
            created_at: 1_000,
        })
        .expect("create human");

    let post_id = "p_wp2_gate".to_string();
    vault
        .create_post(NewPost {
            post_id: post_id.clone(),
            parent_post_id: None,
            author_pubkey: human,
            board: "gate".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 1_000,
        })
        .expect("create post");

    let tx1 = vault
        .append_change(NewChange {
            post_id: post_id.clone(),
            author_pubkey: human,
            change_hash: [0x01; 32],
            heads: vec!["h1".into()],
            change_bytes: vec![1],
            created_at: 1_100,
            base_tx_id: None,
            nodes: Some(vec![NodeInput {
                node_id: "n_gate".into(),
                ordinal: 0,
                kind: NodeKind::Paragraph,
                text: "hello world".into(),
                attribution_json: "[]".into(),
            }]),
        })
        .expect("append first change")
        .tx_id()
        .expect("change ack has a tx id");
    let tx2 = vault
        .append_change(NewChange {
            post_id: post_id.clone(),
            author_pubkey: human,
            change_hash: [0x02; 32],
            heads: vec!["h2".into()],
            change_bytes: vec![2],
            created_at: 1_200,
            base_tx_id: Some(tx1),
            nodes: None,
        })
        .expect("append second change")
        .tx_id()
        .expect("change ack has a tx id");
    assert!(tx2 > tx1);

    let event = |tx_id, hw_ts_us, inserted: &str| BurstEvent {
        post_id: post_id.clone(),
        node_id: Some("n_gate".into()),
        tx_id: Some(tx_id),
        hw_ts_us,
        pulse: None,
        edit: Some(L1Edit {
            inserted: inserted.into(),
            deleted: String::new(),
        }),
        signals: StructuralSignals::default(),
    };
    let events = vec![
        event(tx1, 1_000_000, "hello"),
        event(tx2, 1_200_000, " world"),
    ];
    let snapshots = analyze(&events, &BurstThresholds::default(), 10_000_000);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];
    assert_eq!(snapshot.post_id, post_id);
    assert_eq!(snapshot.node_id.as_deref(), Some("n_gate"));
    assert_eq!(snapshot.tx_first, Some(tx1));
    assert_eq!(snapshot.tx_last, Some(tx2));
    assert_eq!(snapshot.chars_inserted, 11);
    assert_eq!(snapshot.close_reason, stet_vault::burst::CloseReason::Pause);
    assert_eq!(snapshot.burst_id, None);

    let close_reason = StoreCloseReason::parse(
        serde_json::to_value(snapshot.close_reason)
            .expect("serialize close reason")
            .as_str()
            .expect("snake_case close reason"),
    )
    .expect("store close reason");
    vault
        .insert_burst(NewBurst {
            post_id: post_id.clone(),
            node_id: "n_gate".into(),
            tx_first: snapshot.tx_first.expect("first tx"),
            tx_last: snapshot.tx_last.expect("last tx"),
            t_start_hw_us: snapshot.t_start_hw_us as i64,
            t_end_hw_us: snapshot.t_end_hw_us as i64,
            close_reason,
            high_friction: snapshot.high_friction,
            snapshot_json: serde_json::to_string(snapshot).expect("serialize snapshot"),
            created_at: 2_000,
        })
        .expect("persist analyzer draft");

    let rows = vault.list_bursts(&post_id).expect("list bursts");
    assert_eq!(rows.len(), 1);
    let mut stored: serde_json::Value =
        serde_json::from_str(&rows[0].snapshot_json).expect("stored snapshot JSON");
    assert_eq!(stored["burst_id"], rows[0].burst_id);
    stored
        .as_object_mut()
        .expect("snapshot object")
        .remove("burst_id");
    let draft: serde_json::Value = serde_json::to_value(snapshot).expect("draft JSON");
    assert_eq!(stored, draft);
    assert_eq!(rows[0].tx_first, snapshot.tx_first.expect("first tx"));
    assert_eq!(rows[0].tx_last, snapshot.tx_last.expect("last tx"));

    vault.close().expect("close vault");
    let reopened = Vault::open(&path, key).expect("reopen vault");
    let reloaded = reopened.list_bursts(&post_id).expect("reload bursts");
    assert_eq!(reloaded, rows);
}
