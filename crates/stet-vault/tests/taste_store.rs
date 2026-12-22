//! WP4 taste-foundation storage tests: schema v1→v2 migration, explicit pinned rules, append-only
//! evidence, coherent immutable snapshots, and the full-corpus privacy/visibility filters.

mod common;

use std::path::Path;

use rusqlite::Connection;
use stet_vault::lineage::taste::{
    analyze_taste, NewTasteEvidence, NewTasteRule, NewTasteSnapshot, TasteRule,
    TASTE_ALGORITHM_VERSION, TASTE_PROFILE_SCHEMA,
};
use stet_vault::store::*;
use tempfile::tempdir;

const KEY_BYTES: [u8; 32] = [0x3c; 32];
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

fn human_actor() -> NewActor {
    NewActor {
        pubkey: HUMAN,
        kind: ActorKind::Human,
        label: "author".into(),
        parent_pubkey: None,
        created_at: 1,
    }
}

fn raw_conn(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    conn
}

fn node(node_id: &str, text: &str) -> Vec<NodeInput> {
    vec![NodeInput {
        node_id: node_id.into(),
        ordinal: 0,
        kind: NodeKind::Paragraph,
        text: text.into(),
        attribution_json: "[]".into(),
    }]
}

#[allow(clippy::too_many_arguments)]
fn seed_post(
    vault: &Vault,
    post_id: &str,
    board: &str,
    parent: Option<&str>,
    visibility: Visibility,
    vault_only: bool,
    node_id: &str,
    text: &str,
    hash_byte: u8,
) -> i64 {
    vault
        .create_post(NewPost {
            post_id: post_id.into(),
            parent_post_id: parent.map(str::to_string),
            author_pubkey: HUMAN,
            board: board.into(),
            visibility,
            vault_only,
            created_at: 10,
        })
        .unwrap();
    let mut change_hash = [0u8; 32];
    change_hash[0] = hash_byte;
    vault
        .append_change(NewChange {
            post_id: post_id.into(),
            author_pubkey: HUMAN,
            change_hash,
            heads: vec![format!("head-{hash_byte}")],
            change_bytes: vec![hash_byte, 1, 2, 3],
            created_at: 20,
            base_tx_id: None,
            nodes: Some(node(node_id, text)),
        })
        .unwrap()
        .tx_id()
        .unwrap()
}

fn rule(scope: &str, scope_ref: &str, polarity: &str, instruction: &str) -> NewTasteRule {
    NewTasteRule {
        rule_id: "r_one".into(),
        author_pubkey: HUMAN,
        scope: scope.into(),
        scope_ref: scope_ref.into(),
        polarity: polarity.into(),
        instruction: instruction.into(),
        created_at: 100,
    }
}

fn evidence(post_id: Option<&str>, node_id: Option<&str>, tx_id: Option<i64>) -> NewTasteEvidence {
    NewTasteEvidence {
        evidence_id: "e_one".into(),
        kind: "revision".into(),
        polarity: "negative".into(),
        scope: "document".into(),
        scope_ref: post_id.unwrap_or("p_one").into(),
        subject: "cut_word".into(),
        detail_json: r#"{"from":"utilize","to":"use"}"#.into(),
        post_id: post_id.map(str::to_string),
        node_id: node_id.map(str::to_string),
        tx_id,
        origin: "human".into(),
        observed_at: 50,
    }
}

