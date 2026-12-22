//! The v8 primary-head write path: document → live draft → settle → read.
//!
//! Settle is the one transaction that turns the mutable `live_projections` scratchpad into
//! immutable `nodes`. These tests pin the rules the Stage 1 cutover relies on: every settled
//! block is a *new* signed node authored by the root human with `parent_id` = document and a
//! canon `contains` arrow, canonical `heads`/`head_hash` come from the projection head, the
//! document and every pre-existing node are left byte-identical, privacy is inherited, the
//! scratchpad row disappears, and a settle that names an unknown block changes nothing.
//!
//! Every vault is opened with injected entropy; the migration test reuses the real v7 fixture.

mod common;

use stet_vault::store::Key;
use stet_vault::v8::retrieval::SearchFieldRequest;
use stet_vault::v8::signing::{verify_arrow_signature, verify_node_signature};
use stet_vault::v8::{
    model::canonical_heads, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewLiveProjection,
    NewNode, NodeKind, ProjectionKind, RootEntropy, SettleRequest, Vault, Visibility,
    SCHEMA_VERSION_V8,
};

use common::retrieval::Fixture;

const KEY: [u8; 32] = [0x5e; 32];
const ENTROPY: [u8; 32] = [0x09; 32];

fn fresh_vault() -> Vault {
    Vault::open_in_memory_with_entropy(Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
        .expect("open in-memory v8 vault")
}

fn document(vault: &Vault, id: &str, content: &str, visibility: Visibility) -> String {
    let root = vault.root_actor().unwrap().pubkey;
    vault
        .insert_node(NewNode {
            id: id.into(),
            kind: NodeKind::Block,
            author_pubkey: root.clone(),
            parent_id: None,
            span: None,
            content: content.into(),
            visibility,
            publish_after: None,
            heads: vec![],
            meta_json: Some(r#"{"ui_state":"canon"}"#.into()),
            created_at: 1_000,
        })
        .unwrap();
    root
}

fn draft(vault: &Vault, doc_id: &str, block_id: &str, content: &str, head_hash: &str) {
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: doc_id.into(),
            block_id: block_id.into(),
            kind: ProjectionKind::Paragraph,
            content: content.into(),
            head_hash: head_hash.into(),
            updated_at: 1_500,
        })
        .unwrap();
}

fn settle_all(doc_id: &str) -> SettleRequest {
    SettleRequest {
        doc_id: doc_id.into(),
        block_ids: vec![],
        trace: None,
    }
}

fn meta(node: &stet_vault::v8::Node) -> serde_json::Value {
    serde_json::from_str(&node.meta_json).unwrap()
}

