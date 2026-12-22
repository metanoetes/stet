//! Phase B store-invariant acceptance for the Arrow layer.
//!
//! Every graph rule is enforced by the store inside its writer transaction over the **active**
//! edges (`proposed` + `canon`): `tag` is refused, one Arrow per `(source, target, type, anchor)`
//! slot, functional `alias_of` / `next` / `starts` / `answers`, acyclic `subtag_of` (walked with
//! `alias_of`) / `next` / `answers`. Pruning is always allowed and un-pruning rechecks. A bot may
//! not attach an Arrow to a recursive `vault_only` closure; export reads drop private and pruned
//! rows. A bot may write exactly one change: the initial snapshot of a post it authored.
//!
//! Raw `rusqlite` connections are used only to plant a row the store itself refuses to write
//! (a surviving `tag` Arrow) so the re-activation path can be exercised.

use std::path::PathBuf;

use rusqlite::{params, Connection};
use stet_vault::store::*;
use tempfile::{tempdir, TempDir};

const KEY_BYTES: [u8; 32] = [0x5d; 32];
const HUMAN: [u8; 32] = [0x11; 32];
const BOT: [u8; 32] = [0x21; 32];
const BOT2: [u8; 32] = [0x22; 32];

fn key() -> Key {
    Key::from_bytes(KEY_BYTES)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn raw_conn(dir: &TempDir) -> Connection {
    let path: PathBuf = dir.path().join("stet.db");
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\";", hex(&KEY_BYTES)))
        .unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn
}

fn actor(kind: ActorKind, pubkey: [u8; 32]) -> NewActor {
    NewActor {
        pubkey,
        kind,
        label: format!("{kind:?} actor"),
        parent_pubkey: if kind == ActorKind::Bot {
            Some(HUMAN)
        } else {
            None
        },
        created_at: 1,
    }
}

fn post(post_id: &str, parent: Option<&str>, vault_only: bool) -> NewPost {
    NewPost {
        post_id: post_id.into(),
        parent_post_id: parent.map(str::to_string),
        author_pubkey: HUMAN,
        board: "stet".into(),
        visibility: Visibility::Canon,
        vault_only,
        created_at: 10,
    }
}

fn arrow(edge_type: &str, source: &str, target: &str, author: [u8; 32]) -> NewEdge {
    NewEdge {
        edge_id: format!("e_{edge_type}_{source}_{target}"),
        source_post_id: source.into(),
        target_post_id: target.into(),
        edge_type: edge_type.into(),
        author_pubkey: author,
        rationale: String::new(),
        status: None,
        anchor_node_id: None,
        data_json: "{}".into(),
        created_at: 20,
    }
}

fn arrow_id(edge: &NewEdge) -> &str {
    &edge.edge_id
}

fn standing(mut edge: NewEdge, status: EdgeStatus) -> NewEdge {
    edge.status = Some(status);
    edge
}

