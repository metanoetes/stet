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
    now_ms, ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewLiveProjection, NewNode,
    NodeKind, ProjectionKind, RootEntropy, Vault, Visibility,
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
        let instructions = response["result"]["instructions"]
            .as_str()
            .expect("initialize must include server instructions");
        for expected_tool in [
            "get_topic_brief",
            "query_timeline",
            "get_session_turns",
            "get_nodes",
            "search_field",
        ] {
            assert!(
                instructions.contains(expected_tool),
                "initialize instructions should guide callers to {expected_tool}: {instructions}"
            );
        }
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

const TOOL_NAMES: [&str; 27] = [
    "search_field",
    "query_timeline",
    "get_session_turns",
    "get_nodes",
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
    "audit_epistemic_topology",
    "record_project_note",
    "set_memome_flag",
    "code_search",
    "code_symbol",
    "code_context",
    "code_sync",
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
            Some(
                "propose_arrow"
                    | "propose_margin_card"
                    | "propose_node"
                    | "record_project_note"
                    | "set_memome_flag"
                    | "code_sync"
            )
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

#[test]
fn mcp_pass1_search_timeline_session_and_get_nodes_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");

    let long_body = format!("paper 2prime long treatise {}", "x".repeat(900));
    {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .expect("create v8 vault");
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "test:assistant")
            .unwrap()
            .pubkey;

        let nodes = [
            NewNode {
                id: "visible".into(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "alpha visible content".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            },
            NewNode {
                id: "private".into(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "alpha private content".into(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_000,
            },
            NewNode {
                id: "long-visible".into(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: long_body.clone(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: None,
                created_at: 1_200,
            },
            NewNode {
                id: "unverified-note".into(),
                kind: NodeKind::Block,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "paper 2prime external import note".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(json!({"provenance_role": "unverified"}).to_string()),
                created_at: 1_300,
            },
            NewNode {
                id: "turn-1".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "is paper 2prime legit?".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-paper",
                        "host": "hermes",
                        "turn_index": 1,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 2_000,
            },
            NewNode {
                id: "turn-1-dup".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "  IS  paper   2prime  legit?  ".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-paper",
                        "host": "hermes",
                        "turn_index": 2,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 2_010,
            },
            NewNode {
                id: "turn-1-secret".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "vault_only secret about paper 2prime".into(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-paper",
                        "host": "hermes",
                        "turn_index": 3,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 2_050,
            },
            NewNode {
                id: "turn-2-followup".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "drop it".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-paper",
                        "host": "hermes",
                        "turn_index": 4,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 2_100,
            },
            NewNode {
                id: "turn-2-reply".into(),
                kind: NodeKind::TurnAssistant,
                author_pubkey: bot,
                parent_id: Some("turn-2-followup".into()),
                span: None,
                content: "Understood, dropping paper 2prime.".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-paper",
                        "host": "hermes",
                        "turn_index": 4,
                        "provenance_role": "bot"
                    })
                    .to_string(),
                ),
                created_at: 2_150,
            },
            NewNode {
                id: "turn-3-revisit".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "actually paper 2prime holds up under scrutiny".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-later",
                        "host": "hermes",
                        "turn_index": 1,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 5_000,
            },
            NewNode {
                id: "turn-echo".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "paper 2prime".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-active",
                        "host": "hermes",
                        "turn_index": 1,
                        "provenance_role": "human"
                    })
                    .to_string(),
                ),
                created_at: 9_995,
            },
        ];
        for node in nodes {
            vault.insert_node(node).unwrap();
        }
        for index in 0..8 {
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
        vault.close().unwrap();
    }

    let mut h = start(&vault_path, &socket);
    let mut seen: Vec<String> = Vec::new();

    // 1. `search_field` with `compact: true`, `since`, `sort: "chronological"`, `dedup: true`.
    let resp = h.call(
        100,
        "search_field",
        json!({
            "query": "paper 2prime",
            "since": 1500,
            "as_of": 6000,
            "sort": "chronological",
            "dedup": true,
            "compact": true,
            "min_score": 0.01,
            "limit": 20
        }),
    );
    seen.push(text_of(&resp));
    let compact_search = payload_of(&resp);
    assert_eq!(compact_search["compact"], true);
    assert_eq!(compact_search["abstained"], false);
    let items = compact_search["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["turn-1", "turn-2-reply", "turn-3-revisit"]);
    for item in items {
        assert!(item.get("node").is_none());
        assert!(item.get("author_pubkey").is_none());
        assert!(item.get("author_sig").is_none());
        assert!(item.get("meta_json").is_none());
        assert!(item.get("local_meta_json").is_none());
        assert!(item["date_iso"].as_str().is_some());
        assert!(item["provenance_role"].as_str().is_some());
        assert_eq!(item["content_truncated"], false);
    }

    // `search_field` newest sort + `session_id` + `provenance_role` + 800-char truncation.
    let newest = payload_of(&h.call(
        101,
        "search_field",
        json!({
            "query": "paper 2prime",
            "since": 1500,
            "as_of": 6000,
            "sort": "newest",
            "dedup": true,
            "compact": true,
            "min_score": 0.01
        }),
    ));
    let newest_ids: Vec<&str> = newest["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(newest_ids, vec!["turn-3-revisit", "turn-2-reply", "turn-1"]);

    let by_session_resp = h.call(
        102,
        "search_field",
        json!({
            "query": "paper 2prime",
            "session_id": "sess-paper",
            "dedup": true,
            "compact": true,
            "min_score": 0.01
        }),
    );
    seen.push(text_of(&by_session_resp));
    let by_session = payload_of(&by_session_resp);
    for item in by_session["items"].as_array().unwrap() {
        assert_eq!(item["session_id"], "sess-paper");
        assert_ne!(item["id"], "turn-1-secret");
    }

    let by_prov = payload_of(&h.call(
        103,
        "search_field",
        json!({
            "query": "paper 2prime",
            "provenance_role": "unverified",
            "compact": true,
            "min_score": 0.01
        }),
    ));
    let prov_ids: Vec<&str> = by_prov["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(prov_ids, vec!["unverified-note"]);
    assert_eq!(by_prov["items"][0]["provenance_role"], "unverified");

    let trunc = payload_of(&h.call(
        104,
        "search_field",
        json!({
            "query": "long treatise",
            "compact": true,
            "min_score": 0.01
        }),
    ));
    assert_eq!(trunc["items"][0]["id"], "long-visible");
    assert_eq!(trunc["items"][0]["content_truncated"], true);
    assert_eq!(
        trunc["items"][0]["content"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        800
    );

    // 2. `query_timeline`: chronological arc + `is_neighbor: true` follow-up + self-echo guard + fail-closed `vault_only`.
    let tl_resp = h.call(
        110,
        "query_timeline",
        json!({
            "query": "paper 2prime",
            "until": 10000,
            "expand_session_neighbors": 1,
            "dedup": true,
            "min_score": 0.01
        }),
    );
    seen.push(text_of(&tl_resp));
    let tl = payload_of(&tl_resp);
    assert_eq!(tl["abstained"], false);
    let tl_items = tl["items"].as_array().unwrap();
    let tl_ids: Vec<&str> = tl_items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert!(
        tl_ids.contains(&"turn-1"),
        "primary matched turn missing: {tl_ids:?}"
    );
    assert!(
        tl_ids.contains(&"turn-2-followup"),
        "adjacent neighbor follow-up ('drop it') must be expanded: {tl_ids:?}"
    );
    assert!(
        tl_ids.contains(&"turn-3-revisit"),
        "later shift turn missing: {tl_ids:?}"
    );
    assert!(
        !tl_ids.contains(&"turn-1-secret"),
        "vault_only turn in same session must never leak: {tl_ids:?}"
    );
    assert!(
        !tl_ids.contains(&"turn-1-dup"),
        "duplicate turn must be deduplicated: {tl_ids:?}"
    );
    assert!(
        !tl_ids.contains(&"turn-echo"),
        "self-echo within 15s of until must be skipped: {tl_ids:?}"
    );
    // Strict chronological order across all returned items.
    let timestamps: Vec<i64> = tl_items
        .iter()
        .map(|i| i["created_at"].as_i64().unwrap())
        .collect();
    assert!(
        timestamps.windows(2).all(|w| w[0] <= w[1]),
        "query_timeline must be chronologically sorted: {timestamps:?}"
    );
    let neighbor_item = tl_items
        .iter()
        .find(|i| i["id"] == "turn-2-followup")
        .unwrap();
    assert_eq!(neighbor_item["is_neighbor"], true);
    assert_eq!(neighbor_item["content"], "drop it");
    let primary_item = tl_items.iter().find(|i| i["id"] == "turn-1").unwrap();
    assert_eq!(primary_item["is_neighbor"], false);

    let tl_excluded = payload_of(&h.call(
        111,
        "query_timeline",
        json!({
            "query": "paper 2prime",
            "until": 10000,
            "exclude_session_id": "sess-later",
            "min_score": 0.01
        }),
    ));
    assert!(
        tl_excluded["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["id"] != "turn-3-revisit"),
        "exclude_session_id must exclude sess-later"
    );

    // 3. `get_session_turns`: chronological readable turns, dedup, compact, `include_assistant`, and fail-closed `vault_only`.
    let sess_resp = h.call(
        120,
        "get_session_turns",
        json!({"session_id": "sess-paper", "dedup": true, "include_assistant": true}),
    );
    seen.push(text_of(&sess_resp));
    let sess = payload_of(&sess_resp);
    let sess_ids: Vec<&str> = sess["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(sess_ids, vec!["turn-1", "turn-2-followup", "turn-2-reply"]);

    let sess_user_compact = payload_of(&h.call(
        121,
        "get_session_turns",
        json!({
            "session_id": "sess-paper",
            "dedup": true,
            "compact": true,
            "include_assistant": false
        }),
    ));
    assert_eq!(sess_user_compact["compact"], true);
    let user_ids: Vec<&str> = sess_user_compact["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(user_ids, vec!["turn-1", "turn-2-followup"]);
    assert!(sess_user_compact["nodes"][0].get("author_pubkey").is_none());

    let around_secret = h.call(
        122,
        "get_session_turns",
        json!({"session_id": "sess-paper", "around_node_id": "turn-1-secret", "window": 2}),
    );
    let around_missing = h.call(
        123,
        "get_session_turns",
        json!({"session_id": "sess-paper", "around_node_id": "missing-turn", "window": 2}),
    );
    seen.push(text_of(&around_secret));
    assert_eq!(
        payload_of(&around_secret)["nodes"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        text_of(&around_secret),
        text_of(&around_missing),
        "around_node_id on vault_only turn must be indistinguishable from unknown"
    );

    // 4. `get_nodes`: full untruncated hydration for visible nodes; fail-closed silent omission for `vault_only`.
    let nodes_with_priv = h.call(
        130,
        "get_nodes",
        json!({"ids": ["visible", "long-visible", "private"]}),
    );
    seen.push(text_of(&nodes_with_priv));
    let hydrated = payload_of(&nodes_with_priv);
    let hydrated_ids: Vec<&str> = hydrated["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(hydrated_ids, vec!["visible", "long-visible"]);
    assert!(
        hydrated["effective_visibility_by_id"]
            .get("private")
            .is_none(),
        "private id must never appear in effective_visibility_by_id"
    );
    assert_eq!(
        hydrated["nodes"][1]["content"].as_str().unwrap(),
        long_body,
        "get_nodes must return full untruncated content"
    );

    let with_priv_only = h.call(131, "get_nodes", json!({"ids": ["visible", "private"]}));
    let with_unknown = h.call(
        132,
        "get_nodes",
        json!({"ids": ["visible", "no-such-node"]}),
    );
    assert_eq!(
        text_of(&with_priv_only),
        text_of(&with_unknown),
        "get_nodes must make vault_only and missing IDs byte-identical"
    );

    // 5. Invalid args rejected at the MCP boundary (`additionalProperties: false` & range checks).
    for (req_id, tool, bad_args) in [
        (
            140,
            "search_field",
            json!({"query": "alpha", "bogus": true}),
        ),
        (
            141,
            "search_field",
            json!({"query": "alpha", "since": 5000, "as_of": 1000}),
        ),
        (
            142,
            "search_field",
            json!({"query": "alpha", "sort": "random"}),
        ),
        (
            143,
            "search_field",
            json!({"query": "alpha", "provenance_role": "alien"}),
        ),
        (
            144,
            "query_timeline",
            json!({"query": "alpha", "unknown_flag": 1}),
        ),
        (
            145,
            "query_timeline",
            json!({"query": "alpha", "expand_session_neighbors": 4}),
        ),
        (
            146,
            "query_timeline",
            json!({"query": "alpha", "since": 5000, "until": 1000}),
        ),
        (
            147,
            "get_session_turns",
            json!({"session_id": "sess-paper", "bogus": true}),
        ),
        (
            148,
            "get_session_turns",
            json!({"session_id": "sess-paper", "window": 0}),
        ),
        (
            149,
            "get_nodes",
            json!({"ids": ["visible"], "include_children": true}),
        ),
        (150, "get_nodes", json!({"ids": []})),
        (
            151,
            "get_nodes",
            json!({"ids": (0..51).map(|i| format!("id-{i}")).collect::<Vec<_>>()}),
        ),
    ] {
        let bad = h.call(req_id, tool, bad_args);
        assert_eq!(
            error_code(&bad),
            "invalid_params",
            "expected invalid_params for {tool} #{req_id}: {bad}"
        );
    }

    for text in &seen {
        assert!(
            !text.contains("alpha private content") && !text.contains("vault_only secret"),
            "private text leaked: {text}"
        );
    }
}

#[test]
fn mcp_pass1_windowed_dedup_resolved_turn_index_and_filtered_search() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");

    {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .expect("create v8 vault");
        let root = vault.root_actor().unwrap().pubkey;

        // 1. Repeated identical operational prompt ("go") at Turn 1 (t=1_000) and Turn 4
        // (t=500_000, >120s apart) plus a hook-vs-backfill duplicate within 120s of Turn 4
        // (t=505_000, turn_index=0) and a whitespace-variant self-echo near until=600_000.
        let session_nodes = [
            ("rep-turn-1", "go", 1, 1_000, "sess-repeat"),
            (
                "rep-turn-2",
                "early setup before long pause",
                2,
                2_000,
                "sess-repeat",
            ),
            (
                "rep-turn-3",
                "before late pivot zeta_marker",
                3,
                499_000,
                "sess-repeat",
            ),
            ("rep-turn-4", "go", 4, 500_000, "sess-repeat"),
            ("rep-turn-4-dup", "  GO  ", 0, 505_000, "sess-repeat"),
            (
                "rep-turn-5",
                "after late verification",
                5,
                506_000,
                "sess-repeat",
            ),
            (
                "rep-echo",
                "  zeta_marker\n\t ",
                1,
                599_000,
                "sess-active-echo",
            ),
            (
                "turn-resolved",
                "resolved turn marker omega_signal",
                0,
                300_000,
                "sess-resolved",
            ),
            (
                "recent-target",
                "starvation_token recent note",
                1,
                450_000,
                "sess-recent-target",
            ),
        ];
        for (id, content, turn_index, created_at, session_id) in session_nodes {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::TurnUser,
                    author_pubkey: root.clone(),
                    parent_id: None,
                    span: None,
                    content: content.into(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(
                        json!({
                            "session_id": session_id,
                            "host": "hermes",
                            "turn_index": turn_index,
                            "provenance_role": "human"
                        })
                        .to_string(),
                    ),
                    created_at,
                })
                .unwrap();
        }
        vault
            .update_local_meta("turn-resolved", json!({ "resolved_turn_index": 7 }))
            .unwrap();

        // 270 older filler matches (> old 256 BM25/KNN cap) with higher term frequency so an
        // unpushed query would completely starve `recent-target`.
        for idx in 0..270i64 {
            vault
                .insert_node(NewNode {
                    id: format!("old-filler-{idx:03}"),
                    kind: NodeKind::TurnUser,
                    author_pubkey: root.clone(),
                    parent_id: None,
                    span: None,
                    content: "starvation_token starvation_token old filler".into(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: Some(
                        json!({
                            "session_id": "sess-old-filler",
                            "host": "hermes",
                            "turn_index": idx + 1,
                            "provenance_role": "human"
                        })
                        .to_string(),
                    ),
                    created_at: 10_000 + idx,
                })
                .unwrap();
        }
        vault.close().unwrap();
    }

    let mut h = start(&vault_path, &socket);

    // A. `get_session_turns(dedup=true)` keeps BOTH `"go"` turns (>120s apart) in chronological
    // order while collapsing `rep-turn-4-dup` (5s after `rep-turn-4`, <=120s).
    let full_sess = payload_of(&h.call(
        200,
        "get_session_turns",
        json!({
            "session_id": "sess-repeat",
            "dedup": true,
            "include_assistant": false
        }),
    ));
    let full_ids: Vec<&str> = full_sess["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        full_ids,
        vec![
            "rep-turn-1",
            "rep-turn-2",
            "rep-turn-3",
            "rep-turn-4",
            "rep-turn-5"
        ]
    );

    // `get_session_turns(dedup=true, around_node_id="rep-turn-4", window=1)` slices neighbors
    // around Turn 4 (NOT Turn 1).
    let around_t4 = payload_of(&h.call(
        201,
        "get_session_turns",
        json!({
            "session_id": "sess-repeat",
            "dedup": true,
            "around_node_id": "rep-turn-4",
            "window": 1,
            "include_assistant": false
        }),
    ));
    let around_ids: Vec<&str> = around_t4["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap())
        .collect();
    assert_eq!(around_ids, vec!["rep-turn-3", "rep-turn-4", "rep-turn-5"]);

    // `query_timeline` on `"go"` keeps BOTH distinct `"go"` turns in chronological order and
    // expands neighbors around both Turn 1 and Turn 4 while skipping `rep-turn-4-dup`.
    let tl_go = payload_of(&h.call(
        202,
        "query_timeline",
        json!({
            "query": "go",
            "until": 600_000,
            "expand_session_neighbors": 1,
            "dedup": true,
            "min_score": 0.01
        }),
    ));
    let tl_go_items = tl_go["items"].as_array().unwrap();
    let tl_go_ids: Vec<&str> = tl_go_items
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        tl_go_ids,
        vec![
            "rep-turn-1",
            "rep-turn-2",
            "rep-turn-3",
            "rep-turn-4",
            "rep-turn-5"
        ]
    );
    let tl_go_primary_ids: Vec<&str> = tl_go_items
        .iter()
        .filter(|i| i["is_neighbor"] == false)
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    let tl_go_neighbor_ids: Vec<&str> = tl_go_items
        .iter()
        .filter(|i| i["is_neighbor"] == true)
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(tl_go_primary_ids, vec!["rep-turn-1", "rep-turn-4"]);
    assert_eq!(
        tl_go_neighbor_ids,
        vec!["rep-turn-2", "rep-turn-3", "rep-turn-5"]
    );

    // `query_timeline` on `"zeta_marker"` expands `rep-turn-4` (`"go"` at t=500_000) as Turn 3's
    // +1 neighbor (proving Turn 4 did not collapse into Turn 1) and skips whitespace-variant echo
    // `rep-echo` within 15s of `until=600_000`.
    let tl_zeta = payload_of(&h.call(
        203,
        "query_timeline",
        json!({
            "query": "zeta_marker",
            "until": 600_000,
            "expand_session_neighbors": 1,
            "dedup": true,
            "min_score": 0.01
        }),
    ));
    let tl_zeta_ids: Vec<&str> = tl_zeta["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(tl_zeta_ids, vec!["rep-turn-2", "rep-turn-3", "rep-turn-4"]);
    assert!(
        !tl_zeta_ids.contains(&"rep-echo"),
        "whitespace-variant self-echo must be skipped"
    );

    // B. `resolved_turn_index` in `local_meta_json` overrides placeholder `meta_json.turn_index == 0`
    // across `search_field(compact=true)`, `query_timeline`, and `get_session_turns(compact=true)`.
    let resolved_search = payload_of(&h.call(
        204,
        "search_field",
        json!({
            "query": "omega_signal",
            "compact": true,
            "min_score": 0.01
        }),
    ));
    assert_eq!(resolved_search["items"][0]["id"], "turn-resolved");
    assert_eq!(resolved_search["items"][0]["turn_index"], 7);

    let resolved_tl = payload_of(&h.call(
        205,
        "query_timeline",
        json!({
            "query": "omega_signal",
            "until": 600_000,
            "expand_session_neighbors": 0,
            "min_score": 0.01
        }),
    ));
    assert_eq!(resolved_tl["items"][0]["id"], "turn-resolved");
    assert_eq!(resolved_tl["items"][0]["turn_index"], 7);

    let resolved_sess = payload_of(&h.call(
        206,
        "get_session_turns",
        json!({
            "session_id": "sess-resolved",
            "compact": true
        }),
    ));
    assert_eq!(resolved_sess["nodes"][0]["id"], "turn-resolved");
    assert_eq!(resolved_sess["nodes"][0]["turn_index"], 7);

    // C. Filtered `search_field` over 270 older higher-TF filler matches must not starve:
    // verify `since`, `exclude_session_id`, and `session_id` (with `slice_id: "solo"`).
    for (req_id, args) in [
        (
            207,
            json!({
                "query": "starvation_token",
                "since": 400_000,
                "compact": true,
                "min_score": 0.01,
                "limit": 5
            }),
        ),
        (
            208,
            json!({
                "query": "starvation_token",
                "exclude_session_id": "sess-old-filler",
                "compact": true,
                "min_score": 0.01,
                "limit": 5
            }),
        ),
        (
            209,
            json!({
                "query": "starvation_token",
                "slice_id": "solo",
                "session_id": "sess-recent-target",
                "compact": true,
                "min_score": 0.01,
                "limit": 5
            }),
        ),
    ] {
        let res = payload_of(&h.call(req_id, "search_field", args));
        assert_eq!(res["abstained"], false, "req #{req_id}: {res}");
        let items = res["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "req #{req_id}: {res}");
        assert_eq!(items[0]["id"], "recent-target", "req #{req_id}: {res}");
        let routes: Vec<&str> = items[0]["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["route"].as_str().unwrap())
            .collect();
        assert!(
            routes.contains(&"bm25"),
            "req #{req_id} must surface recent-target via pushed-down BM25: {routes:?}"
        );
        assert!(
            routes.contains(&"vector"),
            "req #{req_id} must surface recent-target via vector route: {routes:?}"
        );
    }

    // D. MCP boundary strictness: `get_topic_brief` rejects `as_of > i64::MAX`, and
    // `search_field` rejects blank `exclude_session_id`.
    let huge_as_of = h.call(
        210,
        "get_topic_brief",
        json!({"query": "omega_signal", "as_of": u64::MAX}),
    );
    assert_eq!(error_code(&huge_as_of), "invalid_params");

    let empty_ex = h.call(
        211,
        "search_field",
        json!({"query": "omega_signal", "exclude_session_id": "   "}),
    );
    assert_eq!(error_code(&empty_ex), "invalid_params");
}

#[test]
fn mcp_pass2_query_timeline_future_since_abstains_cleanly() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");
    seed_vault(&vault_path);

    let mut h = start(&vault_path, &socket);

    // Baseline: the seeded visible node matches when `since` is omitted.
    let baseline = payload_of(&h.call(
        2,
        "query_timeline",
        json!({"query": "alpha", "min_score": 0.01}),
    ));
    assert_eq!(baseline["abstained"], false, "{baseline}");
    assert!(
        baseline["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == "visible"),
        "expected visible node in baseline timeline: {baseline}"
    );

    // Future `since` with omitted `until` abstains cleanly (`isError: false`, `abstained: true`, `items: []`).
    let future_since = now_ms() + 86_400_000;
    let resp = h.call(
        3,
        "query_timeline",
        json!({"query": "alpha", "since": future_since}),
    );
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let payload = payload_of(&resp);
    assert_eq!(payload["abstained"], true, "{payload}");
    assert_eq!(payload["items"], json!([]), "{payload}");
    assert_eq!(payload["primary_count"], 0, "{payload}");
    assert_eq!(payload["neighbor_count"], 0, "{payload}");
    assert_eq!(payload["since"], future_since, "{payload}");
}

#[test]
fn mcp_core_progressive_disclosure_request_tools_and_recovery_hints() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");
    seed_vault(&vault_path);

    let mut daemon = Command::new(daemon_binary())
        .env("STET_VAULT_DB", &vault_path)
        .env(
            "STET_VAULT_KEY_HEX",
            "6161616161616161616161616161616161616161616161616161616161616161",
        )
        .env("STET_IPC_SOCKET", &socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet-vaultd");
    wait_for_socket(&socket);

    let mut child = Command::new(env!("CARGO_BIN_EXE_stet-mcp"))
        .args(["--advertise", "core"])
        .env("STET_IPC_SOCKET", &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet-mcp --advertise core");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut write_msg = |msg: &Value| {
        stdin
            .write_all((serde_json::to_string(msg).unwrap() + "\n").as_bytes())
            .unwrap();
        stdin.flush().unwrap();
    };
    let mut read_msg = || -> Value {
        let mut line = String::new();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "expected JSON-RPC line from stet-mcp");
        serde_json::from_str(&line).unwrap()
    };

    // 1. Initialize reports `listChanged: true` in core progressive mode.
    write_msg(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}
    }));
    let init = read_msg();
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);

    // 2. Initial `tools/list` advertises compact core tools + `request_tools` (9 tools, not 26).
    write_msg(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}));
    let list1 = read_msg();
    let names1: Vec<&str> = list1["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        names1.len(),
        9,
        "expected 8 core + request_tools: {names1:?}"
    );
    assert!(names1.contains(&"get_topic_brief"));
    assert!(names1.contains(&"request_tools"));
    assert!(!names1.contains(&"get_taste_profile"));
    assert!(!names1.contains(&"get_subconscious_inbox"));

    // 3. `request_tools` unlocks named toolsets and emits `notifications/tools/list_changed`.
    write_msg(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {"name": "request_tools", "arguments": {"toolsets": ["writing", "memome"]}}
    }));
    let notif = read_msg();
    assert_eq!(notif["method"], "notifications/tools/list_changed");
    let unlock_resp = read_msg();
    assert_eq!(unlock_resp["id"], 3);
    assert_eq!(unlock_resp["result"]["isError"], false);

    write_msg(&json!({"jsonrpc": "2.0", "id": 4, "method": "tools/list", "params": {}}));
    let list2 = read_msg();
    let names2: Vec<&str> = list2["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names2.contains(&"get_taste_profile"));
    assert!(names2.contains(&"get_subconscious_inbox"));
    assert!(names2.len() > names1.len());

    // 4. Structured Error-as-Input includes `hint` and `suggested_tool` alongside `code` & `message`.
    write_msg(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": {"name": "get_topic_brief", "arguments": {"query": "alpha", "slice_id": "invalid_slice"}}
    }));
    let err_resp = read_msg();
    assert_eq!(err_resp["result"]["isError"], true);
    let err_body: Value =
        serde_json::from_str(err_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(err_body["code"], "slice_unavailable");
    assert!(err_body["hint"].as_str().is_some_and(|h| !h.is_empty()));
    assert_eq!(err_body["suggested_tool"], "get_topic_brief");

    // 5. Progress-capable daemon call succeeds with `_meta.progressToken`.
    write_msg(&json!({
        "jsonrpc": "2.0", "id": 6, "method": "tools/call",
        "params": {
            "name": "get_topic_brief",
            "arguments": {"query": "alpha"},
            "_meta": {"progressToken": "pt-1"}
        }
    }));
    let brief_resp = read_msg();
    assert_eq!(brief_resp["id"], 6);
    assert_eq!(brief_resp["result"]["isError"], false);

    let _ = child.kill();
    let _ = child.wait();
    let _ = daemon.kill();
    let _ = daemon.wait();
}

#[test]
fn mcp_assistant_context_search_and_session_turns_stances_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");
    let now = now_ms();

    {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .expect("create v8 vault");
        let root = vault.root_actor().unwrap().pubkey;
        let neon = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet-ingest:gemini-4-neon-xhigh")
            .unwrap()
            .pubkey;
        let clf = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:deepseek-chat")
            .unwrap()
            .pubkey;

        vault
            .insert_node(NewNode {
                id: "u-open".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "Draft our outreach plan for the kernel benchmarks.".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({"session_id": "sess-mcp-dialogue", "turn_index": 0, "host": "antigravity", "provenance_role": "human"}).to_string(),
                ),
                created_at: now - 30_000,
            })
            .unwrap();
        vault
            .insert_node(NewNode {
                id: "a-context-draft".into(),
                kind: NodeKind::TurnAssistant,
                author_pubkey: neon.clone(),
                parent_id: None,
                span: None,
                content:
                    "MercurySplitKThread: publish a 12-tweet launch thread with kernel benchmarks."
                        .into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({
                        "session_id": "sess-mcp-dialogue",
                        "turn_index": 0,
                        "host": "antigravity",
                        "model": "gemini-4-neon-xhigh",
                        "provenance_role": "bot"
                    })
                    .to_string(),
                ),
                created_at: now - 25_000,
            })
            .unwrap();
        vault
            .update_local_meta("a-context-draft", json!({"context_only": true}))
            .unwrap();
        vault
            .insert_node(NewNode {
                id: "u-reject".into(),
                kind: NodeKind::TurnUser,
                author_pubkey: root.clone(),
                parent_id: None,
                span: None,
                content: "forget the tweet thread; just send the technical email".into(),
                visibility: Visibility::Public,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({"session_id": "sess-mcp-dialogue", "turn_index": 1, "host": "antigravity", "provenance_role": "human"}).to_string(),
                ),
                created_at: now - 20_000,
            })
            .unwrap();
        vault
            .insert_node(NewNode {
                id: "a-vo-secret".into(),
                kind: NodeKind::TurnAssistant,
                author_pubkey: neon,
                parent_id: None,
                span: None,
                content: "SECRET_MCP_MERCURY MercurySplitKThread vault only".into(),
                visibility: Visibility::VaultOnly,
                publish_after: None,
                heads: vec![],
                meta_json: Some(
                    json!({"session_id": "sess-mcp-dialogue", "turn_index": 1, "host": "antigravity", "provenance_role": "bot"}).to_string(),
                ),
                created_at: now - 15_000,
            })
            .unwrap();
        vault
            .update_local_meta("a-vo-secret", json!({"context_only": true}))
            .unwrap();

        vault
            .insert_arrow(NewArrow {
                id: "arr-reply-mcp".into(),
                source_id: "u-reject".into(),
                target_id: "a-context-draft".into(),
                role: ArrowRole::Causal,
                arrow_type: ArrowType::RepliesTo,
                author_pubkey: root,
                status: ArrowStatus::Canon,
                rationale: None,
                meta_json: None,
                valid_from: now - 20_000,
                valid_until: None,
                created_at: now - 20_000,
            })
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: "arr-prop-reject-mcp".into(),
                source_id: "u-reject".into(),
                target_id: "a-context-draft".into(),
                role: ArrowRole::Preference,
                arrow_type: ArrowType::Rejects,
                author_pubkey: clf,
                status: ArrowStatus::Proposed,
                rationale: Some("User dropped the tweet thread in favor of email.".into()),
                meta_json: Some(
                    json!({"stance_classifier": "llm", "stance": "reject", "confidence": 0.95, "model": "deepseek-chat"}).to_string(),
                ),
                valid_from: now - 20_000,
                valid_until: None,
                created_at: now - 20_000,
            })
            .unwrap();
        vault.close().unwrap();
    }

    let mut h = start(&vault_path, &socket);

    // 1. Invalid `include_assistant_context` type fails closed at MCP validator.
    let bad = h.call(
        1,
        "search_field",
        json!({"query": "MercurySplitKThread", "include_assistant_context": "yes"}),
    );
    assert_eq!(error_code(&bad), "invalid_params");

    // 2. Default `search_field` keeps `context_only` assistant quarantined.
    let def_search = payload_of(&h.call(
        2,
        "search_field",
        json!({"query": "MercurySplitKThread", "as_of": now, "min_score": 0.01, "compact": true}),
    ));
    assert!(def_search["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["id"] != "a-context-draft"));

    // 3. `search_field(include_assistant_context: true, compact: true)` retrieves it with `model`
    //    and `tentative_stance` while hiding `a-vo-secret`.
    let ctx_resp = h.call(
        3,
        "search_field",
        json!({
            "query": "MercurySplitKThread",
            "as_of": now,
            "include_assistant_context": true,
            "min_score": 0.01,
            "compact": true
        }),
    );
    assert!(!text_of(&ctx_resp).contains("SECRET_MCP_MERCURY"));
    let ctx_search = payload_of(&ctx_resp);
    let hit = ctx_search["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "a-context-draft")
        .expect("a-context-draft returned with include_assistant_context=true");
    assert_eq!(hit["model"], "gemini-4-neon-xhigh");
    assert_eq!(hit["tentative_stance"], "rejected");
    assert_eq!(hit["tentative_stance_peer_id"], "u-reject");
    assert_eq!(hit["tentative_stance_confidence"], 0.95);
    assert!(hit.get("human_stance").is_none());

    // 4. `get_session_turns(compact: true)` returns model + tentative stance on both turns and
    //    never leaks `a-vo-secret`.
    let sess_resp = h.call(
        4,
        "get_session_turns",
        json!({"session_id": "sess-mcp-dialogue", "compact": true, "dedup": true}),
    );
    assert!(!text_of(&sess_resp).contains("SECRET_MCP_MERCURY"));
    let sess = payload_of(&sess_resp);
    let turns = sess["nodes"].as_array().unwrap();
    assert_eq!(turns.len(), 3);
    let asst = turns.iter().find(|t| t["id"] == "a-context-draft").unwrap();
    let user = turns.iter().find(|t| t["id"] == "u-reject").unwrap();
    assert_eq!(asst["model"], "gemini-4-neon-xhigh");
    assert_eq!(asst["tentative_stance"], "rejected");
    assert_eq!(user["tentative_stance"], "rejected");
    assert_eq!(user["tentative_stance_peer_id"], "a-context-draft");

    // 5. `query_timeline` on LLM-only term retrieves the LLM turn + reacting user turn + stance.
    let tl_resp = h.call(
        5,
        "query_timeline",
        json!({"query": "MercurySplitKThread", "until": now, "min_score": 0.01}),
    );
    assert!(!text_of(&tl_resp).contains("SECRET_MCP_MERCURY"));
    let tl = payload_of(&tl_resp);
    let tl_items = tl["items"].as_array().unwrap();
    assert!(tl_items
        .iter()
        .any(|i| i["id"] == "a-context-draft" && i["tentative_stance"] == "rejected"));
    assert!(tl_items
        .iter()
        .any(|i| i["id"] == "u-reject" && i["tentative_stance"] == "rejected"));
}

#[test]
fn mcp_audit_epistemic_topology_detects_cycles_zombies_vortices_and_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    let vault_path = temp.path().join("vault.db");
    let socket = temp.path().join("vault.sock");

    {
        let vault = Vault::open_with_entropy(
            &vault_path,
            Key::from_bytes(KEY),
            RootEntropy::from_bytes(ENTROPY),
        )
        .expect("create v8 vault");
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet-mcp:audit-e2e")
            .unwrap()
            .pubkey;

        // Two biconnected human canon pillars (3 nodes each) + a Protected-Vortex between them,
        // plus a bot contradiction, a human supersedes wall capturing a zombie, and a vault_only node.
        for (id, label, author, vis) in [
            ("a0", "pillar A0", &root, Visibility::Public),
            ("a1", "pillar A1", &root, Visibility::Public),
            ("a2", "pillar A2", &root, Visibility::Public),
            ("b0", "pillar B0", &root, Visibility::Public),
            ("b1", "pillar B1", &root, Visibility::Public),
            ("b2", "pillar B2", &root, Visibility::Public),
            ("wall", "retired premise", &root, Visibility::Public),
            ("zomb", "orphaned corollary", &bot, Visibility::Public),
            (
                "vo_secret",
                "VAULT_ONLY_LEAK_MARKER",
                &root,
                Visibility::VaultOnly,
            ),
        ] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.clone(),
                    parent_id: None,
                    span: None,
                    content: label.into(),
                    visibility: vis,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        // Two-eyed triangles A and B.
        for (eid, u, v) in [
            ("ea01", "a0", "a1"),
            ("ea12", "a1", "a2"),
            ("ea20", "a2", "a0"),
            ("eb01", "b0", "b1"),
            ("eb12", "b1", "b2"),
            ("eb20", "b2", "b0"),
            ("ev_pos", "a0", "b0"),
        ] {
            vault
                .insert_arrow(NewArrow {
                    id: eid.into(),
                    source_id: u.into(),
                    target_id: v.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::Namespaced("stet:entails".into()),
                    author_pubkey: root.clone(),
                    status: ArrowStatus::Canon,
                    rationale: Some("canon entailment".into()),
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        // Protected-Vortex canon seam between A1 and B1.
        vault
            .insert_arrow(NewArrow {
                id: "ev_neg".into(),
                source_id: "a1".into(),
                target_id: "b1".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Contradicts,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("genuine core paradox".into()),
                meta_json: None,
                valid_from: 1_050,
                valid_until: None,
                created_at: 1_050,
            })
            .unwrap();
        // Noisy bot contradiction inside A.
        vault
            .insert_arrow(NewArrow {
                id: "ebot_bad".into(),
                source_id: "a0".into(),
                target_id: "a2".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Contradicts,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("spurious bot contradiction".into()),
                meta_json: None,
                valid_from: 1_100,
                valid_until: None,
                created_at: 1_100,
            })
            .unwrap();
        // Human supersedes retiring `wall` + zombie `zomb` hanging off `wall`.
        vault
            .insert_arrow(NewArrow {
                id: "esup".into(),
                source_id: "a2".into(),
                target_id: "wall".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supersedes,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("supersedes wall".into()),
                meta_json: None,
                valid_from: 1_200,
                valid_until: None,
                created_at: 1_200,
            })
            .unwrap();
        vault
            .insert_arrow(NewArrow {
                id: "ezomb".into(),
                source_id: "wall".into(),
                target_id: "zomb".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Supports,
                author_pubkey: bot.clone(),
                status: ArrowStatus::Proposed,
                rationale: Some("zombie link".into()),
                meta_json: None,
                valid_from: 1_210,
                valid_until: None,
                created_at: 1_210,
            })
            .unwrap();
        // Contradiction touching vault_only node (must NEVER leak).
        vault
            .insert_arrow(NewArrow {
                id: "evo_neg".into(),
                source_id: "vo_secret".into(),
                target_id: "a0".into(),
                role: ArrowRole::Associative,
                arrow_type: ArrowType::Contradicts,
                author_pubkey: root.clone(),
                status: ArrowStatus::Canon,
                rationale: Some("vault_only contradiction".into()),
                meta_json: None,
                valid_from: 1_220,
                valid_until: None,
                created_at: 1_220,
            })
            .unwrap();
        vault.close().unwrap();
    }

    let mut h = start(&vault_path, &socket);

    // 1. Valid read-only audit succeeds, detects Protected-Vortex + bot suspect + zombie,
    //    and leaks zero `vault_only` markers.
    let resp = h.call(1, "audit_epistemic_topology", json!({}));
    assert!(!text_of(&resp).contains("VAULT_ONLY_LEAK_MARKER"));
    assert!(!text_of(&resp).contains("vo_secret"));
    let body = payload_of(&resp);
    assert_eq!(body["read_only"], true);
    assert_eq!(body["slice_id"], "solo");
    assert_eq!(body["summary"]["two_eyed_core_count"], 6);
    assert_eq!(body["summary"]["scope_split_count"], 1);
    assert_eq!(body["scope_splits"][0]["seam_edge"]["edge_id"], "ev_neg");
    assert_eq!(body["summary"]["excised_suspect_count"], 1);
    assert_eq!(body["excised_suspects"][0]["edge_id"], "ebot_bad");
    assert_eq!(body["summary"]["zombies_captured_count"], 1);
    assert_eq!(
        body["aji_traces"][0]["captured_nodes"][0]["node_id"],
        "zomb"
    );
    assert_eq!(body["summary"]["spec_before"]["is_flat"], false);
    assert_eq!(body["summary"]["spec_after"]["is_flat"], true);

    // 2. Fail-closed parameter validation.
    let bad_slice = h.call(
        2,
        "audit_epistemic_topology",
        json!({"slice_id": "invalid_peer"}),
    );
    assert_eq!(error_code(&bad_slice), "slice_unavailable");

    let bad_len = h.call(3, "audit_epistemic_topology", json!({"max_cycle_len": 99}));
    assert_eq!(error_code(&bad_len), "invalid_params");

    let bad_key = h.call(4, "audit_epistemic_topology", json!({"unknown_flag": true}));
    assert_eq!(error_code(&bad_key), "invalid_params");
}
