//! WP4 persistent margin-card store tests: bot proposal, human resolution, guardrail budget, privacy,
//! immutability, and the v3→v4 schema migration.

use std::path::Path;

use rusqlite::Connection;
use stet_vault::store::*;
use tempfile::tempdir;

const KEY_BYTES: [u8; 32] = [0x6d; 32];
const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];

fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn raw_conn(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn
}

fn add_actor(
    vault: &Vault,
    pubkey: [u8; 32],
    kind: ActorKind,
    label: &str,
    parent: Option<[u8; 32]>,
) {
    vault
        .create_actor(NewActor {
            pubkey,
            kind,
            label: label.into(),
            parent_pubkey: parent,
            created_at: 1,
        })
        .unwrap();
}

fn add_post(
    vault: &Vault,
    post_id: &str,
    vault_only: bool,
    node_id: &str,
    text: &str,
    hash: u8,
) -> i64 {
    vault
        .create_post(NewPost {
            post_id: post_id.into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "stet".into(),
            visibility: Visibility::Canon,
            vault_only,
            created_at: 10,
        })
        .unwrap();
    let mut change_hash = [0u8; 32];
    change_hash[0] = hash;
    vault
        .append_change(NewChange {
            post_id: post_id.into(),
            author_pubkey: HUMAN,
            change_hash,
            heads: vec![format!("head-{hash}")],
            change_bytes: vec![hash, 1, 2],
            created_at: 20,
            base_tx_id: None,
            nodes: Some(vec![NodeInput {
                node_id: node_id.into(),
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

fn card(card_id: &str, post_id: &str, node_id: &str) -> NewMarginCard {
    NewMarginCard {
        card_id: card_id.into(),
        post_id: post_id.into(),
        target_node_id: node_id.into(),
        author_pubkey: BOT,
        recipe: "cut_check".into(),
        kind: "comment".into(),
        body: "This cut removed a useful contrast.".into(),
        diff_from: None,
        diff_to: None,
        rationale: "name what the removal cost".into(),
        evidence_json: r#"{"lineage_ids":[],"burst_ids":[]}"#.into(),
        created_at: 100,
    }
}

#[test]
fn margin_cards_are_bot_proposed_budgeted_and_human_resolved() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cards.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    add_actor(&vault, HUMAN, ActorKind::Human, "author", None);
    add_actor(&vault, BOT, ActorKind::Bot, "stet bot", Some(HUMAN));
    let first_tx = add_post(&vault, "p_cards", false, "n_cards", "Before", 1);

    // Only a bot may propose a card.
    let mut human_authored = card("mc_bad_author", "p_cards", "n_cards");
    human_authored.author_pubkey = HUMAN;
    assert!(matches!(
        vault.add_margin_card(human_authored),
        Err(StoreError::InvalidInput(_))
    ));

    vault
        .add_margin_card(card("mc_1", "p_cards", "n_cards"))
        .unwrap();
    vault
        .add_margin_card(card("mc_2", "p_cards", "n_cards"))
        .unwrap();
    vault
        .add_margin_card(card("mc_3", "p_cards", "n_cards"))
        .unwrap();
    assert!(matches!(
        vault.add_margin_card(card("mc_4", "p_cards", "n_cards")),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(vault.count_unresolved_margin_cards("p_cards").unwrap(), 3);
    let cards = vault.list_margin_cards("p_cards").unwrap();
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[0].status, MarginCardStatus::Proposed);
    assert_eq!(cards[0].author_pubkey, BOT);
    assert_eq!(cards[0].recipe, "cut_check");
    assert_eq!(cards[0].kind, "comment");

    // A human accepting produces a linked human-authored change; the store does not write it.
    let mut accepted_hash = [0u8; 32];
    accepted_hash[0] = 2;
    let accept_tx = vault
        .append_change(NewChange {
            post_id: "p_cards".into(),
            author_pubkey: HUMAN,
            change_hash: accepted_hash,
            heads: vec!["head-accept".into()],
            change_bytes: vec![9, 9, 9],
            created_at: 30,
            base_tx_id: Some(first_tx),
            nodes: None,
        })
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(matches!(
        vault.resolve_margin_card(
            "mc_1",
            &BOT,
            MarginCardStatus::Accepted,
            Some(accept_tx),
            120
        ),
        Err(StoreError::InvalidInput(_))
    ));
    vault
        .resolve_margin_card(
            "mc_1",
            &HUMAN,
            MarginCardStatus::Accepted,
            Some(accept_tx),
            120,
        )
        .unwrap();
    let cards = vault.list_margin_cards("p_cards").unwrap();
    assert_eq!(cards[0].status, MarginCardStatus::Accepted);
    assert_eq!(cards[0].resolved_by, Some(HUMAN));
    assert_eq!(cards[0].resolution_tx_id, Some(accept_tx));
    assert_eq!(vault.count_unresolved_margin_cards("p_cards").unwrap(), 2);
    // A resolved card cannot be resolved again.
    assert!(matches!(
        vault.resolve_margin_card("mc_1", &HUMAN, MarginCardStatus::Dismissed, None, 130),
        Err(StoreError::InvalidInput(_))
    ));
    vault
        .resolve_margin_card("mc_2", &HUMAN, MarginCardStatus::Dismissed, None, 140)
        .unwrap();
    let cards = vault.list_margin_cards("p_cards").unwrap();
    assert_eq!(cards[1].status, MarginCardStatus::Dismissed);
    assert_eq!(cards[1].resolution_tx_id, None);

    // v4 content is immutable even through raw SQL.
    vault.close().unwrap();
    let raw = raw_conn(&path);
    assert!(raw
        .execute(
            "UPDATE margin_cards SET body = 'rewritten' WHERE card_id = 'mc_1'",
            [],
        )
        .is_err());
    assert!(raw
        .execute("DELETE FROM margin_cards WHERE card_id = 'mc_3'", [])
        .is_err());
    assert_eq!(cards.len(), 3);
}

#[test]
fn card_diff_and_private_post_checks_fail_closed() {
    let vault = Vault::open_in_memory(key()).unwrap();
    add_actor(&vault, HUMAN, ActorKind::Human, "author", None);
    add_actor(&vault, BOT, ActorKind::Bot, "stet bot", Some(HUMAN));
    add_post(&vault, "p_cards", false, "n_cards", "Before", 3);
    add_post(&vault, "p_private", true, "n_private", "Private", 4);

    let mut invalid_comment = card("mc_comment_diff", "p_cards", "n_cards");
    invalid_comment.diff_from = Some("Before".into());
    invalid_comment.diff_to = Some("After".into());
    assert!(matches!(
        vault.add_margin_card(invalid_comment),
        Err(StoreError::InvalidInput(_))
    ));

    let mut bad_inline = card("mc_inline", "p_cards", "n_cards");
    bad_inline.kind = "inline_edit".into();
    bad_inline.diff_from = Some("Before".into());
    bad_inline.diff_to = Some("Before\n\nAfter".into());
    assert!(matches!(
        vault.add_margin_card(bad_inline),
        Err(StoreError::InvalidInput(_))
    ));
    let mut missing_target = card("mc_missing", "p_cards", "n_missing");
    missing_target.kind = "comment".into();
    assert!(matches!(
        vault.add_margin_card(missing_target),
        Err(StoreError::InvalidInput(_))
    ));

    let private_card = card("mc_private", "p_private", "n_private");
    assert!(matches!(
        vault.add_margin_card(private_card),
        Err(StoreError::VaultOnly(_))
    ));
    assert!(matches!(
        vault.list_margin_cards("p_private"),
        Err(StoreError::VaultOnly(_))
    ));
    assert!(matches!(
        vault.count_unresolved_margin_cards("p_private"),
        Err(StoreError::VaultOnly(_))
    ));
    vault.close().unwrap();
}

#[test]
fn v3_vault_migrates_to_v4_and_keeps_existing_data() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v3.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    add_actor(&vault, HUMAN, ActorKind::Human, "author", None);
    add_post(&vault, "p_keep", false, "n_keep", "Keep this", 5);
    vault.close().unwrap();

    let raw = raw_conn(&path);
    raw.execute_batch("DROP TABLE margin_cards; PRAGMA user_version = 3;")
        .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(SCHEMA_VERSION, 4);
    assert_eq!(vault.schema_version().unwrap(), 4);
    assert_eq!(vault.list_margin_cards("p_keep").unwrap(), Vec::new());
    assert_eq!(vault.get_post("p_keep").unwrap().unwrap().post_id, "p_keep");
    assert_eq!(vault.list_nodes("p_keep").unwrap().len(), 1);
    vault.close().unwrap();

    // Reopening v4 is an idempotent verify, not a second migration.
    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), 4);
    vault.close().unwrap();
}
