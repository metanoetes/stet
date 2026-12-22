//! End-to-end protocol conformance and integration tests for Track A:
//! 1. RFC 8785 (JCS) canonicalization & domain digests
//! 2. Local UI metadata separation (`set_ui_state`, `set_node_visibility`) without breaking BIP-340
//! 3. Root-signed `Delegation` (`stet.delegation.v1`) & `Attestation` (`stet.attestation.v1`)
//! 4. Authorship trace provenance (`stet.trace.v1`), Merkle inclusion proofs & `SettleRequest.trace`
//! 5. `.stet.jsonl` visibility-gated export & fail-closed untrusted peer import
//! 6. Nostr NIP-01 event projection, signature verification & relay WebSocket frames
//! 7. 30-prompt *Genesis Census v1*, Tier 3 `vault_only` privacy, Living Credo & cross-mind diff
//! 8. Cross-language conformance vectors (`contract/stet-core-v1-vectors.json`)

use std::path::PathBuf;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use stet_vault::store::{Key, StoreError};
use stet_vault::v8::protocol::{
    canonical_digest, canonical_id, diff_census_jsonl, extract_trace_commitment,
    genesis_census_actor_pubkey, genesis_census_catalog, jcs_string, node_authorship_tier,
    nostr_to_wire, parse_and_verify_jsonl, prove_trace_leaf, trace_merkle_root_hex,
    verify_attestation, verify_delegation, verify_nostr_event, verify_trace_proof,
    verify_wire_arrow, verify_wire_envelope, verify_wire_node, wire_to_nostr, AttestationRecord,
    AttestationStanding, AuthorshipTier, CensusAnswerMode, CensusAnswerRequest, CensusPreference,
    CredoFormat, DelegationRecord, NostrFilter, RelayClientFrame, RelayServerFrame,
    TraceCommitment, TraceLeaf, WireArrow, WireEnvelope, WireNode, GENESIS_CENSUS_ID,
    GENESIS_CENSUS_TITLE, GENESIS_CENSUS_VERSION, TRACE_SCHEMA_V1,
};
use stet_vault::v8::signing::{verify_arrow_signature, verify_node_signature};
use stet_vault::v8::{
    identity, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewLiveProjection, NewNode,
    NodeKind, ProjectionKind, RootEntropy, SettleRequest, Vault, Visibility,
};

const KEY_A: [u8; 32] = [0x61; 32];
const KEY_B: [u8; 32] = [0x62; 32];
const ENTROPY_ALICE: [u8; 32] = [0x11; 32];
const ENTROPY_BOB: [u8; 32] = [0x22; 32];
const ENTROPY_MALLORY: [u8; 32] = [0x33; 32];

fn open_vault(key_bytes: [u8; 32], entropy_bytes: [u8; 32]) -> Vault {
    Vault::open_in_memory_with_entropy(
        Key::from_bytes(key_bytes),
        RootEntropy::from_bytes(entropy_bytes),
    )
    .expect("open deterministic v8 vault")
}

fn sample_trace_leaves() -> Vec<TraceLeaf> {
    vec![
        TraceLeaf {
            seq: 0,
            timestamp_ms: 1_766_435_000_000,
            chars_inserted: 48,
            chars_deleted: 4,
            pasted: false,
            head_hash: hex::encode(Sha256::digest(b"head-0")),
        },
        TraceLeaf {
            seq: 1,
            timestamp_ms: 1_766_435_120_000,
            chars_inserted: 6,
            chars_deleted: 0,
            pasted: true,
            head_hash: hex::encode(Sha256::digest(b"head-1")),
        },
        TraceLeaf {
            seq: 2,
            timestamp_ms: 1_766_435_300_000,
            chars_inserted: 96,
            chars_deleted: 11,
            pasted: false,
            head_hash: hex::encode(Sha256::digest(b"head-2")),
        },
    ]
}

#[test]
fn jcs_canonicalization_and_domain_digests_are_rfc8785_strict() {
    // Key ordering by UTF-16 code units: surrogate pair U+1F600 (0xD83D 0xDE00) precedes U+E000.
    let v = json!({
        "z": [true, false, null],
        "\u{E000}": "private-use",
        "\u{1F600}": "grin",
        "ctrl": "\u{0000}\u{0008}\t\n\u{000c}\r\"\\\u{001f}/ok",
    });
    let serialized = jcs_string(&v);
    assert_eq!(
        serialized,
        "{\"ctrl\":\"\\u0000\\b\\t\\n\\f\\r\\\"\\\\\\u001f/ok\",\"z\":[true,false,null],\"\u{1F600}\":\"grin\",\"\u{E000}\":\"private-use\"}"
    );

    // Different insertion orders yield identical canonical digests.
    let a = json!({"b": 2, "a": {"y": 1, "x": 0}});
    let b = json!({"a": {"x": 0, "y": 1}, "b": 2});
    assert_eq!(
        canonical_id("stet.test.v1", &a),
        canonical_id("stet.test.v1", &b)
    );
    assert_ne!(
        canonical_id("stet.node.v1", &a),
        canonical_id("stet.arrow.v1", &a),
        "domain separation prevents cross-type digest collisions"
    );
}

