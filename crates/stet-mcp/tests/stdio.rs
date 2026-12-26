//! Real subprocess gate: `stet-mcp` speaks MCP over stdio and only reaches the vault through
//! `stet-vaultd`'s owner-only socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use stet_vault::store::Key;
use stet_vault::v8::{
    NewLiveProjection, NewNode, NodeKind, ProjectionKind, RootEntropy, Vault, Visibility,
};

const KEY: [u8; 32] = [0x61; 32];
const ENTROPY: [u8; 32] = [0x08; 32];

fn daemon_binary() -> PathBuf {
    let exe = std::env::current_exe().expect("current test exe");
    let target_debug = exe.parent().unwrap().parent().unwrap();
    let path = target_debug.join("stet-vaultd");
    assert!(
        path.is_file(),
        "expected built daemon at {} (run cargo build --workspace)",
        path.display()
    );
    path
}

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Mcp {
    fn start(socket: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stet-mcp"))
            .env("STET_IPC_SOCKET", socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet-mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, message: &Value) -> Option<Value> {
        self.stdin
            .write_all((serde_json::to_string(message).unwrap() + "\n").as_bytes())
            .unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        if n == 0 {
            return None;
        }
        Some(serde_json::from_str(&line).unwrap())
    }

    fn initialize(&mut self) {
        let response = self
            .send(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                           "clientInfo": {"name": "test", "version": "1"}}
            }))
            .expect("initialize response");
        assert_eq!(
            response["result"]["protocolVersion"].as_str(),
            Some("2025-11-25")
        );
        self.stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .unwrap();
        self.stdin.flush().unwrap();
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_for_socket(socket: &Path) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if UnixStream::connect(socket).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("daemon socket did not become ready at {}", socket.display());
}

fn seed_vault(path: &Path) {
    let vault =
        Vault::open_with_entropy(path, Key::from_bytes(KEY), RootEntropy::from_bytes(ENTROPY))
            .expect("create v8 vault");
    let root = vault.root_actor().unwrap().pubkey;
    for (id, content, visibility) in [
        ("visible", "alpha visible content", Visibility::Public),
        ("private", "alpha private content", Visibility::VaultOnly),
    ] {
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
                meta_json: None,
                created_at: 1_000,
            })
            .unwrap();
    }
    for index in 0..6 {
        vault
            .insert_node(NewNode {
                id: format!("filler-{index}"),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "unrelated filler text".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            })
            .unwrap();
    }
    // One live block on the visible document, so lineage replay and margin cards have an anchor.
    vault
        .upsert_live_projection(NewLiveProjection {
            doc_id: "visible".into(),
            block_id: "b1".into(),
            kind: ProjectionKind::Paragraph,
            content: "alpha visible content".into(),
            head_hash: "headhash-visible-b1".into(),
            updated_at: 1_234,
        })
        .unwrap();
    vault.close().unwrap();
}

const TOOL_NAMES: [&str; 18] = [
    "search_field",
    "walk_arrows",
    "get_node_subgraph",
    "get_topic_brief",
    "propose_arrow",
    "propose_node",
    "replay_node_lineage",
    "get_recent_friction_events",
    "get_taste_profile",
    "get_cognitive_profile",
    "compute_superposition",
    "propose_margin_card",
    "get_meme_web",
    "get_chronology_findings",
    "get_subconscious_inbox",
    "get_memome_strands",
    "list_memome_flags",
    "set_memome_flag",
];