/// A vault with a human, two bots, and six root posts `p_a` .. `p_f`.
fn seeded() -> Vault {
    let vault = Vault::open_in_memory(key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_actor(actor(ActorKind::Bot, BOT)).unwrap();
    vault.create_actor(actor(ActorKind::Bot, BOT2)).unwrap();
    for post_id in ["p_a", "p_b", "p_c", "p_d", "p_e", "p_f"] {
        vault.create_post(post(post_id, None, false)).unwrap();
    }
    vault
}

fn conflict<T: std::fmt::Debug>(result: Result<T, StoreError>, occupant: &str) {
    match result {
        Err(StoreError::EdgeConflict(reason)) => assert!(
            reason.contains(occupant),
            "the conflict names {occupant:?}: {reason}"
        ),
        other => panic!("expected EdgeConflict naming {occupant:?}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------------------------

#[test]
fn tag_is_refused_for_every_author_and_every_status() {
    let vault = seeded();
    // A human may request any status; every one of them is refused for `tag`.
    for status in [
        None,
        Some(EdgeStatus::Canon),
        Some(EdgeStatus::Proposed),
        Some(EdgeStatus::Pruned),
    ] {
        let edge = match status {
            None => arrow("tag", "p_a", "p_b", HUMAN),
            Some(status) => standing(arrow("tag", "p_a", "p_b", HUMAN), status),
        };
        match vault.create_edge(edge) {
            Err(StoreError::EdgeTypeRejected(rejected)) => assert_eq!(rejected, "tag"),
            other => panic!("{status:?}: expected EdgeTypeRejected, got {other:?}"),
        }
    }
    // A bot's default and only legal status is refused the same way (requesting another status
    // is an authorization error that fires first, as before).
    match vault.create_edge(arrow("tag", "p_a", "p_b", BOT)) {
        Err(StoreError::EdgeTypeRejected(rejected)) => assert_eq!(rejected, "tag"),
        other => panic!("expected EdgeTypeRejected, got {other:?}"),
    }
    assert!(vault.list_edges().unwrap().is_empty());
    // The successor type is accepted from the same source and target.
    vault
        .create_edge(arrow("subtag_of", "p_a", "p_b", HUMAN))
        .unwrap();
    assert_eq!(vault.list_edges().unwrap().len(), 1);
    vault.close().unwrap();
}

#[test]
fn a_surviving_tag_row_cannot_be_activated_but_may_still_be_pruned() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("stet.db");
    let vault = Vault::open(&path, key()).unwrap();
    vault.create_actor(actor(ActorKind::Human, HUMAN)).unwrap();
    vault.create_post(post("p_a", None, false)).unwrap();
    vault.create_post(post("p_b", None, false)).unwrap();
    vault.close().unwrap();

    // Plant a row only a pre-v6 build could have written.
    let raw = raw_conn(&dir);
    raw.execute(
        "INSERT INTO post_edges \
           (edge_id, source_post_id, target_post_id, edge_type, author_pubkey, rationale, status, created_at) \
         VALUES ('e_legacy_tag', 'p_a', 'p_b', 'tag', ?1, 'legacy', 'pruned', 1)",
        params![HUMAN.as_slice()],
    )
    .unwrap();
    drop(raw);

    let vault = Vault::open(&path, key()).unwrap();
    for status in [EdgeStatus::Canon, EdgeStatus::Proposed] {
        match vault.set_edge_status("e_legacy_tag", &HUMAN, status) {
            Err(StoreError::EdgeTypeRejected(rejected)) => assert_eq!(rejected, "tag"),
            other => panic!("{status:?}: expected EdgeTypeRejected, got {other:?}"),
        }
        assert_eq!(
            vault.get_edge("e_legacy_tag").unwrap().unwrap().status,
            EdgeStatus::Pruned
        );
    }
    vault
        .set_edge_status("e_legacy_tag", &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Functional and acyclic types
// ---------------------------------------------------------------------------------------------

#[test]
fn next_is_functional_and_acyclic_over_proposed_and_canon() {
    let vault = seeded();
    let ab = arrow("next", "p_a", "p_b", HUMAN);
    vault.create_edge(ab.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_a", "p_c", HUMAN)),
        arrow_id(&ab),
    );

    // a -> b -> c; c -> a would close the cycle, and so would c -> d -> a.
    vault
        .create_edge(arrow("next", "p_b", "p_c", HUMAN))
        .unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_c", "p_a", HUMAN)),
        "cycle",
    );
    vault
        .create_edge(arrow("next", "p_c", "p_d", HUMAN))
        .unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_d", "p_a", HUMAN)),
        "cycle",
    );

    // Incoming degree is not capped: a second post may point at b.
    vault
        .create_edge(arrow("next", "p_e", "p_b", HUMAN))
        .unwrap();

    // A bot proposal is active too: it holds the slot and can close a cycle.
    let fa = arrow("next", "p_f", "p_a", BOT);
    vault.create_edge(fa.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_f", "p_b", HUMAN)),
        arrow_id(&fa),
    );
    // ... and a chain of proposals alone is checked the same way: x -> y -> f is proposed, so
    // f -> x (once f's own slot is free) closes a loop of nothing but proposals.
    vault.create_post(post("p_x", None, false)).unwrap();
    vault.create_post(post("p_y", None, false)).unwrap();
    vault
        .create_edge(arrow("next", "p_x", "p_y", BOT2))
        .unwrap();
    vault
        .create_edge(arrow("next", "p_y", "p_f", BOT2))
        .unwrap();
    vault
        .set_edge_status(arrow_id(&fa), &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_f", "p_x", BOT2)),
        "cycle",
    );
    // Pruning the proposal freed the slot for a human Arrow.
    vault
        .create_edge(arrow("next", "p_f", "p_b", HUMAN))
        .unwrap();
    assert_eq!(vault.list_edges().unwrap().len(), 8);
    vault.close().unwrap();
}

#[test]
fn starts_is_functional_per_source_and_has_no_cycle_rule() {
    let vault = seeded();
    let ta = arrow("starts", "p_a", "p_b", HUMAN);
    vault.create_edge(ta.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("starts", "p_a", "p_c", HUMAN)),
        arrow_id(&ta),
    );
    // Another thread may start at the same post, and a `starts` Arrow may point back at its own
    // source's thread post: `starts` is a head pointer, not an ordering, so there is no cycle rule.
    vault
        .create_edge(arrow("starts", "p_c", "p_b", HUMAN))
        .unwrap();
    vault
        .create_edge(arrow("starts", "p_b", "p_a", HUMAN))
        .unwrap();
    let bot_starts = arrow("starts", "p_d", "p_e", BOT);
    vault.create_edge(bot_starts.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("starts", "p_d", "p_f", HUMAN)),
        arrow_id(&bot_starts),
    );
    vault.close().unwrap();
}

#[test]
fn answers_is_functional_and_acyclic() {
    let vault = seeded();
    let answer = arrow("answers", "p_b", "p_a", HUMAN);
    vault.create_edge(answer.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("answers", "p_b", "p_c", HUMAN)),
        arrow_id(&answer),
    );
    // The prompt answering its response would be a two-node cycle.
    conflict(
        vault.create_edge(arrow("answers", "p_a", "p_b", HUMAN)),
        "cycle",
    );
    // Another response may answer the same prompt.
    vault
        .create_edge(arrow("answers", "p_c", "p_a", HUMAN))
        .unwrap();
    // A longer loop: c answers a, so a answering c closes a -> c -> a.
    conflict(
        vault.create_edge(arrow("answers", "p_a", "p_c", HUMAN)),
        "cycle",
    );
    vault.close().unwrap();
}