#[test]
fn v1_vault_migrates_to_v3_and_keeps_authored_data() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("v1.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    let tx = seed_post(
        &vault,
        "p_keep",
        "stet",
        None,
        Visibility::Canon,
        false,
        "n_keep",
        "Keep this sentence.",
        1,
    );
    vault.close().unwrap();

    // Simulate a live v1 file: the core tables/rows remain, the v2 taste tables are absent, the
    // v6 facet columns are gone, and user_version is exactly the old WP2 value.
    let raw = raw_conn(&path);
    common::strip_v6(&raw).unwrap();
    raw.execute_batch(
        "DROP TABLE taste_evidence; DROP TABLE taste_snapshots; DROP TABLE taste_rules; \
         DROP TABLE lineage_nodes; DROP TABLE margin_cards; \
         DROP TABLE edge_votes; DROP TABLE edge_walks; \
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 6);
    assert_eq!(vault.get_post("p_keep").unwrap().unwrap().post_id, "p_keep");
    assert_eq!(
        vault.get_post("p_keep").unwrap().unwrap().role,
        PostRole::Post
    );
    assert_eq!(vault.list_nodes("p_keep").unwrap().len(), 1);
    assert_eq!(vault.list_taste_rules().unwrap(), Vec::new());
    assert_eq!(vault.list_taste_evidence().unwrap(), Vec::new());
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 0);
    assert_eq!(vault.list_lineage_nodes("p_keep").unwrap(), Vec::new());
    vault.close().unwrap();

    // The migration is idempotent: reopening the same v2 file verifies rather than re-creates.
    let vault = Vault::open(&path, key()).unwrap();
    assert_eq!(vault.schema_version().unwrap(), SCHEMA_VERSION);
    let changes = vault.list_changes("p_keep", None).unwrap();
    assert_eq!(changes.last().unwrap().tx_id, tx);
    vault.close().unwrap();
}

#[test]
fn explicit_rules_are_human_scoped_and_remain_stored_when_inactive() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    vault
        .create_actor(NewActor {
            pubkey: BOT,
            kind: ActorKind::Bot,
            label: "bot".into(),
            parent_pubkey: Some(HUMAN),
            created_at: 2,
        })
        .unwrap();

    vault
        .add_taste_rule(rule("global", "", "prefer", "short sentences"))
        .unwrap();
    let mut second = rule("document", "p_one", "avoid", "no em dashes");
    second.rule_id = "r_two".into();
    vault.add_taste_rule(second).unwrap();

    let rules = vault.list_taste_rules().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].instruction, "short sentences");
    assert!(rules[0].active);
    assert_eq!(rules[0].author_pubkey, "11".repeat(32));
    assert_eq!(rules[1].scope_ref, "p_one");

    let refused = vault.add_taste_rule(NewTasteRule {
        rule_id: "r_bot".into(),
        author_pubkey: BOT,
        ..rule("global", "", "prefer", "bot rule")
    });
    assert!(matches!(refused, Err(StoreError::InvalidInput(_))));
    let invalid = vault.add_taste_rule(NewTasteRule {
        rule_id: "r_bad".into(),
        ..rule("global", "p_one", "prefer", "bad scope")
    });
    assert!(matches!(invalid, Err(StoreError::InvalidInput(_))));

    vault.set_taste_rule_active("r_one", false, 200).unwrap();
    let rules = vault.list_taste_rules().unwrap();
    assert!(!rules[0].active, "inactive direction remains stored");
    assert_eq!(rules[0].updated_at, 200);
    assert!(rules[1].active);
    vault.close().unwrap();
}

