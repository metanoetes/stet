//! WP4 persistent margin-card store tests: bot proposal, human resolution, guardrail budget, privacy,
//! immutability, and the v3→v4 schema migration.

mod common;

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

fn inline_card(card_id: &str, post_id: &str, node_id: &str, from: &str, to: &str) -> NewMarginCard {
    let mut value = card(card_id, post_id, node_id);
    value.kind = "inline_edit".into();
    value.diff_from = Some(from.into());
    value.diff_to = Some(to.into());
    value
}

fn apply_input(card_id: &str, replacement: &str, hash: u8, now_ms: i64) -> ApplyMarginCard {
    let mut change_hash = [0u8; 32];
    change_hash[0] = hash;
    change_hash[1] = 0x5a;
    ApplyMarginCard {
        card_id: card_id.into(),
        actor_pubkey: HUMAN,
        replacement_text: replacement.into(),
        change_hash,
        heads: vec![format!("head-apply-{hash}")],
        change_bytes: vec![hash, 0xaa, 0xbb],
        now_ms,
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
    common::strip_v6(&raw).unwrap();
    raw.execute_batch(
        "DROP TABLE margin_cards; DROP TABLE edge_votes; DROP TABLE edge_walks; \
         PRAGMA user_version = 3;",
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(vault.schema_version().unwrap(), 7);
    assert_eq!(vault.list_margin_cards("p_keep").unwrap(), Vec::new());
    assert_eq!(vault.get_post("p_keep").unwrap().unwrap().post_id, "p_keep");
    assert_eq!(vault.list_nodes("p_keep").unwrap().len(), 1);
    vault.close().unwrap();

    // Reopening v4 is an idempotent verify, not a second migration.
    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), 7);
    vault.close().unwrap();
}