struct Harness {
    mcp: Mcp,
    daemon: std::process::Child,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.mcp.child.kill();
        let _ = self.mcp.child.wait();
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

fn start(vault_path: &Path, socket: &Path) -> Harness {
    let daemon = Command::new(daemon_binary())
        .env("STET_VAULT_DB", vault_path)
        .env(
            "STET_VAULT_KEY_HEX",
            "6161616161616161616161616161616161616161616161616161616161616161",
        )
        .env("STET_IPC_SOCKET", socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet-vaultd");
    wait_for_socket(socket);
    let mut mcp = Mcp::start(socket);
    mcp.initialize();
    Harness { mcp, daemon }
}

impl Harness {
    fn call(&mut self, id: u64, name: &str, arguments: Value) -> Value {
        self.mcp
            .send(&json!({
                "jsonrpc":"2.0", "id": id, "method":"tools/call",
                "params":{"name": name, "arguments": arguments}
            }))
            .unwrap()
    }
}

/// The tool-result text: the `content[0].text` JSON for both success and error results.
fn text_of(response: &Value) -> String {
    response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn error_code(response: &Value) -> String {
    let text = text_of(response);
    serde_json::from_str::<Value>(&text).unwrap()["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn payload_of(response: &Value) -> Value {
    assert_eq!(response["result"]["isError"], false, "{response}");
    serde_json::from_str(&text_of(response)).unwrap()
}

#[test]
fn mcp_lists_the_full_tool_surface_and_filters_private_nodes() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");
    seed_vault(&vault_path);

    let mut harness = start(&vault_path, &socket);
    let listed = harness
        .mcp
        .send(&json!({"jsonrpc":"2.0", "id":2, "method":"tools/list", "params":{}}))
        .unwrap();
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), TOOL_NAMES.len());
    for name in TOOL_NAMES {
        assert!(
            tools.iter().any(|tool| tool["name"] == name),
            "missing tool {name}"
        );
    }
    // Every input is a closed object: unknown arguments can never reach the daemon.
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        assert!(tool["inputSchema"]["properties"].is_object(), "{tool}");
        for required in tool["inputSchema"]["required"]
            .as_array()
            .into_iter()
            .flatten()
        {
            assert!(
                tool["inputSchema"]["properties"]
                    .get(required.as_str().unwrap())
                    .is_some(),
                "{tool}: required {required} is not a property"
            );
        }
    }
    // Only the proposal and crawler-hint tools write; propose_arrow forbids `structural` in its schema.
    for tool in tools {
        let expected = !matches!(
            tool["name"].as_str(),
            Some("propose_arrow" | "propose_margin_card" | "propose_node" | "set_memome_flag")
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], expected, "{tool}");
        if tool["name"].as_str() == Some("propose_arrow") {
            let roles = tool["inputSchema"]["properties"]["role"]["enum"]
                .as_array()
                .unwrap();
            assert!(
                !roles.iter().any(|r| r.as_str() == Some("structural")),
                "propose_arrow schema must exclude structural role: {roles:?}"
            );
            let type_pat = tool["inputSchema"]["properties"]["type"]["pattern"]
                .as_str()
                .unwrap();
            assert!(
                !type_pat.contains("replies_to"),
                "propose_arrow schema must exclude replies_to type: {type_pat}"
            );
        }
    }

    let search = harness.call(3, "search_field", json!({"query":"alpha","as_of":2000}));
    let payload = payload_of(&search);
    let ids: Vec<&str> = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["node"]["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["visible"], "private node must never reach MCP");

    let invalid = harness.call(
        4,
        "search_field",
        json!({"query":"alpha","slice_id":"circle"}),
    );
    assert_eq!(invalid["result"]["isError"], true);
    assert!(text_of(&invalid).contains("solo"));

    let proposed = harness.call(
        5,
        "propose_arrow",
        json!({
            "source_id":"visible","target_id":"private",
            "role":"associative","type":"supports","rationale":"test"
        }),
    );
    // The source is visible, but the target is vault_only; the store refuses a bot arrow that
    // touches the private node.
    assert_eq!(proposed["result"]["isError"], true);
    assert!(text_of(&proposed).contains("not_found"));

    // `propose_arrow` must reject `role: "structural"` and `type: "replies_to"` before touching the daemon.
    let structural_rejected = harness.call(
        6,
        "propose_arrow",
        json!({
            "source_id":"visible","target_id":"visible",
            "role":"structural","type":"contains","rationale":"forbidden"
        }),
    );
    assert_eq!(error_code(&structural_rejected), "invalid_params");
    assert!(text_of(&structural_rejected).contains("structural"));

    let replies_to_rejected = harness.call(
        7,
        "propose_arrow",
        json!({
            "source_id":"visible","target_id":"visible",
            "role":"causal","type":"replies_to","rationale":"forbidden"
        }),
    );
    assert_eq!(error_code(&replies_to_rejected), "invalid_params");
    assert!(text_of(&replies_to_rejected).contains("replies_to"));

    // Memome crawler tools fail closed against `vault_only`, invalid slugs, and excessive strength.
    let vo_flag = harness.call(
        8,
        "set_memome_flag",
        json!({
            "target_id": "private",
            "species": "archaeologist",
            "polarity": "promote",
            "strength": 1.5
        }),
    );
    assert_eq!(vo_flag["result"]["isError"], true);
    assert!(text_of(&vo_flag).contains("not_found"));

    let bad_strength = harness.call(
        9,
        "set_memome_flag",
        json!({
            "target_id": "visible",
            "polarity": "promote",
            "strength": 9.0
        }),
    );
    assert_eq!(error_code(&bad_strength), "invalid_params");

    let ok_flag = payload_of(&harness.call(
        10,
        "set_memome_flag",
        json!({
            "target_id": "visible",
            "species": "archaeologist",
            "mark_kind": "affinity",
            "polarity": "promote",
            "strength": 2.0,
            "reason": "mcp hint"
        }),
    ));
    assert_eq!(ok_flag["species"], "pioneer");
    assert_eq!(ok_flag["source"], "crawler");

    let flags = payload_of(&harness.call(11, "list_memome_flags", json!({"species": "pioneer"})));
    assert_eq!(flags.as_array().unwrap().len(), 1);
    assert_eq!(flags[0]["target_id"], "visible");

    let bad_kind = harness.call(
        12,
        "get_subconscious_inbox",
        json!({"finding_kind": "BAD KIND!"}),
    );
    assert_eq!(error_code(&bad_kind), "invalid_params");

    let wen_inbox = payload_of(&harness.call(
        13,
        "get_subconscious_inbox",
        json!({"species": "wen", "finding_kind": "chinese_gloss"}),
    ));
    assert_eq!(wen_inbox["total_returned"], 0);

    let strands = payload_of(&harness.call(14, "get_memome_strands", json!({})));
    assert_eq!(strands["slice_id"], "solo");
}