#[test]
fn evidence_is_append_only_and_validates_its_post_node_tx_source() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("evidence.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    let tx = seed_post(
        &vault,
        "p_one",
        "stet",
        None,
        Visibility::Canon,
        false,
        "n_one",
        "A cut phrase.",
        2,
    );

    vault
        .add_taste_evidence(evidence(Some("p_one"), Some("n_one"), Some(tx)))
        .unwrap();
    let stored = vault.list_taste_evidence().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].evidence_id, "e_one");
    assert_eq!(stored[0].detail_json, r#"{"from":"utilize","to":"use"}"#);
    assert_eq!(stored[0].tx_id, Some(tx));

    // Duplicate primary keys cannot rewrite evidence.
    assert!(vault
        .add_taste_evidence(evidence(Some("p_one"), Some("n_one"), Some(tx)))
        .is_err());

    let mut wrong_node = evidence(Some("p_one"), Some("n_missing"), Some(tx));
    wrong_node.evidence_id = "e_wrong_node".into();
    assert!(matches!(
        vault.add_taste_evidence(wrong_node),
        Err(StoreError::InvalidInput(_))
    ));

    let mut mismatch = evidence(Some("p_one"), Some("n_one"), Some(tx + 99));
    mismatch.evidence_id = "e_missing_tx".into();
    assert!(matches!(
        vault.add_taste_evidence(mismatch),
        Err(StoreError::ChangeNotFound(_))
    ));

    let mut partial = evidence(Some("p_one"), None, None);
    partial.evidence_id = "e_partial".into();
    assert!(matches!(
        vault.add_taste_evidence(partial),
        Err(StoreError::InvalidInput(_))
    ));

    // A vault_only source is refused before the row is stored.
    let private_tx = seed_post(
        &vault,
        "p_private",
        "stet",
        None,
        Visibility::Canon,
        true,
        "n_private",
        "Private phrase.",
        3,
    );
    let mut private = evidence(Some("p_private"), Some("n_private"), Some(private_tx));
    private.evidence_id = "e_private".into();
    private.scope_ref = "p_private".into();
    assert!(matches!(
        vault.add_taste_evidence(private),
        Err(StoreError::VaultOnly(_))
    ));
    assert_eq!(vault.list_taste_evidence().unwrap().len(), 1);

    vault.close().unwrap();
    let raw = raw_conn(&path);
    let update = raw.execute(
        "UPDATE taste_evidence SET subject = 'rewritten' WHERE evidence_id = 'e_one'",
        [],
    );
    assert!(update.is_err(), "taste evidence must be immutable");
    let delete = raw.execute("DELETE FROM taste_evidence WHERE evidence_id = 'e_one'", []);
    assert!(delete.is_err(), "taste evidence must be append-only");
}

#[test]
fn snapshots_are_versioned_coherent_and_latest_wins() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("snapshot.sqlite");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    seed_post(
        &vault,
        "p_one",
        "stet",
        None,
        Visibility::Canon,
        false,
        "n_one",
        "The lighthouse keeps watch. Short sentences win!",
        4,
    );

    let docs = vault.load_taste_corpus("global", "").unwrap();
    let rules = vec![TasteRule {
        rule_id: "r_one".into(),
        author_pubkey: "11".repeat(32),
        scope: "global".into(),
        scope_ref: String::new(),
        polarity: "prefer".into(),
        instruction: "short sentences".into(),
        active: true,
        created_at: 100,
        updated_at: 100,
    }];
    let evidence = vault.list_taste_evidence().unwrap();
    let first = analyze_taste(&docs, &rules, &evidence);
    let first_json = serde_json::to_string(&first).unwrap();
    let snapshot =
        |id: &str, created_at: i64, profile: &stet_vault::lineage::taste::TasteProfile| {
            NewTasteSnapshot {
                snapshot_id: id.into(),
                scope: "global".into(),
                scope_ref: String::new(),
                schema: TASTE_PROFILE_SCHEMA.into(),
                algorithm_version: TASTE_ALGORITHM_VERSION.into(),
                corpus_watermark: profile.corpus.corpus_watermark.clone(),
                profile_json: serde_json::to_string(profile).unwrap(),
                created_at,
            }
        };
    vault
        .save_taste_snapshot(snapshot("s_one", 1000, &first))
        .unwrap();
    let latest = vault.latest_taste_snapshot("global", "").unwrap().unwrap();
    assert_eq!(latest.snapshot_id, "s_one");
    assert_eq!(latest.profile_json, first_json);
    assert_eq!(latest.corpus_watermark, first.corpus.corpus_watermark);
    assert_eq!(latest.schema, TASTE_PROFILE_SCHEMA);

    // A changed corpus gets a different watermark and a newer snapshot; latest follows created_at.
    let mut changed_docs = docs.clone();
    changed_docs[0].text = "The lighthouse keeps watch on every storm.".into();
    let second = analyze_taste(&changed_docs, &rules, &evidence);
    assert_ne!(
        first.corpus.corpus_watermark,
        second.corpus.corpus_watermark
    );
    vault
        .save_taste_snapshot(snapshot("s_two", 2000, &second))
        .unwrap();
    let latest = vault.latest_taste_snapshot("global", "").unwrap().unwrap();
    assert_eq!(latest.snapshot_id, "s_two");
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 2);

    // Redundant snapshot columns must agree with the parsed profile JSON.
    let mut lying = snapshot("s_bad", 3000, &second);
    lying.algorithm_version = "wrong-version".into();
    assert!(matches!(
        vault.save_taste_snapshot(lying),
        Err(StoreError::InvalidInput(_))
    ));
    // Same scope + watermark + algorithm is the same immutable snapshot identity.
    assert!(vault
        .save_taste_snapshot(snapshot("s_dup", 3000, &second))
        .is_err());

    // Stored snapshots are not mutable through raw SQL.
    vault.close().unwrap();
    let raw = raw_conn(&path);
    assert!(raw
        .execute(
            "UPDATE taste_snapshots SET profile_json = '{}' WHERE snapshot_id = 's_two'",
            []
        )
        .is_err());
    assert!(raw
        .execute(
            "DELETE FROM taste_snapshots WHERE snapshot_id = 's_two'",
            []
        )
        .is_err());
}