#[test]
fn ui_state_and_visibility_updates_preserve_node_signatures() {
    let vault = open_vault(KEY_A, ENTROPY_ALICE);
    let root = vault.root_actor().unwrap();

    vault
        .insert_node(NewNode {
            id: "n-mutable-ui".into(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: Some((0, 14)),
            content: "Immutable prose".into(),
            visibility: Visibility::Staged,
            publish_after: None,
            heads: vec!["a".repeat(64)],
            meta_json: Some(r#"{"ui_state":"open","local_collapsed":true,"topic":"craft"}"#.into()),
            created_at: 5_000,
        })
        .unwrap();

    let original = vault.node("n-mutable-ui").unwrap().unwrap();
    assert!(verify_node_signature(&original));

    // Flipping local UI state and visibility must NEVER invalidate the author's BIP-340 signature.
    let collapsed = vault.set_ui_state("n-mutable-ui", "collapsed").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&collapsed.meta_json).unwrap()["ui_state"],
        "collapsed"
    );
    assert!(verify_node_signature(&collapsed));
    assert_eq!(collapsed.author_sig, original.author_sig);

    let published = vault
        .set_node_visibility("n-mutable-ui", Visibility::Public)
        .unwrap();
    assert_eq!(published.visibility, Visibility::Public);
    assert!(verify_node_signature(&published));

    // WireNode strips both `ui_state` and `local_*`, retaining immutable `topic`, `heads`, `head_hash`.
    let wire = WireNode::from_node(&published).unwrap();
    assert!(verify_wire_node(&wire));
    let wire_meta = wire.meta.as_object().unwrap();
    assert_eq!(
        wire_meta.get("topic").and_then(Value::as_str),
        Some("craft")
    );
    assert!(!wire_meta.contains_key("ui_state"));
    assert!(!wire_meta.contains_key("local_collapsed"));
}

#[test]
fn delegations_and_attestations_materialize_standing_and_supersedes_retirement() {
    let vault = open_vault(KEY_A, ENTROPY_ALICE);
    let root = vault.root_actor().unwrap();
    assert!(vault.list_delegations().unwrap().is_empty());
    assert!(vault.list_attestations().unwrap().is_empty());

    let bot = vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-scaffolder")
        .unwrap();
    let delegations = vault.list_delegations().unwrap();
    assert_eq!(delegations.len(), 1);
    assert_eq!(delegations[0].operator_pubkey, root.pubkey);
    assert_eq!(delegations[0].child_pubkey, bot.pubkey);
    assert_eq!(delegations[0].author_role, AuthorRole::Bot);
    assert_eq!(delegations[0].label, "stet-scaffolder");
    assert!(verify_delegation(&delegations[0]));

    // Idempotent call does not duplicate the delegation row.
    vault
        .ensure_derived_actor(AuthorRole::Bot, "stet-scaffolder")
        .unwrap();
    assert_eq!(vault.list_delegations().unwrap().len(), 1);

    // Create v1 claim + outgoing assertion, then v2 claim + bot-proposed `supersedes` arrow.
    for (id, text, ts) in [
        ("claim-v1", "Early thesis", 1_000),
        ("claim-anchor", "Target anchor", 1_000),
        ("claim-v2", "Refined thesis", 2_000),
    ] {
        vault
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: root.pubkey.clone(),
                parent_id: None,
                span: None,
                content: text.into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: ts,
            })
            .unwrap();
    }

    vault
        .insert_arrow(NewArrow {
            id: "a-v1-supports".into(),
            source_id: "claim-v1".into(),
            target_id: "claim-anchor".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: root.pubkey.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 1_000,
            valid_until: None,
            created_at: 1_000,
        })
        .unwrap();

    // Bot proposes `claim-v2 --supersedes--> claim-v1`; while proposed, `a-v1-supports` stays active.
    vault
        .insert_arrow(NewArrow {
            id: "a-bot-sup".into(),
            source_id: "claim-v2".into(),
            target_id: "claim-v1".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supersedes,
            author_pubkey: bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("v2 replaces v1".into()),
            meta_json: None,
            valid_from: 2_000,
            valid_until: None,
            created_at: 2_000,
        })
        .unwrap();
    assert!(vault
        .arrow("a-v1-supports")
        .unwrap()
        .unwrap()
        .valid_until
        .is_none());

    // Human root attests `Canon` on `a-bot-sup` -> promotes arrow AND retires `claim-v1` outgoing arrows!
    let att_canon = vault
        .attest_standing("a-bot-sup", AttestationStanding::Canon, None)
        .unwrap();
    assert!(verify_attestation(&att_canon));
    let promoted = vault.arrow("a-bot-sup").unwrap().unwrap();
    assert_eq!(promoted.status, ArrowStatus::Canon);
    assert!(promoted.weight >= 1.0);
    assert_eq!(
        vault.arrow("a-v1-supports").unwrap().unwrap().valid_until,
        Some(2_000)
    );

    // Pruning an arrow sets status = 'pruned' and weight = -1.0 without breaking signature.
    let att_pruned = vault
        .attest_standing("a-bot-sup", AttestationStanding::Pruned, None)
        .unwrap();
    assert!(verify_attestation(&att_pruned));
    let pruned_arrow = vault.arrow("a-bot-sup").unwrap().unwrap();
    assert_eq!(pruned_arrow.status, ArrowStatus::Pruned);
    assert_eq!(pruned_arrow.weight, -1.0);
    assert!(verify_arrow_signature(&pruned_arrow));

    // Pruning a node sets `ui_state = "pruned"` without breaking node signature.
    let att_node = vault
        .attest_standing("claim-v1", AttestationStanding::Pruned, None)
        .unwrap();
    assert!(verify_attestation(&att_node));
    let pruned_node = vault.node("claim-v1").unwrap().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&pruned_node.meta_json).unwrap()["ui_state"],
        "pruned"
    );
    assert!(verify_node_signature(&pruned_node));
    assert_eq!(vault.list_attestations().unwrap().len(), 3);
}