#[test]
fn subtag_of_is_acyclic_allows_many_parents_and_walks_alias_of_too() {
    let vault = seeded();
    vault.create_post(post("p_grace", None, false)).unwrap();
    vault.create_post(post("p_law", None, false)).unwrap();

    // Filing is a DAG with many parents allowed: a under grace and under law, b under grace,
    // law under grace (so a is filed two levels deep as well as directly).
    for (source, target) in [
        ("p_a", "p_grace"),
        ("p_a", "p_law"),
        ("p_b", "p_grace"),
        ("p_law", "p_grace"),
    ] {
        vault
            .create_edge(arrow("subtag_of", source, target, HUMAN))
            .unwrap();
    }
    // Nothing may file an ancestor under its own descendant, near or far.
    for (source, target) in [
        ("p_grace", "p_a"),
        ("p_grace", "p_b"),
        ("p_grace", "p_law"),
        ("p_law", "p_a"),
    ] {
        conflict(
            vault.create_edge(arrow("subtag_of", source, target, HUMAN)),
            "cycle",
        );
    }
    // A bot proposal files a new post, and a bot proposal closes a cycle the same way.
    vault
        .create_edge(arrow("subtag_of", "p_c", "p_grace", BOT))
        .unwrap();
    conflict(
        vault.create_edge(arrow("subtag_of", "p_grace", "p_c", BOT)),
        "cycle",
    );
    vault
        .create_edge(arrow("subtag_of", "p_grace", "p_d", BOT))
        .unwrap();

    // The cycle check walks `subtag_of` and `alias_of` together: an alias resolves to its
    // target, so grace alias_of c (c is filed under grace) is a loop through the alias.
    conflict(
        vault.create_edge(arrow("alias_of", "p_grace", "p_c", HUMAN)),
        "cycle",
    );
    // Conversely a filing step under an alias of an ancestor loops too: e alias_of a (filed
    // under grace), then grace filed under e walks e -> a -> grace.
    vault
        .create_edge(arrow("alias_of", "p_e", "p_a", HUMAN))
        .unwrap();
    conflict(
        vault.create_edge(arrow("subtag_of", "p_grace", "p_e", HUMAN)),
        "cycle",
    );
    // A pure alias chain that does not come back is fine: f alias_of grace.
    vault
        .create_edge(arrow("alias_of", "p_f", "p_grace", HUMAN))
        .unwrap();
    // Un-typed Arrows do not take part in the walk: supports grace -> c is no cycle.
    vault
        .create_edge(arrow("supports", "p_grace", "p_c", HUMAN))
        .unwrap();
    vault.close().unwrap();
}