#[test]
fn settle_mints_signed_immutable_children_and_clears_the_scratchpad() {
    let vault = fresh_vault();
    let root = document(&vault, "doc", "A document", Visibility::Staged);
    let frontier_a = "b".repeat(64);
    let frontier_b = "a".repeat(64);
    // A scratchpad head may carry a whitespace separated frontier; it is canonicalised.
    draft(
        &vault,
        "doc",
        "b2",
        "second block",
        &format!("{frontier_a}\n{frontier_b} {frontier_a}"),
    );
    draft(&vault, "doc", "b1", "first block", &"c".repeat(64));

    let before: Vec<_> = vault.list_nodes().unwrap();
    let outcome = vault.settle_live_projections(settle_all("doc")).unwrap();
    assert_eq!(outcome.doc_id, "doc");
    assert_eq!(outcome.remaining, 0);
    let blocks: Vec<&str> = outcome
        .settled
        .iter()
        .map(|b| b.block_id.as_str())
        .collect();
    assert_eq!(blocks, vec!["b1", "b2"], "settled in block_id order");

    // Every pre-existing node is untouched; exactly two nodes were added.
    let after = vault.list_nodes().unwrap();
    assert_eq!(after.len(), before.len() + 2);
    assert!(after.iter().any(|node| node == &before[0]));

    for settled in &outcome.settled {
        let node = vault.node(&settled.node_id).unwrap().expect("minted node");
        assert_eq!(node.kind, NodeKind::Block);
        assert_eq!(node.parent_id.as_deref(), Some("doc"));
        assert_eq!(node.author_pubkey, root);
        assert_eq!(node.author_role, AuthorRole::Human);
        assert_eq!(node.visibility, Visibility::Staged);
        assert!(
            verify_node_signature(&node),
            "settled node is signed by the root human"
        );
        let expected_content = if settled.block_id == "b1" {
            "first block"
        } else {
            "second block"
        };
        assert_eq!(node.content, expected_content);
        let meta = meta(&node);
        let projection_head = if settled.block_id == "b1" {
            "c".repeat(64)
        } else {
            format!("{frontier_a}\n{frontier_b} {frontier_a}")
        };
        let expected = canonical_heads(
            &projection_head
                .split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
        assert_eq!(meta["head_hash"], expected.head_hash.as_str());
        assert_eq!(meta["heads"], serde_json::json!(expected.heads));
        assert_eq!(meta["settled_from"]["doc_id"], "doc");
        assert_eq!(meta["settled_from"]["block_id"], settled.block_id.as_str());
        assert_eq!(
            meta["settled_from"]["projection_head_hash"],
            projection_head.as_str()
        );
        assert_eq!(settled.head_hash, expected.head_hash);
        assert_eq!(settled.heads, expected.heads);
        assert_eq!(settled.projection_head_hash, projection_head);

        // The canon `contains` arrow is signed by the human and links document -> node.
        let arrow = vault
            .arrow(&settled.arrow_id)
            .unwrap()
            .expect("minted arrow");
        assert_eq!(arrow.source_id, "doc");
        assert_eq!(arrow.target_id, settled.node_id);
        assert_eq!(arrow.role, ArrowRole::Structural);
        assert_eq!(arrow.arrow_type, ArrowType::Contains);
        assert_eq!(arrow.status, ArrowStatus::Canon);
        assert_eq!(arrow.author_pubkey, root);
        assert!(verify_arrow_signature(&arrow));
    }

    // The scratchpad is empty and the settle is idempotent from here on.
    assert!(vault.list_live_projections().unwrap().is_empty());
    let again = vault.settle_live_projections(settle_all("doc")).unwrap();
    assert!(again.settled.is_empty());
    assert_eq!(again.remaining, 0);
    assert_eq!(vault.list_nodes().unwrap().len(), after.len());
    assert_eq!(vault.list_arrows().unwrap().len(), 2);
    assert_eq!(vault.foreign_key_check().unwrap(), 0);
}

#[test]
fn settle_can_select_blocks_and_an_unknown_block_changes_nothing() {
    let vault = fresh_vault();
    document(&vault, "doc", "A document", Visibility::Staged);
    draft(&vault, "doc", "b1", "first block", &"c".repeat(64));
    draft(&vault, "doc", "b2", "second block", &"d".repeat(64));
    let nodes_before = vault.list_nodes().unwrap().len();
    let arrows_before = vault.list_arrows().unwrap().len();

    // Naming an absent block refuses the whole settle: no node, no arrow, no deletion.
    let refused = vault
        .settle_live_projections(SettleRequest {
            doc_id: "doc".into(),
            block_ids: vec!["b1".into(), "nope".into()],
            trace: None,
        })
        .unwrap_err();
    assert!(
        matches!(refused, stet_vault::store::StoreError::InvalidInput(_)),
        "{refused}"
    );
    assert_eq!(vault.list_live_projections().unwrap().len(), 2);
    assert_eq!(vault.list_nodes().unwrap().len(), nodes_before);
    assert_eq!(vault.list_arrows().unwrap().len(), arrows_before);

    let outcome = vault
        .settle_live_projections(SettleRequest {
            doc_id: "doc".into(),
            block_ids: vec!["b2".into()],
            trace: None,
        })
        .unwrap();
    assert_eq!(outcome.settled.len(), 1);
    assert_eq!(outcome.settled[0].block_id, "b2");
    assert_eq!(outcome.remaining, 1);
    let remaining = vault.list_live_projections().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].block_id, "b1");
    let minted = vault.node(&outcome.settled[0].node_id).unwrap().unwrap();
    assert_eq!(minted.content, "second block");
}

#[test]
fn settled_children_inherit_effective_visibility_and_never_touch_the_document() {
    let vault = fresh_vault();
    let _root = document(&vault, "secret", "Hidden document", Visibility::VaultOnly);
    // A draft whose own visibility would be public still lands as `vault_only`: privacy inherits.
    draft(&vault, "secret", "b1", "hidden paragraph", &"e".repeat(64));
    let document_before = vault.node("secret").unwrap().unwrap();

    let outcome = vault.settle_live_projections(settle_all("secret")).unwrap();
    let child = vault.node(&outcome.settled[0].node_id).unwrap().unwrap();
    assert_eq!(child.visibility, Visibility::VaultOnly);
    assert_eq!(
        vault.effective_visibility(&child.id).unwrap(),
        Some(Visibility::VaultOnly)
    );

    // The document node is byte-identical: settle only ever inserts.
    let document_after = vault.node("secret").unwrap().unwrap();
    assert_eq!(document_before, document_after);
    assert_eq!(document_after.content, "Hidden document");
}