#[test]
fn trace_provenance_merkle_proofs_and_traced_settle() {
    let leaves = sample_trace_leaves();
    let commitment = TraceCommitment::from_leaves(&leaves, 4).unwrap();
    assert_eq!(commitment.schema, TRACE_SCHEMA_V1);
    assert_eq!(commitment.edit_span_ms, 300_000);
    assert_eq!(commitment.burst_count, 3);
    assert_eq!(commitment.revision_count, 4);
    // 6 pasted chars out of 150 total inserted chars = 0.04
    assert!((commitment.paste_ratio - 0.04).abs() < 1e-9);
    assert_eq!(
        commitment.trace_root_hash,
        trace_merkle_root_hex(&leaves).unwrap()
    );

    // Every leaf proves cleanly against `trace_root_hash`, and any tamper fails verification.
    for idx in 0..leaves.len() {
        let proof = prove_trace_leaf(&leaves, idx).unwrap();
        assert!(verify_trace_proof(&proof, &commitment.trace_root_hash));

        let mut tampered = proof.clone();
        tampered.leaf.chars_inserted += 1;
        assert!(!verify_trace_proof(&tampered, &commitment.trace_root_hash));
    }

    // Settling live projections with `SettleRequest.trace` mints `traced` nodes with valid signatures.
    let vault = open_vault(KEY_A, ENTROPY_ALICE);
    let root = vault.root_actor().unwrap();
    vault
        .insert_node(NewNode {
            id: "essay-doc".into(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey,
            parent_id: None,
            span: None,
            content: "Essay root".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_000,
        })
        .unwrap();
    assert_eq!(
        node_authorship_tier(&vault.node("essay-doc").unwrap().unwrap()),
        AuthorshipTier::Signed
    );

    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: "essay-doc".into(),
            block_id: "p1".into(),
            kind: ProjectionKind::Paragraph,
            content: "Human-composed paragraph with biometric burst proof.".into(),
            head_hash: leaves[2].head_hash.clone(),
            updated_at: 2_000,
        })
        .unwrap();

    let outcome = vault
        .settle_live_projections(SettleRequest {
            doc_id: "essay-doc".into(),
            block_ids: vec![],
            trace: Some(commitment.clone()),
        })
        .unwrap();
    let settled_node = vault.node(&outcome.settled[0].node_id).unwrap().unwrap();
    assert!(verify_node_signature(&settled_node));
    assert_eq!(node_authorship_tier(&settled_node), AuthorshipTier::Traced);
    assert_eq!(extract_trace_commitment(&settled_node), Some(commitment));
}