#[test]
fn mcp_exposes_the_section_10_2_tools_fail_closed_through_the_daemon() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");
    seed_vault(&vault_path);
    let mut h = start(&vault_path, &socket);
    let root = {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        vault.close().unwrap();
        root
    };
    let mut seen: Vec<String> = Vec::new();

    // Validation happens before the daemon: unknown keys, bad enums, missing pubkey.
    let bad = h.call(10, "get_taste_profile", json!({"doc_id":"visible"}));
    assert_eq!(error_code(&bad), "invalid_params");
    let bad = h.call(11, "get_cognitive_profile", json!({"scope":"peer"}));
    assert_eq!(error_code(&bad), "invalid_params");
    let bad = h.call(
        12,
        "get_cognitive_profile",
        json!({"scope":"self","pubkey":root}),
    );
    assert_eq!(error_code(&bad), "invalid_params");
    let bad = h.call(
        13,
        "propose_margin_card",
        json!({
            "node_id":"visible","target_block_id":"b1","anchor_tx_id":1234,
            "action":"APPLY","rationale":"r","body":"b"
        }),
    );
    assert_eq!(error_code(&bad), "invalid_params");
    let bad = h.call(14, "compute_superposition", json!({"slice_a":"circle"}));
    assert_eq!(error_code(&bad), "slice_unavailable");
    let bad = h.call(
        15,
        "get_recent_friction_events",
        json!({"doc_id":"visible","limit":0}),
    );
    assert_eq!(error_code(&bad), "invalid_params");

    // Taste: a fresh v8 vault has no v7 archives, and says so instead of inventing a profile.
    let taste = payload_of(&h.call(20, "get_taste_profile", json!({})));
    assert_eq!(taste["available"], false);
    assert!(taste["global"].is_null());
    seen.push(text_of(&h.call(20, "get_taste_profile", json!({}))));

    // Cognitive profile: self is the root; peer must name a known actor.
    let self_profile = payload_of(&h.call(21, "get_cognitive_profile", json!({"scope":"self"})));
    assert_eq!(self_profile["pubkey"], root);
    assert_eq!(self_profile["stage"], "stage1_deterministic");
    assert_eq!(self_profile["metrics"]["visible_nodes"], 7);
    assert_eq!(
        self_profile["metrics"]["visible_content_chars"].as_u64(),
        Some(7 * 21)
    );
    let peer = payload_of(&h.call(
        22,
        "get_cognitive_profile",
        json!({"scope":"peer","pubkey":root}),
    ));
    assert_eq!(peer["scope"], "peer");
    let unknown = h.call(
        23,
        "get_cognitive_profile",
        json!({"scope":"peer","pubkey":"ab".repeat(32)}),
    );
    assert_eq!(error_code(&unknown), "peer_unavailable");

    // Lineage replay and friction on the hidden document are not_found, byte-identical to an
    // unknown document apart from the caller's own id, and never carry content.
    for (name, arguments) in [
        (
            "replay_node_lineage",
            json!({"doc_id":"private","block_id":"b1"}),
        ),
        ("get_recent_friction_events", json!({"doc_id":"private"})),
        (
            "compute_superposition",
            json!({"slice_a":"solo","seed_meme":"private"}),
        ),
    ] {
        let hidden = h.call(30, name, arguments.clone());
        assert_eq!(error_code(&hidden), "not_found", "{name}");
        let missing_args =
            serde_json::from_str(&arguments.to_string().replace("private", "missing")).unwrap();
        let missing = h.call(31, name, missing_args);
        assert_eq!(error_code(&missing), "not_found", "{name}");
        assert_eq!(
            text_of(&hidden).replace("private", "missing"),
            text_of(&missing),
            "{name}: hidden and unknown must be indistinguishable"
        );
        seen.push(text_of(&hidden));
    }
    let lineage = payload_of(&h.call(
        33,
        "replay_node_lineage",
        json!({"doc_id":"visible","block_id":"b1"}),
    ));
    assert_eq!(lineage["current_anchor"]["kind"], "updated_at");
    assert_eq!(lineage["current_anchor"]["value"], 1234);
    assert_eq!(lineage["block"]["content"], "alpha visible content");
    let friction = payload_of(&h.call(
        34,
        "get_recent_friction_events",
        json!({"doc_id":"visible"}),
    ));
    assert_eq!(friction["available"], false);

    // Superposition: solo only, deterministic, the hidden node never appears.
    let superposition = payload_of(&h.call(40, "compute_superposition", json!({"slice_a":"solo"})));
    assert_eq!(superposition["mode"], "solo_only");
    assert_eq!(superposition["interference"], 1.0);
    let visible: Vec<&str> = superposition["shared_nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(visible.len(), 7);
    assert!(!visible.contains(&"private"));

    // Margin cards: bot-authored proposals on a visible block; stale and hidden are refused.
    let proposed = payload_of(&h.call(
        50,
        "propose_margin_card",
        json!({
            "node_id":"visible","target_block_id":"b1","anchor_tx_id":1234,
            "action":"COMMENT","rationale":"tighten the opening","body":"Tighten the opening."
        }),
    ));
    assert_eq!(proposed["idempotent_replay"], false);
    assert_eq!(proposed["card"]["status"], "proposed");
    assert_ne!(
        proposed["card"]["author_pubkey"], root,
        "derived bot, not the human root"
    );
    let replay = payload_of(&h.call(
        51,
        "propose_margin_card",
        json!({
            "node_id":"visible","target_block_id":"b1","anchor_tx_id":1234,
            "action":"COMMENT","rationale":"tighten the opening","body":"Tighten the opening."
        }),
    ));
    assert_eq!(replay["idempotent_replay"], true);
    assert_eq!(replay["card"]["card_id"], proposed["card"]["card_id"]);
    let stale = h.call(
        52,
        "propose_margin_card",
        json!({
            "node_id":"visible","target_block_id":"b1","anchor_tx_id":1,
            "action":"INLINE_EDIT","rationale":"r","body":"b"
        }),
    );
    assert_eq!(error_code(&stale), "stale_anchor");
    let hidden = h.call(
        53,
        "propose_margin_card",
        json!({
            "node_id":"private","target_block_id":"b1","anchor_tx_id":1234,
            "action":"COMMENT","rationale":"r","body":"b"
        }),
    );
    assert_eq!(error_code(&hidden), "not_found");

    // `get_topic_brief`, `walk_arrows` (`lens: "spar"`), and `propose_node` over real stdio IPC:
    let brief = payload_of(&h.call(
        60,
        "get_topic_brief",
        json!({"query": "alpha", "lens": "spar", "as_of": 2000}),
    ));
    assert_eq!(brief["abstained"], false);
    assert_eq!(brief["lens"], "spar");
    assert!(brief["subgraph_watermark"]
        .as_str()
        .unwrap_or("")
        .starts_with("sha256:"));

    let spar_walk = payload_of(&h.call(
        61,
        "walk_arrows",
        json!({"seed_ids": ["visible"], "lens": "spar", "as_of": 2000}),
    ));
    assert_eq!(spar_walk["lens"], "spar");

    let hidden_bot_node = h.call(
        62,
        "propose_node",
        json!({
            "kind": "block",
            "content": "Attempted link to private doc",
            "proposed_arrows": [{
                "target_id": "private",
                "role": "associative",
                "type": "supports",
                "rationale": "probe"
            }]
        }),
    );
    assert_eq!(error_code(&hidden_bot_node), "not_found");
    seen.push(text_of(&hidden_bot_node));

    let ok_bot_node = payload_of(&h.call(
        63,
        "propose_node",
        json!({
            "kind": "block",
            "content": "Bot observation on #alpha-synthesis",
            "model": "agy-carbon",
            "proposed_arrows": [{
                "target_id": "visible",
                "role": "associative",
                "type": "supports",
                "rationale": "cross-harness evidence"
            }]
        }),
    ));
    assert_eq!(ok_bot_node["node"]["author_role"], "bot");
    assert_eq!(ok_bot_node["proposed_arrows"][0]["status"], "proposed");

    // New Milestone 1A read-only Layer 2 MCP tools (`get_meme_web` & `get_chronology_findings`).
    let meme_web = payload_of(&h.call(
        64,
        "get_meme_web",
        json!({"grounding": "human_voiced", "include_prompt_quotes": true, "limit": 20}),
    ));
    assert!(meme_web["memes"].is_array());
    assert!(meme_web["edges"].is_array());
    seen.push(text_of(&h.call(
        65,
        "get_meme_web",
        json!({"include_prompt_quotes": true}),
    )));

    let bad_grounding = h.call(66, "get_meme_web", json!({"grounding": "fabricated"}));
    assert_eq!(error_code(&bad_grounding), "invalid_params");

    let chrono = payload_of(&h.call(67, "get_chronology_findings", json!({"limit": 10})));
    assert_eq!(chrono["total_findings"], 0);
    assert!(chrono["findings"].is_array());

    let bad_kind = h.call(68, "get_chronology_findings", json!({"kind": "not_a_kind"}));
    assert_eq!(error_code(&bad_kind), "invalid_params");

    // The proposal never changed node or projection text.
    {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .unwrap();
        assert_eq!(
            vault.node("visible").unwrap().unwrap().content,
            "alpha visible content"
        );
        let projection = vault.list_live_projections().unwrap().remove(0);
        assert_eq!(projection.content, "alpha visible content");
        assert_eq!(projection.head_hash, "headhash-visible-b1");
        vault.close().unwrap();
    }

    for text in &seen {
        assert!(
            !text.contains("alpha private content"),
            "private text leaked: {text}"
        );
    }
}