#[test]
fn settle_refuses_a_missing_document_and_blank_ids() {
    let vault = fresh_vault();
    let missing = vault
        .settle_live_projections(SettleRequest {
            doc_id: "nope".into(),
            block_ids: vec![],
            trace: None,
        })
        .unwrap_err();
    assert!(
        matches!(missing, stet_vault::store::StoreError::PostNotFound(_)),
        "{missing}"
    );
    let blank = vault
        .settle_live_projections(SettleRequest {
            doc_id: "   ".into(),
            block_ids: vec![],
            trace: None,
        })
        .unwrap_err();
    assert!(
        matches!(blank, stet_vault::store::StoreError::InvalidInput(_)),
        "{blank}"
    );
    // A block list that names nothing real is refused before anything is read or written.
    document(&vault, "doc", "A document", Visibility::Staged);
    let blank_blocks = vault
        .settle_live_projections(SettleRequest {
            doc_id: "doc".into(),
            block_ids: vec!["  ".into()],
            trace: None,
        })
        .unwrap_err();
    assert!(
        matches!(blank_blocks, stet_vault::store::StoreError::InvalidInput(_)),
        "{blank_blocks}"
    );
}

#[test]
fn delete_live_projection_removes_only_the_named_draft() {
    let vault = fresh_vault();
    document(&vault, "doc", "A document", Visibility::Staged);
    draft(&vault, "doc", "b1", "first block", &"c".repeat(64));
    draft(&vault, "doc", "b2", "second block", &"d".repeat(64));
    assert!(vault.delete_live_projection("doc", "b1").unwrap());
    assert!(!vault.delete_live_projection("doc", "b1").unwrap());
    assert!(!vault.delete_live_projection("doc", "zz").unwrap());
    let remaining = vault.list_live_projections().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].block_id, "b2");
    assert_eq!(
        vault.list_nodes().unwrap().len(),
        1,
        "a discard never mints a node"
    );
}

#[test]
fn settled_nodes_are_readable_through_search_and_the_graph() {
    let vault = fresh_vault();
    document(
        &vault,
        "doc",
        "A document about orthogonal drafting",
        Visibility::Public,
    );
    draft(
        &vault,
        "doc",
        "b1",
        "settled paragraph about orthogonal drafting",
        &"c".repeat(64),
    );
    let outcome = vault.settle_live_projections(settle_all("doc")).unwrap();
    let node_id = outcome.settled[0].node_id.clone();

    // FTS was written in the same transaction as the node.
    let hits = vault
        .search_field(SearchFieldRequest {
            query: "orthogonal".into(),
            kinds: Some(vec![NodeKind::Block]),
            as_of: None,
            min_score: Some(0.01),
            limit: Some(10),
            query_embedding: None,
        })
        .unwrap();
    assert!(
        hits.items.iter().any(|hit| hit.node.id == node_id),
        "settled node is searchable"
    );

    let subgraph = vault
        .get_node_subgraph(&node_id)
        .unwrap()
        .expect("subgraph");
    assert!(
        subgraph
            .arrows
            .iter()
            .any(|link| link.arrow.source_id == "doc" && link.arrow.target_id == node_id),
        "the contains arrow is part of the node's subgraph"
    );
}

#[test]
fn migrated_v7_blocks_settle_under_their_post_and_v7_tables_stay_archived() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault.sqlite");
    {
        let mut fixture = Fixture::open(&path);
        fixture.post(
            "p1",
            "First migrated paragraph.\n\nSecond migrated paragraph.",
        );
        fixture.vault.close().unwrap();
    }
    let vault =
        Vault::open(&path, Key::from_bytes(common::retrieval::KEY_BYTES)).expect("migrate v7 → v8");
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION_V8);

    // The migration landed the post's blocks on the scratchpad under the post node.
    let projections = vault.list_live_projections().unwrap();
    assert_eq!(projections.len(), 2);
    assert!(projections.iter().all(|row| row.doc_id == "p1"));
    let archives_before = vault.archive_counts().unwrap();
    let post_before = vault.node("p1").unwrap().unwrap();

    let outcome = vault.settle_live_projections(settle_all("p1")).unwrap();
    assert_eq!(outcome.settled.len(), 2);
    assert!(vault.list_live_projections().unwrap().is_empty());
    for settled in &outcome.settled {
        let node = vault.node(&settled.node_id).unwrap().unwrap();
        assert_eq!(node.parent_id.as_deref(), Some("p1"));
        assert_eq!(node.author_role, AuthorRole::Human);
        assert!(verify_node_signature(&node));
        assert!(node.content.contains("migrated paragraph"));
    }
    // Settle touches only v8 tables: the `v7_*` archive and the migrated post are unchanged.
    assert_eq!(vault.archive_counts().unwrap(), archives_before);
    assert_eq!(vault.node("p1").unwrap().unwrap(), post_before);
    assert_eq!(vault.foreign_key_check().unwrap(), 0);
    vault.close().unwrap();
}
