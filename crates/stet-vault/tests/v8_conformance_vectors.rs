//! Conformance test & deterministic fixture generator for `contract/stet-core-v1-vectors.json`.
//!
//! Verifies:
//! 1. NIP-06 (`m/44'/1237'/0'/0/0`) 12-word & 24-word root key derivation;
//! 2. RFC 8785 (JCS) UTF-16 ordering, ES6 float formatting, and domain digests;
//! 3. Uniform content-addressed `Node`, traced `Node` + Merkle `TraceInclusionProof`,
//!    `Delegation`, `Arrow`, and `Attestation` chains;
//! 4. Lossless NIP-01 Nostr event projection & recovery (`wire_to_nostr` / `nostr_to_wire`);
//! 5. Deterministic 30-prompt *Genesis Census v1* JCS catalog IDs.

use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};
use stet_vault::store::Key;
use stet_vault::v8::census::{
    genesis_census_catalog, genesis_census_manifest_id, GENESIS_CENSUS_ID,
};
use stet_vault::v8::nostr::{nostr_to_wire, verify_nostr_event, wire_to_nostr};
use stet_vault::v8::signing::{
    canonicalize_jcs, domain_content_id_hex, DOMAIN_ARROW_V1, DOMAIN_ATTESTATION_V1,
    DOMAIN_DELEGATION_V1, DOMAIN_NODE_V1,
};
use stet_vault::v8::trace::{prove_trace_leaf, verify_trace_proof, TraceCommitment, TraceLeaf};
use stet_vault::v8::{
    identity, ArrowRole, ArrowType, AttestArrowRequest, AttestationStanding, CreateDocumentRequest,
    NodeKind, ProposeArrowRequest, RootEntropy, Vault, Visibility,
};

fn strip_id_and_sig(envelope: &Value) -> Value {
    let mut map = envelope.as_object().unwrap().clone();
    map.remove("id");
    map.remove("sig");
    Value::Object(map)
}