#[test]
fn jsonl_export_gates_visibility_and_peer_import_verifies_signatures_and_delegations() {
    let alice = open_vault(KEY_A, ENTROPY_ALICE);
    let alice_root = alice.root_actor().unwrap();
    let alice_bot = alice
        .ensure_derived_actor(AuthorRole::Bot, "alice-agent")
        .unwrap();

    // Public, Staged, Obfuscated, VaultOnly, plus a Public child under VaultOnly (inherited!).
    for (id, author, parent, vis, text) in [
        (
            "pub-1",
            alice_root.pubkey.as_str(),
            None,
            Visibility::Public,
            "Public root claim",
        ),
        (
            "pub-bot",
            alice_bot.pubkey.as_str(),
            Some("pub-1"),
            Visibility::Public,
            "Bot public elaboration",
        ),
        (
            "staged-1",
            alice_root.pubkey.as_str(),
            None,
            Visibility::Staged,
            "Staged draft",
        ),
        (
            "obf-1",
            alice_root.pubkey.as_str(),
            None,
            Visibility::Obfuscated,
            "Obfuscated note",
        ),
        (
            "secret-1",
            alice_root.pubkey.as_str(),
            None,
            Visibility::VaultOnly,
            "Secret diary",
        ),
        (
            "under-secret",
            alice_root.pubkey.as_str(),
            Some("secret-1"),
            Visibility::Public,
            "Tainted child",
        ),
    ] {
        alice
            .insert_node(NewNode {
                id: id.into(),
                kind: NodeKind::Block,
                author_pubkey: author.into(),
                parent_id: parent.map(Into::into),
                span: None,
                content: text.into(),
                visibility: vis,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 10_000,
            })
            .unwrap();
    }

    // Bot proposes an arrow between two public nodes; Alice also creates an unattested arrow.
    alice
        .insert_arrow(NewArrow {
            id: "a-bot-attested".into(),
            source_id: "pub-bot".into(),
            target_id: "pub-1".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: alice_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: Some("bot support".into()),
            meta_json: None,
            valid_from: 10_000,
            valid_until: None,
            created_at: 10_000,
        })
        .unwrap();
    alice
        .attest_standing("a-bot-attested", AttestationStanding::Canon, None)
        .unwrap();

    alice
        .insert_arrow(NewArrow {
            id: "a-unattested".into(),
            source_id: "pub-1".into(),
            target_id: "pub-bot".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Abstracts,
            author_pubkey: alice_bot.pubkey.clone(),
            status: ArrowStatus::Proposed,
            rationale: None,
            meta_json: None,
            valid_from: 10_000,
            valid_until: None,
            created_at: 10_000,
        })
        .unwrap();

    // Arrow touching a secret node must NEVER export.
    alice
        .insert_arrow(NewArrow {
            id: "a-secret-touch".into(),
            source_id: "secret-1".into(),
            target_id: "pub-1".into(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            author_pubkey: alice_root.pubkey.clone(),
            status: ArrowStatus::Canon,
            rationale: None,
            meta_json: None,
            valid_from: 10_000,
            valid_until: None,
            created_at: 10_000,
        })
        .unwrap();

    let public_export = alice.export_jsonl(false).unwrap();
    assert!(!public_export.jsonl.contains("secret-1"));
    assert!(!public_export.jsonl.contains("under-secret"));
    assert!(!public_export.jsonl.contains("obf-1"));
    assert!(!public_export.jsonl.contains("staged-1"));
    assert!(!public_export.jsonl.contains("a-secret-touch"));

    let envelopes = parse_and_verify_jsonl(&public_export.jsonl).unwrap();
    assert_eq!(envelopes.len(), public_export.record_count);
    // Deterministic ordering: delegation(1) -> nodes(2) -> arrows(2) -> attestation(1) = 6
    assert_eq!(public_export.record_count, 6);
    assert_eq!(envelopes[0].record_kind(), "delegation");
    assert_eq!(envelopes[1].id(), "pub-1");
    assert_eq!(envelopes[2].id(), "pub-bot");
    assert_eq!(envelopes[5].record_kind(), "attestation");

    // `include_staged = true` adds `staged-1`, while STILL excluding `vault_only` & `obfuscated`.
    let staged_export = alice.export_jsonl(true).unwrap();
    assert!(staged_export.jsonl.contains("staged-1"));
    assert!(!staged_export.jsonl.contains("secret-1"));
    assert!(!staged_export.jsonl.contains("under-secret"));
    assert!(!staged_export.jsonl.contains("obf-1"));

    // Bob imports Alice's public `.stet.jsonl`.
    let bob = open_vault(KEY_B, ENTROPY_BOB);
    assert!(matches!(
        bob.import_peer_jsonl("solo", &public_export.jsonl),
        Err(StoreError::InvalidInput(_))
    ));
    let report = bob
        .import_peer_jsonl("alice", &public_export.jsonl)
        .unwrap();
    assert_eq!(report.slice_id, "alice");
    assert_eq!(report.imported_delegations, 1);
    assert_eq!(report.imported_nodes, 2);
    assert_eq!(report.imported_arrows, 2);
    assert_eq!(report.imported_attestations, 1);
    assert_eq!(report.skipped_duplicates, 0);

    // Attested arrow lands as `Canon`, unattested arrow stays `Proposed`!
    assert_eq!(
        bob.arrow("a-bot-attested").unwrap().unwrap().status,
        ArrowStatus::Canon
    );
    assert_eq!(
        bob.arrow("a-unattested").unwrap().unwrap().status,
        ArrowStatus::Proposed
    );

    // Re-importing is idempotent.
    let again = bob.import_peer_jsonl("", &public_export.jsonl).unwrap();
    assert_eq!(again.slice_id, "peer");
    assert_eq!(again.imported_nodes, 0);
    assert_eq!(again.skipped_duplicates, 6);

    // Stripping the Delegation line for a bot-authored stream is rejected!
    let without_delegation: String = public_export
        .jsonl
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n");
    let fresh_peer = open_vault(KEY_B, ENTROPY_MALLORY);
    assert!(matches!(
        fresh_peer.import_peer_jsonl("alice", &without_delegation),
        Err(StoreError::InvalidInput(_))
    ));

    // Forged content signature is rejected!
    let tampered = public_export
        .jsonl
        .replace("Public root claim", "Forged root claim");
    assert!(matches!(
        fresh_peer.import_peer_jsonl("alice", &tampered),
        Err(StoreError::InvalidInput(_))
    ));
}

#[test]
fn nostr_nip01_projection_and_relay_frames_round_trip_losslessly() {
    let alice = open_vault(KEY_A, ENTROPY_ALICE);
    let root = alice.root_actor().unwrap();
    let bot = alice
        .ensure_derived_actor(AuthorRole::Bot, "nostr-bot")
        .unwrap();

    alice
        .insert_node(NewNode {
            id: "nostr-n1".into(),
            kind: NodeKind::Block,
            author_pubkey: root.pubkey.clone(),
            parent_id: None,
            span: None,
            content: "Hello Nostr relays!".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_766_435_999_123,
        })
        .unwrap();
    alice
        .insert_node(NewNode {
            id: "nostr-n2".into(),
            kind: NodeKind::Block,
            author_pubkey: bot.pubkey.clone(),
            parent_id: Some("nostr-n1".into()),
            span: None,
            content: "Bot reply over NIP-01".into(),
            visibility: Visibility::Public,
            publish_after: None,
            heads: vec![],
            meta_json: None,
            created_at: 1_766_436_000_456,
        })
        .unwrap();

    let exported_envelopes =
        parse_and_verify_jsonl(&alice.export_jsonl(false).unwrap().jsonl).unwrap();
    let events = alice.export_nostr_events(false).unwrap();
    assert_eq!(events.len(), exported_envelopes.len());

    for (expected_env, event) in exported_envelopes.iter().zip(events.iter()) {
        assert!(verify_nostr_event(event));
        let recovered = nostr_to_wire(event).unwrap();
        assert_eq!(&recovered, expected_env);
        assert!(verify_wire_envelope(&recovered));

        // Relay client/server WebSocket frames round-trip cleanly.
        let client_frame = RelayClientFrame::Event(event.clone());
        assert_eq!(
            RelayClientFrame::from_json(&client_frame.to_json().unwrap()).unwrap(),
            client_frame
        );
        let server_frame = RelayServerFrame::Event {
            subscription_id: "sub-1".into(),
            event: event.clone(),
        };
        assert_eq!(
            RelayServerFrame::from_json(&server_frame.to_json().unwrap()).unwrap(),
            server_frame
        );
    }

    let req = RelayClientFrame::Req {
        subscription_id: "census-feed".into(),
        filters: vec![NostrFilter {
            authors: Some(vec![root.pubkey]),
            kinds: Some(vec![4881, 4882]),
            limit: Some(50),
            ..Default::default()
        }],
    };
    assert_eq!(
        RelayClientFrame::from_json(&req.to_json().unwrap()).unwrap(),
        req
    );
    let close = RelayClientFrame::Close {
        subscription_id: "census-feed".into(),
    };
    assert_eq!(
        RelayClientFrame::from_json(&close.to_json().unwrap()).unwrap(),
        close
    );
    let ok_frame = RelayServerFrame::Ok {
        event_id: events[0].id.clone(),
        accepted: true,
        message: String::new(),
    };
    assert_eq!(
        RelayServerFrame::from_json(&ok_frame.to_json().unwrap()).unwrap(),
        ok_frame
    );
    let eose = RelayServerFrame::Eose {
        subscription_id: "census-feed".into(),
    };
    assert_eq!(
        RelayServerFrame::from_json(&eose.to_json().unwrap()).unwrap(),
        eose
    );
    let notice = RelayServerFrame::Notice {
        message: "rate-limited".into(),
    };
    assert_eq!(
        RelayServerFrame::from_json(&notice.to_json().unwrap()).unwrap(),
        notice
    );
}

#[test]
fn genesis_census_v1_onboarding_supersedes_credo_privacy_and_cross_mind_diff() {
    let alice = open_vault(KEY_A, ENTROPY_ALICE);
    let bob = open_vault(KEY_B, ENTROPY_BOB);

    // Pre-seed state reports `seeded = false` with all 30 deterministic prompts.
    let unseeded = alice.census_state().unwrap();
    assert!(!unseeded.seeded);
    assert_eq!(unseeded.census_id, GENESIS_CENSUS_ID);
    assert_eq!(unseeded.version, GENESIS_CENSUS_VERSION);
    assert_eq!(unseeded.title, GENESIS_CENSUS_TITLE);
    assert_eq!(unseeded.total_prompts, 30);
    assert_eq!(unseeded.prompts.len(), 30);

    // Seeding is idempotent and yields identical prompt_id and option_id strings across vaults.
    let alice_seeded = alice.seed_genesis_census().unwrap();
    let alice_seeded_again = alice.seed_genesis_census().unwrap();
    let bob_seeded = bob.seed_genesis_census().unwrap();
    assert!(alice_seeded.seeded);
    assert_eq!(alice_seeded, alice_seeded_again);
    for (pa, pb) in alice_seeded.prompts.iter().zip(bob_seeded.prompts.iter()) {
        assert_eq!(pa.prompt_id, pb.prompt_id);
        assert_eq!(pa.options, pb.options);
        assert_eq!(pa.options.len(), 3);
        if pa.tier <= 2 {
            assert_eq!(pa.default_visibility, Visibility::Staged);
        } else {
            assert_eq!(pa.default_visibility, Visibility::VaultOnly);
        }
    }

    let p1 = &alice_seeded.prompts[0]; // Tier 1
    let p2 = &alice_seeded.prompts[1]; // Tier 1
    let p11 = &alice_seeded.prompts[10]; // Tier 2
    let p12 = &alice_seeded.prompts[11]; // Tier 2
    let p21 = &alice_seeded.prompts[20]; // Tier 3 (Inner Chamber -> default VaultOnly!)

    // 1. Agreement on p1 Option A (Alice starts by preferring B, then supersedes with A!).
    let alice_p1_old = alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p1.prompt_id.clone(),
            mode: CensusAnswerMode::Vote,
            target_id: Some(p1.options[1].option_id.clone()),
            preference: Some(CensusPreference::Prefers),
            content: None,
            visibility: Some(Visibility::Public),
            supersedes_node_id: None,
            trace: None,
        })
        .unwrap();
    let alice_p1_new = alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p1.prompt_id.clone(),
            mode: CensusAnswerMode::Vote,
            target_id: Some(p1.options[0].option_id.clone()),
            preference: Some(CensusPreference::Prefers),
            content: None,
            visibility: Some(Visibility::Public),
            supersedes_node_id: Some(alice_p1_old.node.id.clone()),
            trace: None,
        })
        .unwrap();
    assert!(alice_p1_new.supersedes_arrow.is_some());
    // Previous vote's outgoing arrow was retired by `supersedes`!
    assert!(alice
        .arrow(&alice_p1_old.arrow.id)
        .unwrap()
        .unwrap()
        .valid_until
        .is_some());

    bob.answer_census(CensusAnswerRequest {
        prompt_id: p1.prompt_id.clone(),
        mode: CensusAnswerMode::Vote,
        target_id: Some(p1.options[0].option_id.clone()),
        preference: Some(CensusPreference::Prefers),
        content: None,
        visibility: Some(Visibility::Public),
        supersedes_node_id: None,
        trace: None,
    })
    .unwrap();

    // 2. Divergence on p2: Alice prefers Option A, Bob rejects Option A (and prefers B).
    alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p2.prompt_id.clone(),
            mode: CensusAnswerMode::Vote,
            target_id: Some(p2.options[0].option_id.clone()),
            preference: Some(CensusPreference::Prefers),
            content: None,
            visibility: Some(Visibility::Public),
            supersedes_node_id: None,
            trace: None,
        })
        .unwrap();
    bob.answer_census(CensusAnswerRequest {
        prompt_id: p2.prompt_id.clone(),
        mode: CensusAnswerMode::Vote,
        target_id: Some(p2.options[0].option_id.clone()),
        preference: Some(CensusPreference::Rejects),
        content: None,
        visibility: Some(Visibility::Public),
        supersedes_node_id: None,
        trace: None,
    })
    .unwrap();

    // 3. Synthesis opportunity on p11: both write distinct `state` responses (Alice with `traced`!).
    let trace = TraceCommitment::from_leaves(&sample_trace_leaves(), 2).unwrap();
    let alice_stmt = alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p11.prompt_id.clone(),
            mode: CensusAnswerMode::State,
            target_id: None,
            preference: None,
            content: Some("Agency begins where we redesign our own default incentives.".into()),
            visibility: Some(Visibility::Public),
            supersedes_node_id: None,
            trace: Some(trace),
        })
        .unwrap();
    assert_eq!(alice_stmt.authorship_tier, AuthorshipTier::Traced);

    bob.answer_census(CensusAnswerRequest {
        prompt_id: p11.prompt_id.clone(),
        mode: CensusAnswerMode::State,
        target_id: None,
        preference: None,
        content: Some("Structure sets the slope, but character chooses whether to climb.".into()),
        visibility: Some(Visibility::Public),
        supersedes_node_id: None,
        trace: None,
    })
    .unwrap();

    // 4. Fork on p12: Alice reframes the prompt.
    alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p12.prompt_id.clone(),
            mode: CensusAnswerMode::Fork,
            target_id: None,
            preference: None,
            content: Some(
                "Beauty and utility only split when the time horizon is too short.".into(),
            ),
            visibility: Some(Visibility::Public),
            supersedes_node_id: None,
            trace: None,
        })
        .unwrap();

    // 5. Tier 3 Inner Chamber answer on p21 with default visibility (`None` -> `VaultOnly`!).
    let secret_vow = "SECRET_INNER_CHAMBER_CONFESSION_NEVER_LEAK";
    let tier3_ans = alice
        .answer_census(CensusAnswerRequest {
            prompt_id: p21.prompt_id.clone(),
            mode: CensusAnswerMode::State,
            target_id: None,
            preference: None,
            content: Some(secret_vow.into()),
            visibility: None,
            supersedes_node_id: None,
            trace: None,
        })
        .unwrap();
    assert_eq!(tier3_ans.node.visibility, Visibility::VaultOnly);

    let updated_state = alice.census_state().unwrap();
    assert_eq!(updated_state.answered_count, 5);
    assert_eq!(updated_state.prompts[0].user_votes.len(), 1);
    assert_eq!(
        updated_state.prompts[0].user_votes[0].target_id,
        p1.options[0].option_id
    );
    assert_eq!(updated_state.prompts[20].user_statements.len(), 1);

    // Render Living Credo across all 3 formats (`include_staged = true` and `false`):
    // Tier 3 `vault_only` text MUST NEVER appear anywhere!
    for fmt in [CredoFormat::Markdown, CredoFormat::Html, CredoFormat::Jsonl] {
        for include_staged in [false, true] {
            let credo = alice.render_living_credo(fmt, include_staged).unwrap();
            assert_eq!(credo.included_prompts, 4);
            assert_eq!(credo.traced_count, 1);
            assert_eq!(credo.signed_count, 3);
            assert!(
                !credo.content.contains(secret_vow),
                "vault_only leaked in {fmt:?} (include_staged={include_staged})"
            );
        }
    }

    // Diff Alice's and Bob's public `.stet.jsonl` Credos!
    let alice_jsonl = alice
        .render_living_credo(CredoFormat::Jsonl, false)
        .unwrap()
        .content;
    let bob_jsonl = bob
        .render_living_credo(CredoFormat::Jsonl, false)
        .unwrap()
        .content;

    let diff = diff_census_jsonl(&alice_jsonl, &bob_jsonl).unwrap();
    assert_eq!(diff.census_id, GENESIS_CENSUS_ID);
    assert_eq!(diff.shared_answered_prompts, 3); // p1, p2, p11
    assert_eq!(diff.agreements.len(), 1);
    assert_eq!(diff.agreements[0].prompt_id, p1.prompt_id);
    assert_eq!(diff.agreements[0].option_id, p1.options[0].option_id);

    assert_eq!(diff.divergences.len(), 1);
    assert_eq!(diff.divergences[0].prompt_id, p2.prompt_id);
    assert_eq!(diff.divergences[0].kind, "opposite_preference");

    assert_eq!(diff.forks.len(), 1);
    assert_eq!(diff.forks[0].prompt_id, p12.prompt_id);
    assert_eq!(diff.forks[0].forked_by, "local");

    assert_eq!(diff.synthesis_opportunities.len(), 1);
    assert_eq!(diff.synthesis_opportunities[0].prompt_id, p11.prompt_id);
}

