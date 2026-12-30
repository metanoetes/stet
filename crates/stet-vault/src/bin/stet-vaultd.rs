//! `stet-vaultd` — the local v8 vault daemon binary.
//!
//! Owns the single SQLCipher connection and exposes a newline-delimited JSON RPC socket to the DSH
//! Host plugin, `Stet.app`, and the thin `stet-mcp` stdio process. Delegates to
//! [`stet_vault::v8::daemon`] so `stet-vaultd` and `stet daemon` share one exact implementation.

use std::env;

use stet_vault::v8::daemon::run_with_cli_args;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    // Standalone `stet-vaultd` fails closed (exit 2) if no key is provided or found on disk,
    // matching Stage 1 host expectations where the host or `stet` CLI manages `vault.key`.
    let code = run_with_cli_args(None, &args, false);
    if code != 0 {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use stet_vault::store::Key;
    use stet_vault::v8::daemon::dispatch_value as dispatch;
    use stet_vault::v8::{RootEntropy, Vault};

    #[test]
    fn rpc_dispatch_covers_full_v8_protocol_and_edition_surface() {
        let vault = Vault::open_in_memory_with_entropy(
            Key::from_bytes([0x44; 32]),
            RootEntropy::from_bytes([0x21; 32]),
        )
        .unwrap();

        assert_eq!(dispatch(&vault, "ping", json!({})).unwrap()["pong"], true);
        let health = dispatch(&vault, "health", json!({})).unwrap();
        assert_eq!(health["schema_version"], 8);
        assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
        assert!(
            health["git_sha"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            "health must expose build git_sha"
        );
        assert_eq!(health["pid"].as_u64(), Some(u64::from(std::process::id())));

        // create_document + update_local_meta
        let doc = dispatch(
            &vault,
            "create_document",
            json!({
                "text": "RPC Essay Root",
                "kind": "block",
                "visibility": "staged",
                "local_meta": {"essay": true, "title": "RPC Essay"}
            }),
        )
        .unwrap();
        let doc_id = doc["id"].as_str().unwrap().to_owned();
        assert_eq!(doc_id.len(), 64);

        let patched = dispatch(
            &vault,
            "update_local_meta",
            json!({"node_id": doc_id, "patch": {"pinned": true}}),
        )
        .unwrap();
        let local_meta: Value =
            serde_json::from_str(patched["local_meta_json"].as_str().unwrap()).unwrap();
        assert_eq!(local_meta["pinned"], true);
        assert_eq!(local_meta["title"], "RPC Essay");

        // save_essay_draft
        let draft = dispatch(
            &vault,
            "save_essay_draft",
            json!({
                "doc_id": doc_id,
                "blocks": [
                    {"block_id": "b1", "ordinal": 0, "kind": "paragraph", "content": "Paragraph 1"},
                    {"block_id": "b2", "ordinal": 1, "kind": "paragraph", "content": "Paragraph 2"}
                ]
            }),
        )
        .unwrap();
        assert_eq!(draft["blocks"].as_array().unwrap().len(), 2);

        // ingest_v8_pulse + settle_edition
        let pulse = dispatch(
            &vault,
            "ingest_v8_pulse",
            json!({
                "session_id": "rpc_sess",
                "doc_id": doc_id,
                "batch_seq": 1,
                "events": [
                    {"seq": 1, "node_id": "b1", "hw_ts_us": 50_000, "kind": "keydown", "payload": {"key": "P", "code": "KeyP", "typing_key": true}},
                    {"seq": 2, "node_id": "b1", "hw_ts_us": 110_000, "kind": "keyup", "payload": {"key": "P", "code": "KeyP", "typing_key": true}}
                ]
            }),
        )
        .unwrap();
        assert_eq!(pulse["trace_summary"]["schema"], "stet.trace.v1");

        let ed1 = dispatch(&vault, "settle_edition", json!({"doc_id": doc_id})).unwrap();
        assert_eq!(ed1["edition"], 1);
        assert_eq!(ed1["minted_blocks"].as_array().unwrap().len(), 2);

        // propose_margin_card -> resolve_margin_card (modify)
        let lineage = dispatch(
            &vault,
            "replay_node_lineage",
            json!({"doc_id": doc_id, "block_id": "b2"}),
        )
        .unwrap();
        let anchor = lineage["current_anchor"]["value"].as_i64().unwrap();
        let card_out = dispatch(
            &vault,
            "propose_margin_card",
            json!({
                "node_id": doc_id,
                "target_block_id": "b2",
                "anchor_tx_id": anchor,
                "action": "INLINE_EDIT",
                "rationale": "tighten",
                "body": "AI Paragraph 2"
            }),
        )
        .unwrap();
        let card_id = card_out["card"]["card_id"].as_str().unwrap().to_owned();
        let resolved = dispatch(
            &vault,
            "resolve_margin_card",
            json!({
                "card_id": card_id,
                "decision": "modify",
                "modified_text": "Human Modified Paragraph 2"
            }),
        )
        .unwrap();
        assert!(resolved["dpo_pair_id"].is_string());
        assert_eq!(
            resolved["projection"]["content"],
            "Human Modified Paragraph 2"
        );

        // create_arrow, propose_arrow, attest_arrow, vote_arrow
        let b1_node = ed1["minted_blocks"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let b2_node = ed1["minted_blocks"][1]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let proposed = dispatch(
            &vault,
            "propose_arrow",
            json!({
                "source_id": b2_node,
                "target_id": b1_node,
                "role": "associative",
                "type": "supports",
                "rationale": "b2 supports b1"
            }),
        )
        .unwrap();
        let prop_id = proposed["id"].as_str().unwrap().to_owned();
        assert_eq!(prop_id.len(), 64);
        let attested = dispatch(
            &vault,
            "attest_arrow",
            json!({"arrow_id": prop_id, "standing": "canon"}),
        )
        .unwrap();
        assert_eq!(attested["arrow"]["status"], "canon");
        let voted = dispatch(
            &vault,
            "vote_arrow",
            json!({"arrow_id": prop_id, "delta": 1}),
        )
        .unwrap();
        assert_eq!(voted["votes"], 1);

        // import_dsh_turn
        let dsh = dispatch(
            &vault,
            "import_dsh_turn",
            json!({
                "session_id": "s_rpc",
                "turn": 0,
                "prompt_text": "Hello",
                "response_text": "World",
                "started_at_ms": 5_000,
                "ended_at_ms": 5_500,
                "outcome": "completed",
                "model": "deepseek-v3"
            }),
        )
        .unwrap();
        assert_eq!(dsh["already_imported"], false);

        // set_visibility(public) -> export_jsonl -> import_jsonl -> field_state
        dispatch(
            &vault,
            "set_visibility",
            json!({"node_id": doc_id, "visibility": "public"}),
        )
        .unwrap();
        let exported = dispatch(&vault, "export_jsonl", json!({})).unwrap();
        assert!(exported["public_node_count"].as_u64().unwrap() >= 3);
        let imported = dispatch(
            &vault,
            "import_jsonl",
            json!({"jsonl": exported["jsonl"].as_str().unwrap()}),
        )
        .unwrap();
        assert_eq!(imported["trust"], "untrusted_peer");
        assert_eq!(imported["verified_count"], exported["record_count"]);
        assert!(imported["invalid_lines"].as_array().unwrap().is_empty());

        let state = dispatch(&vault, "field_state", json!({})).unwrap();
        assert!(state["margin_cards"].is_array());
        assert!(state["delegations"].is_array());
        assert!(state["attestations"].is_array());
        assert_eq!(state["margin_cards"].as_array().unwrap().len(), 1);
        assert!(!state["delegations"].as_array().unwrap().is_empty());
        assert!(!state["attestations"].as_array().unwrap().is_empty());

        // Scoped palette field_state excludes imported DSH conversation turns while preserving
        // essays, active essay children, margin cards, and live projections.
        let palette = dispatch(
            &vault,
            "field_state",
            json!({"scope": "palette", "active_doc_id": doc_id}),
        )
        .unwrap();
        assert_eq!(palette["scoped"], "palette");
        let palette_nodes = palette["nodes"].as_array().unwrap();
        assert!(
            palette_nodes
                .iter()
                .any(|n| n["id"].as_str() == Some(doc_id.as_str())),
            "active doc must be included in palette scope"
        );
        assert!(
            !palette_nodes.iter().any(|n| {
                matches!(
                    n["kind"].as_str(),
                    Some("turn_user") | Some("turn_assistant")
                )
            }),
            "bulk conversation turns must be excluded from palette scope"
        );
        assert!(palette["attestations"].as_array().unwrap().is_empty());
        assert_eq!(palette["margin_cards"].as_array().unwrap().len(), 1);

        // Scoped console field_state excludes bulk turns/bursts by default, reports exact hidden
        // counts, omits attestations, and enforces node/arrow limits cleanly.
        let console = dispatch(
            &vault,
            "field_state",
            json!({"scope": "console", "include_dsh_turns": false, "node_limit": 20, "arrow_limit": 20}),
        )
        .unwrap();
        assert_eq!(console["scoped"], "console");
        assert!(console["attestations"].as_array().unwrap().is_empty());
        let console_nodes = console["nodes"].as_array().unwrap();
        assert!(
            console_nodes
                .iter()
                .any(|n| n["id"].as_str() == Some(doc_id.as_str())),
            "active doc must be included in console scope"
        );
        assert!(
            !console_nodes.iter().any(|n| {
                matches!(
                    n["kind"].as_str(),
                    Some("turn_user") | Some("turn_assistant")
                )
            }),
            "turns must be excluded from console scope unless include_dsh_turns=true"
        );
        assert!(console["counts"]["total_matching_nodes"].as_u64().unwrap() >= 1);
        assert_eq!(console["counts"]["truncated_nodes"], false);

        // Tight cap truncates cleanly and flags `truncated_nodes: true`.
        let tight = dispatch(
            &vault,
            "field_state",
            json!({"scope": "console", "node_limit": 1, "arrow_limit": 1}),
        )
        .unwrap();
        assert_eq!(tight["scoped"], "console");
        assert_eq!(tight["counts"]["truncated_nodes"], true);
    }

    #[test]
    fn console_field_state_readable_only_enforces_privacy_and_includes_prompts() {
        let vault = Vault::open_in_memory_with_entropy(
            Key::from_bytes([0x5Au8; 32]),
            RootEntropy::from_bytes([0x22u8; 32]),
        )
        .unwrap();

        let pub_essay = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "block",
                "content": "# Public Essay\nReadable reflection on memory and craft.",
                "visibility": "staged",
                "meta": {"essay": true}
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let pub_prompt = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "turn_user",
                "content": "How does sovereign listening differ from passive reception?",
                "visibility": "staged"
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();

        // Private root (`vault_only`) + settled `staged` child inheriting `vault_only` via
        // `parent_id`, plus a `staged` block tainted via a `causal` `replies_to` arrow from a
        // `vault_only` turn.
        let vo_root = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "block",
                "content": "Secret diary entry that must never leave vault_only.",
                "visibility": "staged"
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "save_essay_draft",
            json!({
                "doc_id": vo_root,
                "blocks": [
                    {"block_id": "vob1", "ordinal": 0, "kind": "paragraph", "content": "Staged child inheriting vault_only from secret parent."}
                ]
            }),
        )
        .unwrap();
        let vo_ed = dispatch(&vault, "settle_edition", json!({"doc_id": vo_root})).unwrap();
        let vo_child = vo_ed["minted_blocks"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "set_visibility",
            json!({"node_id": vo_root, "visibility": "vault_only"}),
        )
        .unwrap();

        let vo_turn = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "turn_user",
                "content": "Confidential prompt.",
                "visibility": "vault_only"
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let vo_reply_block = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "block",
                "content": "Staged synthesis derived from confidential prompt.",
                "visibility": "staged"
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "create_arrow",
            json!({
                "source_id": vo_reply_block,
                "target_id": vo_turn,
                "role": "causal",
                "type": "replies_to"
            }),
        )
        .unwrap();

        // Pruned root + non-pruned settled child block (must be excluded via ancestry check).
        let pruned_root = dispatch(
            &vault,
            "create_node",
            json!({
                "kind": "block",
                "content": "Pruned draft root.",
                "visibility": "staged"
            }),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "save_essay_draft",
            json!({
                "doc_id": pruned_root,
                "blocks": [
                    {"block_id": "pb1", "ordinal": 0, "kind": "paragraph", "content": "Child of pruned draft root."}
                ]
            }),
        )
        .unwrap();
        let pruned_ed = dispatch(&vault, "settle_edition", json!({"doc_id": pruned_root})).unwrap();
        let pruned_child = pruned_ed["minted_blocks"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "prune_node",
            json!({"node_id": pruned_root, "restore": false}),
        )
        .unwrap();

        // Secret-only `#meme` vs shared `#meme`
        let secret_meme = dispatch(
            &vault,
            "ensure_meme",
            json!({"label": "secret-only-tag", "by_human": true}),
        )
        .unwrap()["node"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "create_arrow",
            json!({
                "source_id": vo_root,
                "target_id": secret_meme,
                "role": "associative",
                "type": "tagged_with"
            }),
        )
        .unwrap();
        let shared_meme = dispatch(
            &vault,
            "ensure_meme",
            json!({"label": "shared-tag", "by_human": true}),
        )
        .unwrap()["node"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        dispatch(
            &vault,
            "create_arrow",
            json!({
                "source_id": vo_root,
                "target_id": shared_meme,
                "role": "associative",
                "type": "tagged_with"
            }),
        )
        .unwrap();
        dispatch(
            &vault,
            "create_arrow",
            json!({
                "source_id": pub_essay,
                "target_id": shared_meme,
                "role": "associative",
                "type": "tagged_with"
            }),
        )
        .unwrap();

        let res = dispatch(
            &vault,
            "field_state",
            json!({
                "scope": "console",
                "include_dsh_turns": true,
                "readable_only": true,
                "node_limit": 200,
                "arrow_limit": 200
            }),
        )
        .unwrap();
        assert_eq!(res["scoped"], "console");
        assert_eq!(res["readable_only"], true);
        assert!(res["live_projections"].as_array().unwrap().is_empty());
        assert!(res["margin_cards"].as_array().unwrap().is_empty());
        assert!(res["dpo_pairs"].as_array().unwrap().is_empty());

        let returned_ids: std::collections::HashSet<&str> = res["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["id"].as_str())
            .collect();
        assert!(returned_ids.contains(pub_essay.as_str()));
        assert!(returned_ids.contains(pub_prompt.as_str()));
        assert!(returned_ids.contains(shared_meme.as_str()));
        for hidden in [
            vo_root.as_str(),
            vo_child.as_str(),
            vo_turn.as_str(),
            vo_reply_block.as_str(),
            pruned_root.as_str(),
            pruned_child.as_str(),
            secret_meme.as_str(),
        ] {
            assert!(
                !returned_ids.contains(hidden),
                "readable_only console field_state leaked hidden node {hidden}"
            );
        }
        let arrows = res["arrows"].as_array().unwrap();
        assert!(
            arrows.iter().all(|a| {
                a["source_id"].as_str() != Some(vo_root.as_str())
                    && a["target_id"].as_str() != Some(vo_root.as_str())
            }),
            "readable_only console field_state must not emit arrows touching vault_only nodes"
        );
    }
}