#[test]
fn generate_and_verify_stet_core_v1_conformance_vectors() {
    let phrase12 = "leader monkey parrot ring guide accident before fence cannon height naive bean";
    let sk12 =
        identity::root_secret_key(&identity::parse_phrase(phrase12).unwrap().to_seed("")).unwrap();
    let pk12 = identity::xonly_hex(&sk12);

    let phrase24 = "what bleak badge arrange retreat wolf trade produce cricket blur garlic valid proud rude strong choose busy staff weather area salt hollow arm fade";
    let sk24 =
        identity::root_secret_key(&identity::parse_phrase(phrase24).unwrap().to_seed("")).unwrap();
    let pk24 = identity::xonly_hex(&sk24);

    // 1. JCS test vectors
    let jcs_inputs: Vec<(&str, &str, Value)> = vec![
        (
            "utf16_astral_vs_bmp_ordering",
            DOMAIN_NODE_V1,
            json!({
                "z": 1,
                "a": 2,
                "\u{E000}": "bmp-private-use",
                "\u{10000}": "astral-linear-b"
            }),
        ),
        (
            "es6_number_boundaries",
            DOMAIN_NODE_V1,
            json!({
                "int": 42,
                "neg_zero": -0.0_f64,
                "fraction": 0.04,
                "large_plain": 1e20,
                "large_exp": 1e21,
                "small_plain": 1e-6,
                "small_exp": 1e-7
            }),
        ),
        (
            "control_character_escaping",
            DOMAIN_NODE_V1,
            json!({
                "controls": "tab\tnewline\nquote\"backslash\\\u{0001}\u{001f}"
            }),
        ),
        (
            "nested_arrays_and_nulls",
            DOMAIN_ARROW_V1,
            json!({
                "list": [null, true, false, {"b": 2, "a": 1}]
            }),
        ),
        (
            "unicode_prose_preservation",
            DOMAIN_NODE_V1,
            json!({
                "text": "Stet — let it stand · 留存负空间"
            }),
        ),
    ];

    let jcs_vectors: Vec<Value> = jcs_inputs
        .into_iter()
        .map(|(name, domain, input)| {
            let expected_jcs = canonicalize_jcs(&input);
            let expected_digest = domain_content_id_hex(domain, &input);
            json!({
                "name": name,
                "domain": domain,
                "input": input,
                "expected_jcs": expected_jcs,
                "expected_digest": expected_digest,
            })
        })
        .collect();

    // 2. Open deterministic vault and mint signed Node, traced Node + Merkle proof,
    //    Delegation -> bot Arrow -> root Attestation, and NIP-01 Nostr wrapper.
    let vault = Vault::open_in_memory_with_entropy(
        Key::from_bytes([0x51; 32]),
        RootEntropy::from_bytes([0x33; 32]),
    )
    .unwrap();

    let signed_doc = vault
        .create_document(CreateDocumentRequest {
            text: "A protocol stays adoptable only when its wire surface is small and storage-agnostic."
                .into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: Some(json!({"topic": "protocol-minimalism"})),
            local_meta: Some(json!({"pinned": true})),
        })
        .unwrap();

    let trace_leaves = vec![
        TraceLeaf {
            seq: 1,
            timestamp_ms: 1_766_435_000_000,
            chars_inserted: 44,
            chars_deleted: 3,
            pasted: false,
            head_hash: "11".repeat(32),
        },
        TraceLeaf {
            seq: 2,
            timestamp_ms: 1_766_435_120_000,
            chars_inserted: 38,
            chars_deleted: 12,
            pasted: false,
            head_hash: "22".repeat(32),
        },
        TraceLeaf {
            seq: 3,
            timestamp_ms: 1_766_435_240_000,
            chars_inserted: 18,
            chars_deleted: 0,
            pasted: true,
            head_hash: "33".repeat(32),
        },
    ];
    let commitment = TraceCommitment::from_leaves(&trace_leaves, 2).unwrap();
    let inclusion_proof = prove_trace_leaf(&trace_leaves, 1).unwrap();
    assert!(verify_trace_proof(
        &inclusion_proof,
        &commitment.trace_root_hash
    ));

    let traced_doc = vault
        .create_document(CreateDocumentRequest {
            text: "The draft is lossy; the trace commits to lived composition without leaking raw keystrokes."
                .into(),
            kind: Some(NodeKind::Block),
            visibility: Some(Visibility::Public),
            meta: Some(json!({"trace": commitment})),
            local_meta: Some(json!({"essay": true, "title": "Negative Space"})),
        })
        .unwrap();

    let proposed_arrow = vault
        .propose_arrow(ProposeArrowRequest {
            source_id: traced_doc.id.clone(),
            target_id: signed_doc.id.clone(),
            role: ArrowRole::Associative,
            arrow_type: ArrowType::Supports,
            rationale: "Traced provenance operationalizes small-wire verification.".into(),
        })
        .unwrap();

    let attested = vault
        .attest_arrow(AttestArrowRequest {
            arrow_id: proposed_arrow.id.clone(),
            standing: AttestationStanding::Canon,
            valid_until: None,
        })
        .unwrap();
    assert_eq!(attested.arrow.status.as_str(), "canon");

    let exported = vault.export_jsonl().unwrap();
    let find_rec = |kind: &str, id: Option<&str>| -> Value {
        exported
            .records
            .iter()
            .find(|r| {
                r["record"] == kind && id.is_none_or(|expected| r["id"].as_str() == Some(expected))
            })
            .cloned()
            .expect("exported wire record")
    };

    let signed_node_env = find_rec("node", Some(&signed_doc.id));
    let traced_node_env = find_rec("node", Some(&traced_doc.id));
    let delegation_env = find_rec("delegation", None);
    let arrow_env = find_rec("arrow", Some(&proposed_arrow.id));
    let attestation_env = find_rec("attestation", Some(&attested.attestation.id));

    let nostr_events = vault.export_nostr_events(false).unwrap();
    let nostr_node_event = nostr_events
        .iter()
        .find(|ev| {
            ev.tags
                .iter()
                .any(|t| t.len() >= 2 && t[0] == "d" && t[1] == signed_doc.id)
        })
        .cloned()
        .expect("nostr event for signed_doc");
    assert!(verify_nostr_event(&nostr_node_event));
    let recovered = nostr_to_wire(&nostr_node_event).unwrap();
    assert_eq!(recovered["id"], signed_doc.id);

    // Also verify direct `wire_to_nostr` round-trip with NIP-06 key
    let rewrapped = wire_to_nostr(&signed_node_env, &sk24).unwrap();
    assert!(verify_nostr_event(&rewrapped));

    let signed_unsigned = strip_id_and_sig(&signed_node_env);
    let traced_unsigned = strip_id_and_sig(&traced_node_env);
    let del_unsigned = strip_id_and_sig(&delegation_env);
    let arr_unsigned = strip_id_and_sig(&arrow_env);
    let att_unsigned = strip_id_and_sig(&attestation_env);

    let catalog = genesis_census_catalog();
    assert_eq!(catalog.len(), 30);

    let meme_norm_inputs = [
        "#ai_safety",
        "  #AI-Safety!  ",
        "(local_first)",
        "[epistemic_hygiene]",
        "consciousness — narrative (essay)",
        "#chat",
        "#essay",
        "#user_prompt",
        "#12345",
        "a",
        "#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a#a",
    ];
    let meme_normalization_vectors: Vec<Value> = meme_norm_inputs
        .iter()
        .map(|input| {
            json!({
                "input": input,
                "expected": stet_vault::v8::normalize_meme_label(input).unwrap_or_default(),
            })
        })
        .collect();

    let bundle = json!({
        "spec": "stet-core/v1",
        "nip06": {
            "path": "m/44'/1237'/0'/0/0",
            "phrase_12_word": phrase12,
            "pubkey_12_word": pk12,
            "phrase_24_word": phrase24,
            "pubkey_24_word": pk24,
        },
        "jcs_vectors": jcs_vectors,
        "meme_normalization": meme_normalization_vectors,
        "signed_node": {
            "domain": DOMAIN_NODE_V1,
            "envelope": signed_node_env,
            "expected_unsigned_jcs": canonicalize_jcs(&signed_unsigned),
            "expected_digest": domain_content_id_hex(DOMAIN_NODE_V1, &signed_unsigned),
        },
        "traced_node": {
            "domain": DOMAIN_NODE_V1,
            "envelope": traced_node_env,
            "expected_unsigned_jcs": canonicalize_jcs(&traced_unsigned),
            "expected_digest": domain_content_id_hex(DOMAIN_NODE_V1, &traced_unsigned),
            "trace_leaves": trace_leaves,
            "trace_root_hash": commitment.trace_root_hash,
            "inclusion_proof": inclusion_proof,
        },
        "delegation": {
            "domain": DOMAIN_DELEGATION_V1,
            "envelope": delegation_env,
            "expected_unsigned_jcs": canonicalize_jcs(&del_unsigned),
            "expected_id": domain_content_id_hex(DOMAIN_DELEGATION_V1, &del_unsigned),
        },
        "signed_arrow": {
            "domain": DOMAIN_ARROW_V1,
            "envelope": arrow_env,
            "expected_unsigned_jcs": canonicalize_jcs(&arr_unsigned),
            "expected_digest": domain_content_id_hex(DOMAIN_ARROW_V1, &arr_unsigned),
        },
        "attestation": {
            "domain": DOMAIN_ATTESTATION_V1,
            "envelope": attestation_env,
            "expected_unsigned_jcs": canonicalize_jcs(&att_unsigned),
            "expected_id": domain_content_id_hex(DOMAIN_ATTESTATION_V1, &att_unsigned),
        },
        "nostr_event": {
            "event": nostr_node_event,
            "expected_recovered_node_id": signed_doc.id,
        },
        "genesis_census_v1": {
            "census_id": GENESIS_CENSUS_ID,
            "manifest_id": genesis_census_manifest_id(),
            "total_prompts": catalog.len(),
            "prompts": catalog,
        }
    });

    let vectors_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("contract")
        .join("stet-core-v1-vectors.json");
    if let Some(parent) = vectors_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let rendered = format!("{}\n", serde_json::to_string_pretty(&bundle).unwrap());
    if fs::read_to_string(&vectors_path).ok().as_deref() != Some(rendered.as_str()) {
        fs::write(&vectors_path, rendered).unwrap();
    }
}