#[test]
fn full_corpus_loader_excludes_private_and_pruned_and_honours_scope() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    seed_post(
        &vault,
        "p_pub",
        "general",
        None,
        Visibility::Canon,
        false,
        "n_pub",
        "Public words.",
        5,
    );
    seed_post(
        &vault,
        "p_other",
        "projects",
        None,
        Visibility::Canon,
        false,
        "n_other",
        "Project words.",
        6,
    );
    seed_post(
        &vault,
        "p_priv",
        "general",
        None,
        Visibility::Canon,
        true,
        "n_priv",
        "Private words.",
        7,
    );
    seed_post(
        &vault,
        "p_priv_child",
        "general",
        Some("p_priv"),
        Visibility::Canon,
        false,
        "n_priv_child",
        "Descendant must remain private.",
        8,
    );
    seed_post(
        &vault,
        "p_pruned",
        "general",
        None,
        Visibility::Pruned,
        false,
        "n_pruned",
        "Pruned negative evidence.",
        9,
    );

    let global = vault.load_taste_corpus("global", "").unwrap();
    let node_ids: Vec<&str> = global.iter().map(|doc| doc.node_id.as_str()).collect();
    assert_eq!(node_ids, vec!["n_other", "n_pub"]);
    assert!(global.iter().all(|doc| !doc.text.contains("Private")));
    assert!(global.iter().all(|doc| !doc.text.contains("Descendant")));
    assert!(global.iter().all(|doc| !doc.text.contains("Pruned")));

    let project = vault.load_taste_corpus("project", "projects").unwrap();
    assert_eq!(project.len(), 1);
    assert_eq!(project[0].post_id, "p_other");
    let document = vault.load_taste_corpus("document", "p_pub").unwrap();
    assert_eq!(document.len(), 1);
    assert_eq!(document[0].node_id, "n_pub");
    assert!(matches!(
        vault.load_taste_corpus("bad", ""),
        Err(StoreError::InvalidInput(_))
    ));

    // The analyzer gets the whole eligible corpus, not just the newest document.
    let profile = analyze_taste(&global, &[], &[]);
    assert_eq!(profile.corpus.document_count, 2);
    assert_eq!(profile.corpus.node_count, 2);

    // The orchestrated full-corpus pass applies scoped rules: global everywhere, document only to
    // that document, project to its board and that board's documents.
    let mut global_rule = rule("global", "", "prefer", "short sentences");
    global_rule.rule_id = "r_global".into();
    vault.add_taste_rule(global_rule).unwrap();
    let mut document_rule = rule("document", "p_pub", "avoid", "no semicolons");
    document_rule.rule_id = "r_doc".into();
    vault.add_taste_rule(document_rule).unwrap();
    let mut project_rule = rule("project", "general", "prefer", "concrete nouns");
    project_rule.rule_id = "r_project".into();
    vault.add_taste_rule(project_rule).unwrap();

    let public_profile = vault.analyze_taste_corpus("document", "p_pub").unwrap();
    assert_eq!(public_profile.corpus.document_count, 1);
    assert_eq!(
        public_profile
            .rules
            .iter()
            .map(|rule| rule.rule_id.as_str())
            .collect::<Vec<_>>(),
        vec!["r_doc", "r_global", "r_project"]
    );
    let global_profile = vault.analyze_taste_corpus("global", "").unwrap();
    assert_eq!(global_profile.corpus.document_count, 2);
    assert_eq!(global_profile.rules.len(), 1);
    assert_eq!(global_profile.rules[0].rule_id, "r_global");
    vault.close().unwrap();
}