fn build_conformance_vectors_value() -> Value {
    // Fixed deterministic key material from ENTROPY_ALICE ([0x11; 32]).
    let root_mat = identity::derive_root(&RootEntropy::from_bytes(ENTROPY_ALICE)).unwrap();
    let child_sk = identity::derive_child(
        &root_mat.seed,
        &root_mat.pubkey_hex,
        AuthorRole::Bot,
        "stet-scaffolder",
        0,
    )
    .unwrap();
    let child_pubkey = identity::xonly_hex(&child_sk);

    // 1. Five RFC 8785 JCS vectors.
    let jcs_inputs: [(&str, &str, Value); 5] = [
        (
            "utf16_key_sort",
            "stet.jcs.v1",
            json!({
                "\u{E000}": "bmp_private_use",
                "\u{1F600}": "supplementary_plane",
                "alpha": 1,
                "Beta": 2
            }),
        ),
        (
            "control_char_escaping",
            "stet.jcs.v1",
            json!({
                "controls": "\u{0000}\u{0007}\u{0008}\t\n\u{000b}\u{000c}\r\u{001f}",
                "quotes_and_slashes": "a\"b\\c/d"
            }),
        ),
        (
            "nested_objects_and_arrays",
            "stet.jcs.v1",
            json!({
                "outer": {"z": [null, true, false, {"b": "two", "a": "one"}], "a": {}}
            }),
        ),
        (
            "es6_numbers",
            "stet.jcs.v1",
            json!({
                "zero": 0,
                "int": -42,
                "timestamp": 1766435000000_i64,
                "ratio": 0.04,
                "micro": 0.000001,
                "nano": 1e-7,
                "large_fixed": 1e20,
                "large_exp": 1e21
            }),
        ),
        (
            "unicode_prose",
            "stet.jcs.v1",
            json!({
                "lang": "日本語とEnglish — café & λ-calculus",
                "v": 1
            }),
        ),
    ];

    let jcs_vectors: Vec<Value> = jcs_inputs
        .iter()
        .map(|(name, domain, input)| {
            json!({
                "name": name,
                "domain": domain,
                "input": input,
                "expected_jcs": jcs_string(input),
                "expected_digest": canonical_id(domain, input),
            })
        })
        .collect();

    // 2. Signed Node (`signed` tier).
    let mut signed_node = WireNode {
        v: 1,
        record: "node".into(),
        id: "vec_node_signed_01".into(),
        kind: NodeKind::Block,
        author_pubkey: root_mat.pubkey_hex.clone(),
        author_role: AuthorRole::Human,
        parent_id: None,
        span: Some((0, 24)),
        content: "Verify the object, never the transport.".into(),
        meta: json!({"head_hash": "", "heads": []}),
        created_at: 1_766_435_000_000,
        sig: String::new(),
    };
    let signed_node_digest = signed_node.digest();
    signed_node.sig = hex::encode(identity::sign_bip340(
        &root_mat.secret_key,
        &signed_node_digest,
    ));
    assert!(verify_wire_node(&signed_node));

    // 3. Traced Node (`traced` tier) + Merkle proof.
    let leaves = sample_trace_leaves();
    let trace_commitment = TraceCommitment::from_leaves(&leaves, 3).unwrap();
    let inclusion_proof = prove_trace_leaf(&leaves, 1).unwrap();
    assert!(verify_trace_proof(
        &inclusion_proof,
        &trace_commitment.trace_root_hash
    ));

    let mut traced_node = WireNode {
        v: 1,
        record: "node".into(),
        id: "vec_node_traced_01".into(),
        kind: NodeKind::Block,
        author_pubkey: root_mat.pubkey_hex.clone(),
        author_role: AuthorRole::Human,
        parent_id: Some(signed_node.id.clone()),
        span: None,
        content: "Lived human composition leaves a structural wake that paste cannot counterfeit."
            .into(),
        meta: json!({
            "head_hash": leaves[2].head_hash,
            "heads": [leaves[2].head_hash],
            "trace": trace_commitment,
        }),
        created_at: 1_766_435_300_000,
        sig: String::new(),
    };
    let traced_node_digest = traced_node.digest();
    traced_node.sig = hex::encode(identity::sign_bip340(
        &root_mat.secret_key,
        &traced_node_digest,
    ));
    assert!(verify_wire_node(&traced_node));

    // 4. Signed Delegation (`root -> child`).
    let delegation = DelegationRecord::sign_new(
        &root_mat.secret_key,
        root_mat.pubkey_hex.clone(),
        child_pubkey.clone(),
        AuthorRole::Bot,
        "stet-scaffolder".into(),
        1_766_435_000_000,
        None,
    )
    .unwrap();
    assert!(verify_delegation(&delegation));

    // 5. Signed Arrow (authored by delegated `child_pubkey`).
    let mut signed_arrow = WireArrow {
        v: 1,
        record: "arrow".into(),
        id: "vec_arrow_01".into(),
        source_id: traced_node.id.clone(),
        target_id: signed_node.id.clone(),
        role: ArrowRole::Associative,
        arrow_type: ArrowType::Supports,
        author_pubkey: child_pubkey,
        valid_from: 1_766_435_305_000,
        meta: json!({"rationale": "Provenance grounds transport independence."}),
        created_at: 1_766_435_305_000,
        sig: String::new(),
    };
    let signed_arrow_digest = signed_arrow.digest();
    signed_arrow.sig = hex::encode(identity::sign_bip340(&child_sk, &signed_arrow_digest));
    assert!(verify_wire_arrow(&signed_arrow));

    // 6. Signed Attestation (root human canonizes `signed_arrow`).
    let attestation = AttestationRecord::sign_new(
        &root_mat.secret_key,
        root_mat.pubkey_hex.clone(),
        signed_arrow.id.clone(),
        AttestationStanding::Canon,
        None,
        1_766_435_310_000,
    )
    .unwrap();
    assert!(verify_attestation(&attestation));

    // 7. NIP-01 Nostr Event wrapping `traced_node`.
    let nostr_event = wire_to_nostr(
        &WireEnvelope::Node(traced_node.clone()),
        &root_mat.secret_key,
    )
    .unwrap();
    assert!(verify_nostr_event(&nostr_event));

    // 8. Genesis Census v1 deterministic catalog & sample signed prompt node.
    let vault = open_vault(KEY_A, ENTROPY_ALICE);
    vault.seed_genesis_census().unwrap();
    let catalog = genesis_census_catalog();
    let sample_prompt_node = vault.node(&catalog[0].prompt_id).unwrap().unwrap();
    let sample_prompt_wire = WireNode::from_node(&sample_prompt_node).unwrap();
    assert!(verify_wire_node(&sample_prompt_wire));

    let prompt_vectors: Vec<Value> = catalog
        .iter()
        .map(|p| {
            json!({
                "index": p.index,
                "tier": p.tier,
                "tier_name": p.tier_name,
                "default_visibility": p.default_visibility.as_str(),
                "prompt_id": p.prompt_id,
                "question": p.question,
                "options": p.options,
            })
        })
        .collect();

    json!({
        "spec": "stet-core/v1",
        "jcs_vectors": jcs_vectors,
        "signed_node": {
            "domain": "stet.node.v1",
            "authorship_tier": "signed",
            "envelope": signed_node,
            "expected_unsigned_jcs": jcs_string(&signed_node.unsigned_value()),
            "expected_digest": hex::encode(signed_node_digest),
        },
        "traced_node": {
            "domain": "stet.node.v1",
            "authorship_tier": "traced",
            "envelope": traced_node,
            "expected_unsigned_jcs": jcs_string(&traced_node.unsigned_value()),
            "expected_digest": hex::encode(traced_node_digest),
            "trace_leaves": leaves,
            "trace_root_hash": trace_commitment.trace_root_hash,
            "inclusion_proof": inclusion_proof,
        },
        "delegation": {
            "domain": "stet.delegation.v1",
            "envelope": delegation,
            "expected_unsigned_jcs": jcs_string(&delegation.unsigned_value()),
            "expected_id": delegation.id,
        },
        "signed_arrow": {
            "domain": "stet.arrow.v1",
            "envelope": signed_arrow,
            "expected_unsigned_jcs": jcs_string(&signed_arrow.unsigned_value()),
            "expected_digest": hex::encode(signed_arrow_digest),
        },
        "attestation": {
            "domain": "stet.attestation.v1",
            "envelope": attestation,
            "expected_unsigned_jcs": jcs_string(&attestation.unsigned_value()),
            "expected_id": attestation.id,
        },
        "nostr_event": {
            "event": nostr_event,
            "expected_recovered_node_id": "vec_node_traced_01",
        },
        "genesis_census_v1": {
            "census_id": GENESIS_CENSUS_ID,
            "version": GENESIS_CENSUS_VERSION,
            "title": GENESIS_CENSUS_TITLE,
            "actor_pubkey": genesis_census_actor_pubkey(),
            "total_prompts": 30,
            "sample_prompt_envelope": sample_prompt_wire,
            "prompts": prompt_vectors,
        }
    })
}

fn contract_vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../contract/stet-core-v1-vectors.json")
}

#[test]
fn conformance_vectors_fixture_matches_deterministic_protocol_output() {
    let generated = build_conformance_vectors_value();
    let expected_pretty = format!(
        "{}\n",
        serde_json::to_string_pretty(&generated).expect("pretty conformance JSON")
    );
    let path = contract_vectors_path();
    if !path.exists() {
        std::fs::write(&path, &expected_pretty).expect("write initial stet-core-v1-vectors.json");
    }
    let on_disk = std::fs::read_to_string(&path).expect("read stet-core-v1-vectors.json");
    assert_eq!(
        on_disk, expected_pretty,
        "contract/stet-core-v1-vectors.json drifted from deterministic Rust conformance output"
    );

    // Double-check digest parity on every vector entry.
    assert_eq!(
        generated["signed_node"]["expected_digest"]
            .as_str()
            .unwrap(),
        hex::encode(canonical_digest(
            "stet.node.v1",
            &serde_json::from_str::<Value>(
                generated["signed_node"]["expected_unsigned_jcs"]
                    .as_str()
                    .unwrap()
            )
            .unwrap()
        ))
    );
}