#[test]
fn apply_margin_card_accepts_and_modifies_atomically_preserving_other_nodes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("apply_ok.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    add_actor(&vault, HUMAN, ActorKind::Human, "author", None);
    add_actor(&vault, BOT, ActorKind::Bot, "stet bot", Some(HUMAN));

    vault
        .create_post(NewPost {
            post_id: "p_multi".into(),
            parent_post_id: None,
            author_pubkey: HUMAN,
            board: "stet".into(),
            visibility: Visibility::Canon,
            vault_only: false,
            created_at: 10,
        })
        .unwrap();
    let init_tx = vault
        .append_change(NewChange {
            post_id: "p_multi".into(),
            author_pubkey: HUMAN,
            change_hash: [0x10; 32],
            heads: vec!["h-init".into()],
            change_bytes: vec![1, 2, 3],
            created_at: 10,
            base_tx_id: None,
            nodes: Some(vec![
                NodeInput {
                    node_id: "n_heading".into(),
                    ordinal: 0,
                    kind: NodeKind::Heading,
                    text: "Draft Title".into(),
                    attribution_json: r#"{"source":"human","keep":1}"#.into(),
                },
                NodeInput {
                    node_id: "n_body".into(),
                    ordinal: 1,
                    kind: NodeKind::Paragraph,
                    text: "Original paragraph".into(),
                    attribution_json: r#"{"source":"human","keep":2}"#.into(),
                },
                NodeInput {
                    node_id: "n_tail".into(),
                    ordinal: 2,
                    kind: NodeKind::Paragraph,
                    text: "Closing line".into(),
                    attribution_json: r#"{"source":"paste","keep":3}"#.into(),
                },
            ]),
        })
        .unwrap()
        .tx_id()
        .unwrap();

    // 1. Accept exact diff_to -> status = Accepted, all other nodes preserved, all nodes at new tx.
    vault
        .add_margin_card(inline_card(
            "mc_accept",
            "p_multi",
            "n_body",
            "Original paragraph",
            "Tighter paragraph",
        ))
        .unwrap();
    let accept_tx = vault
        .apply_margin_card(apply_input("mc_accept", "Tighter paragraph", 1, 200))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(accept_tx > init_tx);

    let accepted = vault.get_margin_card("mc_accept").unwrap().unwrap();
    assert_eq!(accepted.status, MarginCardStatus::Accepted);
    assert_eq!(accepted.resolved_by, Some(HUMAN));
    assert_eq!(accepted.resolved_at, Some(200));
    assert_eq!(accepted.resolution_tx_id, Some(accept_tx));

    let nodes = vault.list_nodes("p_multi").unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0].node_id, "n_heading");
    assert_eq!(nodes[0].ordinal, 0);
    assert_eq!(nodes[0].kind, NodeKind::Heading);
    assert_eq!(nodes[0].text, "Draft Title");
    assert_eq!(nodes[0].attribution_json, r#"{"source":"human","keep":1}"#);
    assert_eq!(nodes[0].tx_id, accept_tx);

    assert_eq!(nodes[1].node_id, "n_body");
    assert_eq!(nodes[1].ordinal, 1);
    assert_eq!(nodes[1].kind, NodeKind::Paragraph);
    assert_eq!(nodes[1].text, "Tighter paragraph");
    assert_eq!(nodes[1].attribution_json, r#"{"source":"human","keep":2}"#);
    assert_eq!(nodes[1].tx_id, accept_tx);

    assert_eq!(nodes[2].node_id, "n_tail");
    assert_eq!(nodes[2].ordinal, 2);
    assert_eq!(nodes[2].kind, NodeKind::Paragraph);
    assert_eq!(nodes[2].text, "Closing line");
    assert_eq!(nodes[2].attribution_json, r#"{"source":"paste","keep":3}"#);
    assert_eq!(nodes[2].tx_id, accept_tx);

    let changes = vault.list_changes("p_multi", None).unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[1].tx_id, accept_tx);
    assert_eq!(changes[1].author_pubkey, HUMAN);
    assert_eq!(changes[1].created_at, 200);

    // Applying the same card twice fails and leaves changes/nodes/card untouched.
    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_accept", "Tighter paragraph", 2, 205)),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(vault.list_changes("p_multi", None).unwrap().len(), 2);
    assert_eq!(
        vault
            .get_margin_card("mc_accept")
            .unwrap()
            .unwrap()
            .resolution_tx_id,
        Some(accept_tx)
    );

    // 2. Modify with different human replacement text -> status = Modified.
    vault
        .add_margin_card(inline_card(
            "mc_modify",
            "p_multi",
            "n_tail",
            "Closing line",
            "Bot closing line",
        ))
        .unwrap();
    let modify_tx = vault
        .apply_margin_card(apply_input("mc_modify", "Human closing line", 3, 250))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(modify_tx > accept_tx);

    let modified = vault.get_margin_card("mc_modify").unwrap().unwrap();
    assert_eq!(modified.status, MarginCardStatus::Modified);
    assert_eq!(modified.resolved_by, Some(HUMAN));
    assert_eq!(modified.resolved_at, Some(250));
    assert_eq!(modified.resolution_tx_id, Some(modify_tx));

    let nodes = vault.list_nodes("p_multi").unwrap();
    assert_eq!(nodes[0].text, "Draft Title");
    assert_eq!(nodes[0].kind, NodeKind::Heading);
    assert_eq!(nodes[0].attribution_json, r#"{"source":"human","keep":1}"#);
    assert_eq!(nodes[0].tx_id, modify_tx);
    assert_eq!(nodes[1].text, "Tighter paragraph");
    assert_eq!(nodes[1].tx_id, modify_tx);
    assert_eq!(nodes[2].text, "Human closing line");
    assert_eq!(nodes[2].ordinal, 2);
    assert_eq!(nodes[2].kind, NodeKind::Paragraph);
    assert_eq!(nodes[2].attribution_json, r#"{"source":"paste","keep":3}"#);
    assert_eq!(nodes[2].tx_id, modify_tx);

    // Applying the modified card a second time also fails.
    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_modify", "Another edit", 4, 260)),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(vault.list_changes("p_multi", None).unwrap().len(), 3);
    vault.close().unwrap();
}

#[test]
fn apply_margin_card_fails_closed_on_stale_text_bot_actor_comment_card_and_duplicate_hash() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("apply_fail.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    add_actor(&vault, HUMAN, ActorKind::Human, "author", None);
    add_actor(&vault, BOT, ActorKind::Bot, "stet bot", Some(HUMAN));
    let init_tx = add_post(&vault, "p_fail", false, "n_fail", "Initial text", 1);

    // Inline card proposed against "Initial text".
    vault
        .add_margin_card(inline_card(
            "mc_inline",
            "p_fail",
            "n_fail",
            "Initial text",
            "Proposed text",
        ))
        .unwrap();
    // Comment card on the same node.
    vault
        .add_margin_card(card("mc_comment", "p_fail", "n_fail"))
        .unwrap();

    // 1. Bot actor fails closed with BotCannotAuthorChange and leaves state untouched.
    let mut bot_apply = apply_input("mc_inline", "Proposed text", 10, 200);
    bot_apply.actor_pubkey = BOT;
    assert!(matches!(
        vault.apply_margin_card(bot_apply),
        Err(StoreError::BotCannotAuthorChange)
    ));
    assert_eq!(
        vault.get_margin_card("mc_inline").unwrap().unwrap().status,
        MarginCardStatus::Proposed
    );
    assert_eq!(vault.list_changes("p_fail", None).unwrap().len(), 1);
    assert_eq!(vault.list_nodes("p_fail").unwrap()[0].text, "Initial text");

    // 2. Non-inline (comment) card fails closed and leaves state untouched.
    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_comment", "Edited text", 11, 200)),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(
        vault.get_margin_card("mc_comment").unwrap().unwrap().status,
        MarginCardStatus::Proposed
    );
    assert_eq!(vault.list_changes("p_fail", None).unwrap().len(), 1);
    assert_eq!(vault.list_nodes("p_fail").unwrap()[0].text, "Initial text");

    // 3. Unchanged replacement text fails closed.
    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_inline", "Initial text", 12, 200)),
        Err(StoreError::InvalidInput(_))
    ));
    assert_eq!(
        vault.get_margin_card("mc_inline").unwrap().unwrap().status,
        MarginCardStatus::Proposed
    );
    assert_eq!(vault.list_changes("p_fail", None).unwrap().len(), 1);

    // 4. Duplicate change_hash rolls back the transaction and leaves card proposed.
    let mut dup_hash_apply = apply_input("mc_inline", "Proposed text", 13, 200);
    let mut existing_hash = [0u8; 32];
    existing_hash[0] = 1;
    dup_hash_apply.change_hash = existing_hash;
    assert!(matches!(
        vault.apply_margin_card(dup_hash_apply),
        Err(StoreError::DuplicateChange { .. })
    ));
    assert_eq!(
        vault.get_margin_card("mc_inline").unwrap().unwrap().status,
        MarginCardStatus::Proposed
    );
    assert_eq!(vault.list_changes("p_fail", None).unwrap().len(), 1);
    assert_eq!(vault.list_nodes("p_fail").unwrap()[0].text, "Initial text");

    // 5. Stale current-node text: human edits node after card creation, then tries to apply card.
    let edit_tx = vault
        .append_change(NewChange {
            post_id: "p_fail".into(),
            author_pubkey: HUMAN,
            change_hash: [0x22; 32],
            heads: vec!["h-edit".into()],
            change_bytes: vec![9, 9],
            created_at: 150,
            base_tx_id: Some(init_tx),
            nodes: Some(vec![NodeInput {
                node_id: "n_fail".into(),
                ordinal: 0,
                kind: NodeKind::Paragraph,
                text: "Human already rewrote this".into(),
                attribution_json: r#"{"source":"human"}"#.into(),
            }]),
        })
        .unwrap()
        .tx_id()
        .unwrap();

    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_inline", "Proposed text", 14, 200)),
        Err(StoreError::InvalidInput(_))
    ));
    let still_proposed = vault.get_margin_card("mc_inline").unwrap().unwrap();
    assert_eq!(still_proposed.status, MarginCardStatus::Proposed);
    assert_eq!(still_proposed.resolution_tx_id, None);
    assert_eq!(still_proposed.resolved_at, None);
    assert_eq!(still_proposed.resolved_by, None);

    let changes = vault.list_changes("p_fail", None).unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[1].tx_id, edit_tx);
    let nodes = vault.list_nodes("p_fail").unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].text, "Human already rewrote this");
    assert_eq!(nodes[0].tx_id, edit_tx);

    // 6. Reparenting under a vault_only ancestor makes apply_margin_card fail closed with VaultOnly.
    add_post(&vault, "p_vault_root", true, "n_vr", "Private root", 50);
    vault
        .add_margin_card(inline_card(
            "mc_reparent",
            "p_fail",
            "n_fail",
            "Human already rewrote this",
            "Updated rewrite",
        ))
        .unwrap();
    vault
        .reparent_post("p_fail", Some("p_vault_root"), &HUMAN)
        .unwrap();
    assert!(matches!(
        vault.apply_margin_card(apply_input("mc_reparent", "Updated rewrite", 15, 220)),
        Err(StoreError::VaultOnly(_))
    ));
    assert_eq!(vault.list_changes("p_fail", None).unwrap().len(), 2);
    assert_eq!(
        vault.list_nodes("p_fail").unwrap()[0].text,
        "Human already rewrote this"
    );

    vault.close().unwrap();
}