#[test]
fn alias_of_is_functional_and_acyclic() {
    let vault = seeded();
    let alias = arrow("alias_of", "p_a", "p_b", HUMAN);
    vault.create_edge(alias.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("alias_of", "p_a", "p_c", HUMAN)),
        arrow_id(&alias),
    );
    // b alias_of a would make a resolve to itself.
    conflict(
        vault.create_edge(arrow("alias_of", "p_b", "p_a", HUMAN)),
        "cycle",
    );
    // Another alias may point at the same canonical post ...
    vault
        .create_edge(arrow("alias_of", "p_c", "p_b", HUMAN))
        .unwrap();
    // ... but b may then not alias c either: walk from c, c -> b reaches source b.
    conflict(
        vault.create_edge(arrow("alias_of", "p_b", "p_c", HUMAN)),
        "cycle",
    );
    vault
        .create_edge(arrow("alias_of", "p_d", "p_b", HUMAN))
        .unwrap();
    // A bot proposal holds the functional slot too.
    let proposal = arrow("alias_of", "p_e", "p_f", BOT);
    vault.create_edge(proposal.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("alias_of", "p_e", "p_a", HUMAN)),
        arrow_id(&proposal),
    );
    vault.close().unwrap();
}

#[test]
fn untyped_arrows_keep_cycles_and_repeats_per_slot() {
    let vault = seeded();
    vault
        .create_edge(arrow("supports", "p_a", "p_b", HUMAN))
        .unwrap();
    vault
        .create_edge(arrow("supports", "p_b", "p_a", HUMAN))
        .unwrap();
    vault
        .create_edge(arrow("supports", "p_c", "p_a", HUMAN))
        .unwrap();
    vault
        .create_edge(arrow("echoes", "p_a", "p_b", HUMAN))
        .unwrap();
    let ab = arrow("supports", "p_a", "p_b", HUMAN);
    conflict(vault.create_edge(ab.clone()), arrow_id(&ab));
    // A different anchor is a different slot.
    vault
        .create_edge(NewEdge {
            edge_id: "e_supports_p_a_p_b_anchored".into(),
            anchor_node_id: Some("n_1".into()),
            ..arrow("supports", "p_a", "p_b", BOT)
        })
        .unwrap();
    assert_eq!(vault.list_edges().unwrap().len(), 5);
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Standing changes
// ---------------------------------------------------------------------------------------------

#[test]
fn pruning_is_always_allowed_and_unpruning_rechecks_every_rule() {
    let vault = seeded();
    let ab = arrow("next", "p_a", "p_b", HUMAN);
    vault.create_edge(ab.clone()).unwrap();
    conflict(
        vault.create_edge(arrow("next", "p_a", "p_c", HUMAN)),
        arrow_id(&ab),
    );

    // A human may file a row straight into `pruned`; pruned rows never occupy a slot.
    let ac = standing(arrow("next", "p_a", "p_c", HUMAN), EdgeStatus::Pruned);
    vault.create_edge(ac.clone()).unwrap();
    // Un-pruning it collides with the live a -> b; the row stays pruned. Both `canon` and a
    // store-level `proposed` target are refused: both are active.
    for status in [EdgeStatus::Canon, EdgeStatus::Proposed] {
        conflict(
            vault.set_edge_status(arrow_id(&ac), &HUMAN, status),
            arrow_id(&ab),
        );
        assert_eq!(
            vault.get_edge(arrow_id(&ac)).unwrap().unwrap().status,
            EdgeStatus::Pruned
        );
    }
    // Pruning is idempotent and always allowed, even when nothing else changes.
    vault
        .set_edge_status(arrow_id(&ab), &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault
        .set_edge_status(arrow_id(&ab), &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    // With a -> b retired, a -> c can be lit, and a -> b can no longer be.
    vault
        .set_edge_status(arrow_id(&ac), &HUMAN, EdgeStatus::Canon)
        .unwrap();
    conflict(
        vault.set_edge_status(arrow_id(&ab), &HUMAN, EdgeStatus::Canon),
        arrow_id(&ac),
    );

    // Cycles are rechecked on un-pruning: b -> c -> a is pruned on the floor; with a -> c alive
    // it is a cycle (c -> a -> c), after pruning a -> c it is a plain chain.
    vault
        .create_edge(arrow("next", "p_c", "p_d", HUMAN))
        .unwrap();
    let da = standing(arrow("next", "p_d", "p_a", HUMAN), EdgeStatus::Pruned);
    vault.create_edge(da.clone()).unwrap();
    conflict(
        vault.set_edge_status(arrow_id(&da), &HUMAN, EdgeStatus::Canon),
        "cycle",
    );
    vault
        .set_edge_status(arrow_id(&ac), &HUMAN, EdgeStatus::Pruned)
        .unwrap();
    vault
        .set_edge_status(arrow_id(&da), &HUMAN, EdgeStatus::Canon)
        .unwrap();

    // Missing edges and bots are refused exactly as before.
    assert!(matches!(
        vault.set_edge_status("e_missing", &HUMAN, EdgeStatus::Pruned),
        Err(StoreError::EdgeNotFound(_))
    ));
    assert!(matches!(
        vault.set_edge_status(arrow_id(&da), &BOT, EdgeStatus::Pruned),
        Err(StoreError::BotCannotChangeEdgeStatus)
    ));
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Privacy: vault_only closure on bot Arrows and export reads
// ---------------------------------------------------------------------------------------------

#[test]
fn bot_arrows_refuse_vault_only_closures_on_either_end_and_export_reads_drop_them() {
    let vault = seeded();
    vault.create_post(post("p_priv", None, true)).unwrap();
    // Not flagged itself, but inside the closure through its parent.
    vault
        .create_post(post("p_priv_child", Some("p_priv"), false))
        .unwrap();
    // A public parent does not make its child private.
    vault
        .create_post(post("p_a_child", Some("p_a"), false))
        .unwrap();

    // Either end, either direction: the bot is refused and the message names the private post.
    for (source, target, private) in [
        ("p_b", "p_priv", "p_priv"),
        ("p_priv", "p_b", "p_priv"),
        ("p_b", "p_priv_child", "p_priv_child"),
        ("p_priv_child", "p_b", "p_priv_child"),
        ("p_priv", "p_priv_child", "p_priv"),
    ] {
        match vault.create_edge(arrow("subtag_of", source, target, BOT)) {
            Err(StoreError::VaultOnly(named)) => assert_eq!(named, private, "{source} -> {target}"),
            other => panic!("{source} -> {target}: expected VaultOnly, got {other:?}"),
        }
    }
    assert!(vault.list_edges().unwrap().is_empty());

    // A second bot is refused the same way; a human's local UI may still draw these Arrows.
    match vault.create_edge(arrow("supports", "p_b", "p_priv", BOT2)) {
        Err(StoreError::VaultOnly(private)) => assert_eq!(private, "p_priv"),
        other => panic!("expected VaultOnly, got {other:?}"),
    }
    let human_into_private = arrow("subtag_of", "p_b", "p_priv", HUMAN);
    vault.create_edge(human_into_private.clone()).unwrap();
    let human_out_of_private = arrow("supports", "p_priv", "p_a_child", HUMAN);
    vault.create_edge(human_out_of_private.clone()).unwrap();
    // Outside the closure the bot is free.
    let bot_public = arrow("subtag_of", "p_c", "p_a_child", BOT);
    vault.create_edge(bot_public.clone()).unwrap();
    assert_eq!(vault.list_edges().unwrap().len(), 3);

    // Export reads: private closure and pruned posts are gone, and so is every Arrow touching
    // them; the local UI's `list_posts` / `list_edges` keep everything.
    let ids = |posts: &[Post]| -> Vec<String> {
        let mut ids = posts
            .iter()
            .map(|post| post.post_id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };
    let expected_all = [
        "p_a",
        "p_a_child",
        "p_b",
        "p_c",
        "p_d",
        "p_e",
        "p_f",
        "p_priv",
        "p_priv_child",
    ];
    assert_eq!(ids(&vault.list_posts().unwrap()), expected_all);
    let mut expected_export: Vec<String> = expected_all
        .iter()
        .filter(|id| !id.starts_with("p_priv"))
        .map(|id| (*id).to_string())
        .collect();
    assert_eq!(
        ids(&vault.list_posts_for_export().unwrap()),
        expected_export
    );
    let exported = vault.list_edges_for_export().unwrap();
    assert_eq!(
        exported
            .iter()
            .map(|edge| edge.edge_id.as_str())
            .collect::<Vec<_>>(),
        vec![bot_public.edge_id.as_str()]
    );
    assert_eq!(exported[0].status, EdgeStatus::Proposed);
    assert_eq!(vault.list_edges().unwrap().len(), 3);

    // Pruning hides a post from export too (and its Arrows with it), while the UI still sees it.
    vault
        .set_post_visibility("p_a_child", &HUMAN, Visibility::Pruned)
        .unwrap();
    expected_export.retain(|id| id != "p_a_child");
    assert_eq!(
        ids(&vault.list_posts_for_export().unwrap()),
        expected_export
    );
    assert!(vault.list_edges_for_export().unwrap().is_empty());
    assert_eq!(vault.list_edges().unwrap().len(), 3);
    assert_eq!(vault.list_posts().unwrap().len(), 9);
    // A pruned post is not private: a bot Arrow into it is stored (and hidden from export).
    vault
        .create_edge(arrow("echoes", "p_d", "p_a_child", BOT))
        .unwrap();
    assert!(vault.list_edges_for_export().unwrap().is_empty());

    // A missing endpoint is a typed error, never a raw foreign-key failure.
    assert!(matches!(
        vault.create_edge(arrow("subtag_of", "p_b", "p_missing", BOT)),
        Err(StoreError::PostNotFound(_))
    ));
    assert!(matches!(
        vault.create_edge(arrow("subtag_of", "p_missing", "p_b", HUMAN)),
        Err(StoreError::PostNotFound(_))
    ));
    vault.close().unwrap();
}

// ---------------------------------------------------------------------------------------------
// Bot initial snapshot
// ---------------------------------------------------------------------------------------------

fn snapshot(post_id: &str, author: [u8; 32], hash_byte: u8, base: Option<i64>) -> NewChange {
    let mut change_hash = [0u8; 32];
    change_hash[0] = hash_byte;
    NewChange {
        post_id: post_id.into(),
        author_pubkey: author,
        change_hash,
        heads: vec![format!("head-{hash_byte}")],
        change_bytes: vec![hash_byte, 1, 2, 3],
        created_at: 100,
        base_tx_id: base,
        nodes: Some(vec![NodeInput {
            node_id: "n_0".into(),
            ordinal: 0,
            kind: NodeKind::Paragraph,
            text: format!("snapshot {hash_byte}"),
            attribution_json: "[]".into(),
        }]),
    }
}

#[test]
fn bot_initial_snapshot_is_a_one_shot_for_its_own_post_and_leaves_the_human_path_alone() {
    let vault = seeded();
    let mut bot_post = post("p_bot", None, false);
    bot_post.author_pubkey = BOT;
    vault.create_post(bot_post).unwrap();
    vault.create_post(post("p_human", None, false)).unwrap();
    let mut other_bot_post = post("p_other_bot", None, false);
    other_bot_post.author_pubkey = BOT2;
    vault.create_post(other_bot_post).unwrap();

    // Later edits stay human-only: a bot cannot use append_change at all.
    assert!(matches!(
        vault.append_change(snapshot("p_bot", BOT, 1, None)),
        Err(StoreError::BotCannotAuthorChange)
    ));
    assert!(vault.list_changes("p_bot", None).unwrap().is_empty());

    // The first snapshot of its own post succeeds and projects the nodes.
    let ack = vault
        .append_bot_initial_change(snapshot("p_bot", BOT, 1, None))
        .unwrap();
    assert_eq!(ack.tx_id(), Some(1));
    let changes = vault.list_changes("p_bot", None).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].author_pubkey, BOT);
    let nodes = vault.list_nodes("p_bot").unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].text, "snapshot 1");

    // A second snapshot is refused whatever base it names; nothing more is written.
    for base in [None, Some(1), Some(99)] {
        match vault.append_bot_initial_change(snapshot("p_bot", BOT, 2, base)) {
            Err(StoreError::BotSnapshotNotFirst {
                post_id,
                base_tx_id,
                current_tx_id,
            }) => {
                assert_eq!(post_id, "p_bot");
                assert_eq!(base_tx_id, base);
                assert_eq!(current_tx_id, Some(1));
            }
            other => panic!("base {base:?}: expected BotSnapshotNotFirst, got {other:?}"),
        }
    }
    // Still a bot-only wall: the bot cannot sneak in through append_change on top either.
    assert!(matches!(
        vault.append_change(snapshot("p_bot", BOT, 3, Some(1))),
        Err(StoreError::BotCannotAuthorChange)
    ));
    assert_eq!(vault.list_changes("p_bot", None).unwrap().len(), 1);

    // Author mismatch: a bot may snapshot only a post it authored; the human's post and another
    // bot's post are closed to it, and stay untouched.
    for post_id in ["p_human", "p_other_bot", "p_a"] {
        match vault.append_bot_initial_change(snapshot(post_id, BOT, 4, None)) {
            Err(StoreError::BotSnapshotAuthorMismatch(mismatch)) => assert_eq!(mismatch, post_id),
            other => panic!("{post_id}: expected BotSnapshotAuthorMismatch, got {other:?}"),
        }
        assert!(vault.list_changes(post_id, None).unwrap().is_empty());
    }
    // The other bot may snapshot its own post.
    let other_tx = vault
        .append_bot_initial_change(snapshot("p_other_bot", BOT2, 5, None))
        .unwrap()
        .tx_id()
        .unwrap();
    assert_eq!(other_tx, 2, "tx ids are global AUTOINCREMENT");

    // Humans and unknown actors cannot use the bot path; a missing post is typed.
    assert!(matches!(
        vault.append_bot_initial_change(snapshot("p_human", HUMAN, 6, None)),
        Err(StoreError::BotSnapshotRequiresBot)
    ));
    assert!(matches!(
        vault.append_bot_initial_change(snapshot("p_human", [0x99; 32], 6, None)),
        Err(StoreError::ActorNotFound(_))
    ));
    assert!(matches!(
        vault.append_bot_initial_change(snapshot("p_missing", BOT, 6, None)),
        Err(StoreError::PostNotFound(_))
    ));
    assert!(vault.list_changes("p_human", None).unwrap().is_empty());

    // The human path is unchanged: a named base on an empty post is stale, the first change
    // lands with base None, a second None base is stale, and a human edits on top of the bot
    // snapshot with its tx as the base.
    assert!(matches!(
        vault.append_change(snapshot("p_human", HUMAN, 7, Some(1))),
        Err(StoreError::StaleBase { .. })
    ));
    let human_tx = vault
        .append_change(snapshot("p_human", HUMAN, 7, None))
        .unwrap()
        .tx_id()
        .unwrap();
    assert!(human_tx > other_tx);
    assert!(matches!(
        vault.append_change(snapshot("p_human", HUMAN, 8, None)),
        Err(StoreError::StaleBase {
            expected: None,
            actual: Some(3),
            ..
        })
    ));
    let on_top = vault
        .append_change(snapshot("p_bot", HUMAN, 9, Some(1)))
        .unwrap()
        .tx_id()
        .unwrap();
    assert_eq!(on_top, 4);
    assert_eq!(vault.list_changes("p_bot", None).unwrap().len(), 2);
    assert_eq!(vault.list_nodes("p_bot").unwrap()[0].text, "snapshot 9");
    // After the human edit the post is still past its first change for the bot.
    assert!(matches!(
        vault.append_bot_initial_change(snapshot("p_bot", BOT, 10, None)),
        Err(StoreError::BotSnapshotNotFirst {
            current_tx_id: Some(4),
            ..
        })
    ));
    // A duplicate change hash on the human path is still a duplicate.
    assert!(matches!(
        vault.append_change(snapshot("p_human", HUMAN, 7, Some(human_tx))),
        Err(StoreError::DuplicateChange { .. })
    ));
    vault.close().unwrap();
}