#[test]
fn global_taste_corpus_excludes_the_dsh_import_board_unless_asked_for_explicitly() {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(human_actor()).unwrap();
    seed_post(
        &vault,
        "p_mine",
        "general",
        None,
        Visibility::Canon,
        false,
        "n_mine",
        "The author's own sentence.",
        11,
    );
    seed_post(
        &vault,
        "p_dsh_prompt",
        DSH_BOARD,
        None,
        Visibility::Canon,
        false,
        "n_dsh_prompt",
        "A prompt the author typed to the model.",
        12,
    );
    seed_post(
        &vault,
        "p_dsh_response",
        DSH_BOARD,
        Some("p_dsh_prompt"),
        Visibility::Canon,
        false,
        "n_dsh_response",
        "The model's answer, which is not the author's voice.",
        13,
    );
    // A board that merely shares the prefix is NOT the import board.
    seed_post(
        &vault,
        "p_dshnotes",
        "dshnotes",
        None,
        Visibility::Canon,
        false,
        "n_dshnotes",
        "An unrelated board that happens to start with dsh.",
        14,
    );

    let global = vault.load_taste_corpus("global", "").unwrap();
    let node_ids: Vec<&str> = global.iter().map(|doc| doc.node_id.as_str()).collect();
    assert_eq!(node_ids, vec!["n_dshnotes", "n_mine"]);
    assert!(
        global
            .iter()
            .all(|doc| doc.post_id != "p_dsh_prompt" && doc.post_id != "p_dsh_response"),
        "imported DSH messages never enter the global taste corpus"
    );
    let profile = vault.analyze_taste_corpus("global", "").unwrap();
    assert_eq!(profile.corpus.document_count, 2);

    // Explicit scopes still reach the import board and its documents.
    let project = vault.load_taste_corpus("project", DSH_BOARD).unwrap();
    assert_eq!(project.len(), 2);
    assert!(project.iter().all(|doc| doc.post_id.starts_with("p_dsh_")));
    let document = vault
        .load_taste_corpus("document", "p_dsh_response")
        .unwrap();
    assert_eq!(document.len(), 1);
    assert_eq!(document[0].node_id, "n_dsh_response");

    // The board isolation is a taste-corpus rule only: every post stays readable, including
    // through the export projection the agent tools use.
    assert_eq!(vault.list_posts().unwrap().len(), 4);
    let exported: Vec<String> = vault
        .list_posts_for_export()
        .unwrap()
        .into_iter()
        .map(|post| post.post_id)
        .collect();
    assert!(exported.iter().any(|id| id == "p_dsh_prompt"));
    assert!(exported.iter().any(|id| id == "p_dsh_response"));
    vault.close().unwrap();
}
