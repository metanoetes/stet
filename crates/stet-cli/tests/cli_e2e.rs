//! End-to-end integration tests for the unified `stet` Protocol Engine binary:
//! 1. Zero-config `0600` key auto-bootstrap, *Genesis Census v1* CLI commands, and Tier 3 privacy
//! 2. Two-user enzymatic Census reaction (`export` -> `census diff` -> `import --slice`) + Nostr
//!    event round-trip (`export --format nostr` -> `import --format nostr`)
//! 3. `stet ingest` (idempotent harness turns & Markdown documents) + `stet setup --target-dir`
//! 4. `stet daemon --idle-timeout-ms` + `stet mcp` over a real Unix socket + new daemon RPC methods
//! 5. `stet serve --port 0` localhost HTTP `/api/health`, `/`, and `POST /api/stet-v8` round-trip

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn stet_bin() -> &'static str {
    env!("CARGO_BIN_EXE_stet")
}

fn run_stet(vault_dir: &Path, args: &[&str]) -> Value {
    let vault_db = vault_dir.join("vault.db");
    let output = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(args)
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .output()
        .expect("execute stet");
    assert!(
        output.status.success(),
        "stet {:?} failed (status {:?}):\nstdout: {}\nstderr: {}",
        args,
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stet {:?} stdout was not valid JSON ({err}): {}",
            args,
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

#[test]
fn zero_config_bootstrap_census_cli_and_vault_only_privacy_gate() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("fresh-user");

    // First command on a nonexistent directory auto-creates `0700` dir, `0600` vault.key, and vault.db!
    let seeded = run_stet(&vault_dir, &["census", "seed"]);
    assert_eq!(seeded["seeded"], true);
    assert_eq!(seeded["total_prompts"], 30);
    assert_eq!(seeded["answered_count"], 0);

    let key_path = vault_dir.join("vault.key");
    assert!(
        key_path.is_file(),
        "vault.key auto-created on first command"
    );
    let key_mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(key_mode, 0o600, "vault.key must be 0600");

    // Vote by 1-based prompt index + option letter ("1" "A").
    let vote_out = run_stet(&vault_dir, &["census", "vote", "1", "A"]);
    assert_eq!(vote_out["mode"], "vote");
    assert_eq!(vote_out["node"]["visibility"], "staged");

    // Public statement on Prompt 2.
    let public_claim = "Spare sentences carry more weight than ornate hedging.";
    let state_out = run_stet(
        &vault_dir,
        &[
            "census",
            "state",
            "2",
            public_claim,
            "--visibility",
            "public",
        ],
    );
    assert_eq!(state_out["mode"], "state");
    assert_eq!(state_out["node"]["visibility"], "public");

    // Tier 3 Inner Chamber statement on Prompt 21 (defaults to `vault_only`!).
    let inner_secret = "PRIVATE_INNER_CHAMBER_SECRET_21_NEVER_EXPORT";
    let tier3_out = run_stet(&vault_dir, &["census", "state", "21", inner_secret]);
    assert_eq!(tier3_out["node"]["visibility"], "vault_only");

    let status = run_stet(&vault_dir, &["census", "status"]);
    assert_eq!(status["answered_count"], 3);

    // Public-only export includes Prompt 2's public claim, omits Prompt 1's staged vote,
    // and NEVER leaks Prompt 21's `vault_only` text.
    let pub_export = run_stet(&vault_dir, &["export"]);
    let pub_jsonl = pub_export["jsonl"].as_str().unwrap();
    assert!(pub_jsonl.contains(public_claim));
    assert!(!pub_jsonl.contains(inner_secret));

    // `--include-staged` includes Prompt 1's staged vote AND Prompt 2's public claim,
    // while STILL strictly excluding Prompt 21's `vault_only` text!
    let staged_export = run_stet(&vault_dir, &["export", "--include-staged"]);
    let staged_jsonl = staged_export["jsonl"].as_str().unwrap();
    assert!(staged_jsonl.contains(public_claim));
    assert!(staged_jsonl.contains(vote_out["node"]["id"].as_str().unwrap()));
    assert!(!staged_jsonl.contains(inner_secret));

    let credo_md = run_stet(&vault_dir, &["census", "credo", "--include-staged"]);
    assert_eq!(credo_md["included_prompts"], 2);
    assert!(credo_md["content"].as_str().unwrap().contains(public_claim));
    assert!(!credo_md["content"].as_str().unwrap().contains(inner_secret));
}

#[test]
fn two_user_census_diff_jsonl_import_and_nostr_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let alice_dir = dir.path().join("alice");
    let bob_dir = dir.path().join("bob");
    let charlie_dir = dir.path().join("charlie");

    // Alice answers Prompt 1 (prefers A), Prompt 2 (prefers B), Prompt 3 (fork), Prompt 11 (state).
    run_stet(
        &alice_dir,
        &["census", "vote", "1", "A", "--visibility", "public"],
    );
    run_stet(
        &alice_dir,
        &["census", "vote", "2", "B", "--visibility", "public"],
    );
    run_stet(
        &alice_dir,
        &[
            "census",
            "fork",
            "3",
            "Critique works best when paired with a concrete rewrite.",
            "--visibility",
            "public",
        ],
    );
    run_stet(
        &alice_dir,
        &[
            "census",
            "state",
            "11",
            "Alice: agency is choosing which incentive gradient you inhabit.",
            "--visibility",
            "public",
        ],
    );

    // Bob answers Prompt 1 (prefers A -> agreement!), Prompt 2 (prefers A -> competing divergence!),
    // Prompt 11 (state -> synthesis opportunity!).
    run_stet(
        &bob_dir,
        &["census", "vote", "1", "A", "--visibility", "public"],
    );
    run_stet(
        &bob_dir,
        &["census", "vote", "2", "A", "--visibility", "public"],
    );
    run_stet(
        &bob_dir,
        &[
            "census",
            "state",
            "11",
            "Bob: structures bend slowly until one person refuses to comply.",
            "--visibility",
            "public",
        ],
    );

    let alice_jsonl_path = dir.path().join("alice.stet.jsonl");
    run_stet(
        &alice_dir,
        &["export", "--out", alice_jsonl_path.to_str().unwrap()],
    );
    assert!(alice_jsonl_path.is_file());

    // Bob diffs against Alice's `.stet.jsonl`.
    let diff = run_stet(
        &bob_dir,
        &["census", "diff", alice_jsonl_path.to_str().unwrap()],
    );
    assert_eq!(diff["shared_answered_prompts"], 3);
    assert_eq!(diff["agreements"].as_array().unwrap().len(), 1);
    assert_eq!(diff["divergences"].as_array().unwrap().len(), 1);
    assert_eq!(diff["forks"].as_array().unwrap().len(), 1);
    assert_eq!(diff["synthesis_opportunities"].as_array().unwrap().len(), 1);

    // Bob imports Alice's `.stet.jsonl` under `--slice alice` (idempotent on second import).
    let imported = run_stet(
        &bob_dir,
        &[
            "import",
            alice_jsonl_path.to_str().unwrap(),
            "--slice",
            "alice",
        ],
    );
    assert_eq!(imported["slice_id"], "alice");
    assert!(imported["imported_nodes"].as_u64().unwrap() >= 4);

    let reimported = run_stet(
        &bob_dir,
        &[
            "import",
            alice_jsonl_path.to_str().unwrap(),
            "--slice",
            "alice",
        ],
    );
    assert_eq!(reimported["imported_nodes"], 0);
    assert!(reimported["skipped_duplicates"].as_u64().unwrap() >= 4);

    // Nostr NIP-01 round-trip: Alice exports Nostr events -> Charlie imports `--format nostr`.
    let nostr_path = dir.path().join("alice.nostr.json");
    run_stet(
        &alice_dir,
        &[
            "export",
            "--format",
            "nostr",
            "--out",
            nostr_path.to_str().unwrap(),
        ],
    );
    let nostr_imported = run_stet(
        &charlie_dir,
        &[
            "import",
            nostr_path.to_str().unwrap(),
            "--format",
            "nostr",
            "--slice",
            "alice-nostr",
        ],
    );
    assert_eq!(nostr_imported["slice_id"], "alice-nostr");
    assert!(nostr_imported["imported_nodes"].as_u64().unwrap() >= 4);
}

#[test]
fn ingest_turns_and_markdown_and_setup_host_configs_never_leak_keys() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("ingest-vault");

    // 1. Ingest a 2-turn harness session (NDJSON) and verify idempotence.
    let turns_path = dir.path().join("session.jsonl");
    fs::write(
        &turns_path,
        concat!(
            r#"{"session_id":"s-42","turn_index":0,"prompt":"How does RFC 8785 sort keys?","response":"By UTF-16 code units."}"#,
            "\n",
            r#"{"session_id":"s-42","turn_index":1,"prompt":"And BIP-340?","response":"64-byte Schnorr over x-only secp256k1."}"#,
            "\n"
        ),
    )
    .unwrap();

    let ing1 = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "turns",
            "--visibility",
            "public",
            turns_path.to_str().unwrap(),
        ],
    );
    assert_eq!(ing1["ingested_nodes"], 4);
    assert_eq!(ing1["ingested_arrows"], 3);

    let ing2 = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "turns",
            "--visibility",
            "public",
            turns_path.to_str().unwrap(),
        ],
    );
    assert_eq!(ing2["ingested_nodes"], 0);
    assert_eq!(ing2["skipped_duplicates"], 7);

    // 2. Ingest a Markdown essay file.
    let md_path = dir.path().join("essay.md");
    fs::write(
        &md_path,
        "# Enzymatic Protocols\n\nShared prompts bind isolated minds.\n\n```rust\nlet v = 1;\n```\n",
    )
    .unwrap();
    let md_ing = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            md_path.to_str().unwrap(),
        ],
    );
    assert_eq!(md_ing["ingested_nodes"], 4); // 1 doc + 3 blocks
    assert_eq!(md_ing["ingested_arrows"], 3);

    // Export verifies delegation for the `stet-ingest` derived bot was automatically minted!
    let exported = run_stet(&vault_dir, &["export"]);
    let jsonl = exported["jsonl"].as_str().unwrap();
    assert!(jsonl.contains("\"record\":\"delegation\""));
    assert!(jsonl.contains("\"label\":\"stet-ingest\""));

    // 3. `stet setup --target-dir` writes configs for all 5 hosts and NEVER embeds raw key hex!
    let setup_dir = dir.path().join("host-configs");
    let raw_key_hex = fs::read_to_string(vault_dir.join("vault.key"))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(raw_key_hex.len(), 64);

    let setup_out = run_stet(
        &vault_dir,
        &["setup", "--target-dir", setup_dir.to_str().unwrap()],
    );
    let hosts = setup_out["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 6);
    for h in hosts {
        let cfg_path = PathBuf::from(h["config_path"].as_str().unwrap());
        assert!(
            cfg_path.is_file(),
            "expected config file {}",
            cfg_path.display()
        );
        let text = fs::read_to_string(&cfg_path).unwrap();
        assert!(
            !text.contains(&raw_key_hex),
            "raw vault.key hex MUST NEVER appear in {}",
            cfg_path.display()
        );
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["mcpServers"]["stet"]["args"], json!(["mcp"]));
        assert!(parsed["mcpServers"]["stet"]["env"]["STET_VAULT_KEY_FILE"]
            .as_str()
            .unwrap()
            .ends_with("vault.key"));
    }
}

#[test]
fn unified_daemon_and_mcp_subcommands_speak_ipc_and_auto_shutdown_on_idle() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("daemon-vault");
    let vault_db = vault_dir.join("vault.db");
    let socket_path = vault_dir.join("vault.sock");

    // Seed one searchable public node first.
    run_stet(
        &vault_dir,
        &[
            "census",
            "state",
            "1",
            "Epistemic skin in the game falsifies brittle theories.",
            "--visibility",
            "public",
        ],
    );

    // Spawn `stet daemon --idle-timeout-ms 600`.
    let mut daemon = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args(["daemon", "--idle-timeout-ms", "600"])
        .env("STET_IPC_SOCKET", &socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet daemon");

    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if UnixStream::connect(&socket_path).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(socket_path.exists(), "daemon socket ready");

    // Direct IPC call to new Protocol v1 RPCs (`field_state` includes delegations/attestations,
    // `create_node`, `set_node_visibility`, `prune_node`).
    {
        let mut sock = UnixStream::connect(&socket_path).unwrap();
        let mut call_ipc = |id: u64, method: &str, params: Value| -> Value {
            let req = format!(
                "{}\n",
                json!({"id": id, "method": method, "params": params})
            );
            sock.write_all(req.as_bytes()).unwrap();
            sock.flush().unwrap();
            let mut reader = BufReader::new(&sock);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let resp: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(resp["ok"], true, "IPC {method} failed: {resp}");
            resp["value"].clone()
        };

        let created = call_ipc(
            1,
            "create_node",
            json!({"content": "Created over IPC", "visibility": "staged"}),
        );
        let nid = created["id"].as_str().unwrap().to_owned();
        let flipped = call_ipc(
            2,
            "set_node_visibility",
            json!({"node_id": nid, "visibility": "public"}),
        );
        assert_eq!(flipped["visibility"], "public");

        let pruned = call_ipc(3, "prune_node", json!({"node_id": nid}));
        assert!(pruned["attestation"]["id"].as_str().unwrap().len() == 64);

        let fs_val = call_ipc(4, "field_state", json!({}));
        assert!(fs_val["delegations"].is_array());
        assert_eq!(fs_val["attestations"].as_array().unwrap().len(), 1);
    }

    // Spawn `stet mcp` against the running daemon and invoke `search_field` over stdio!
    {
        let mut mcp = Command::new(stet_bin())
            .arg("--vault")
            .arg(&vault_db)
            .arg("mcp")
            .env("STET_IPC_SOCKET", &socket_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet mcp");

        let mut mcp_in = mcp.stdin.take().unwrap();
        let mut mcp_out = BufReader::new(mcp.stdout.take().unwrap());

        mcp_in
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\"}}\n",
            )
            .unwrap();
        mcp_in.flush().unwrap();
        let mut line = String::new();
        mcp_out.read_line(&mut line).unwrap();
        let init_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "stet-mcp");

        line.clear();
        mcp_in
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"search_field\",\"arguments\":{\"query\":\"falsifies\"}}}\n",
            )
            .unwrap();
        mcp_in.flush().unwrap();
        mcp_out.read_line(&mut line).unwrap();
        let search_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(search_resp["result"]["isError"], false);
        assert!(search_resp["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["node"]["content"]
                .as_str()
                .unwrap()
                .contains("falsifies")));

        drop(mcp_in);
        let status = mcp.wait().unwrap();
        assert!(status.success());
    }

    // Verify daemon exits 0 cleanly on `--idle-timeout-ms 600`!
    let wait_start = Instant::now();
    let exit_status = loop {
        if let Some(status) = daemon.try_wait().unwrap() {
            break status;
        }
        assert!(
            wait_start.elapsed() < Duration::from_secs(5),
            "stet daemon did not auto-shutdown after idle timeout"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(exit_status.success());
}

fn raw_http_call(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect stet serve");
    let payload = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
    }
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("Connection: close\r\n\r\n");
    req.push_str(payload);

    stream.write_all(req.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    let (head, resp_body) = resp.split_once("\r\n\r\n").expect("HTTP headers");
    let status_line = head.lines().next().unwrap();
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (code, resp_body.to_owned())
}

#[test]
fn stet_serve_ephemeral_port_auth_and_v8_http_rpc_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("serve-vault");
    let vault_db = vault_dir.join("vault.db");

    // Non-loopback bind without `--allow-remote` must fail closed.
    let bad_bind = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args(["serve", "--host", "0.0.0.0", "--port", "0", "--once"])
        .output()
        .unwrap();
    assert!(!bad_bind.status.success());

    // Launch `stet serve --port 0 --max-requests 4 --json` and parse bound port + ephemeral token!
    let mut server = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["serve", "--port", "0", "--max-requests", "4"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet serve");

    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    let mut banner = String::new();
    stdout.read_line(&mut banner).unwrap();
    let info: Value = serde_json::from_str(&banner).expect("JSON startup banner");
    let port = info["port"].as_u64().unwrap() as u16;
    let token = info["token"].as_str().unwrap();
    assert!(port > 0);
    assert!(!token.is_empty());

    // 1. Unauthenticated request returns 401 Unauthorized.
    let (code_unauth, _) = raw_http_call(port, "GET", "/api/health", None, None);
    assert_eq!(code_unauth, 401);

    // 2. Authenticated `GET /api/health` returns 200 + schema_version 8.
    let (code_health, health_body) = raw_http_call(port, "GET", "/api/health", Some(token), None);
    assert_eq!(code_health, 200);
    let health_json: Value = serde_json::from_str(&health_body).unwrap();
    assert_eq!(health_json["ok"], true);
    assert_eq!(health_json["value"]["schema_version"], 8);

    // 3. Authenticated `GET /` serves the standalone Stet Protocol Studio HTML app.
    let (code_html, html_body) = raw_http_call(port, "GET", "/", Some(token), None);
    assert_eq!(code_html, 200);
    assert!(html_body.contains("Stet Protocol Studio"));

    // 4. Authenticated `POST /api/stet-v8` executes `answer_census` over HTTP!
    let rpc_body = json!({
        "method": "answer_census",
        "params": {
            "prompt_id": "1",
            "mode": "vote",
            "target_option_id": "B",
            "preference": "prefers"
        }
    })
    .to_string();
    let (code_rpc, rpc_resp) =
        raw_http_call(port, "POST", "/api/stet-v8", Some(token), Some(&rpc_body));
    assert_eq!(code_rpc, 200);
    let rpc_json: Value = serde_json::from_str(&rpc_resp).unwrap();
    assert_eq!(rpc_json["ok"], true, "{rpc_json}");
    assert_eq!(rpc_json["value"]["mode"], "vote");

    let exit = server.wait().unwrap();
    assert!(exit.success());
}

#[test]
fn ingest_autowires_memes_compile_runs_sleep_alignment_and_setup_hooks_never_leak_keys() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("autowire-vault");

    let md_path = dir.path().join("notes.md");
    fs::write(
        &md_path,
        "# Field Notes\n\nLinking [[Epistemic Agency]] with #negative-space and #negative-spaces.\n",
    )
    .unwrap();

    let ing = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            md_path.to_str().unwrap(),
        ],
    );
    assert_eq!(ing["ingested_nodes"], 3); // 1 doc + 2 blocks (heading + paragraph)
    assert!(
        ing["autowired_memes"].as_u64().unwrap() >= 3,
        "expected wikilink + hashtags autowired: {ing}"
    );
    assert!(ing["autowired_arrows"].as_u64().unwrap() >= 3);

    let comp = run_stet(&vault_dir, &["compile", "--align"]);
    assert!(comp["scanned_nodes"].as_u64().unwrap() >= 2);
    assert!(
        !comp["alignment"]["aligned_pairs"]
            .as_array()
            .unwrap()
            .is_empty(),
        "plural hashtag #negative-spaces should fold onto #negative-space: {comp}"
    );

    let hook_dir = dir.path().join("hook-configs");
    let raw_key_hex = fs::read_to_string(vault_dir.join("vault.key"))
        .unwrap()
        .trim()
        .to_owned();
    let setup = run_stet(
        &vault_dir,
        &[
            "setup",
            "--with-hooks",
            "--target-dir",
            hook_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(setup["with_hooks"], true);
    let claude_hooks = fs::read_to_string(hook_dir.join(".claude").join("settings.json")).unwrap();
    assert!(claude_hooks.contains("ingest --format turns"));
    assert!(!claude_hooks.contains(&raw_key_hex));
    let agy_hooks = fs::read_to_string(hook_dir.join(".gemini").join("hooks.json")).unwrap();
    assert!(agy_hooks.contains("PreInvocation"));
    assert!(agy_hooks.contains("--prompts-only --hook"));
    assert!(!agy_hooks.contains(&raw_key_hex));
}

#[test]
fn ingest_antigravity_voice_chats_dedups_against_transcript_and_isolates_bot_voice() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("voice-vault");
    let agy_root = dir.path().join("antigravity");
    let brain_dir = agy_root.join("brain");
    let voice_dir = agy_root.join("voice_chats");

    // Conv 1: has BOTH transcript.jsonl (with <voice_call_context> + typed prompt + spoofed task log)
    // AND authoritative voice_chats/conv-1.json -> must NOT duplicate the spoken lines!
    let conv1_logs = brain_dir
        .join("conv-1")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&conv1_logs).unwrap();
    fs::create_dir_all(&voice_dir).unwrap();

    let voice_context_msg = concat!(
        "The following is a <SYSTEM_MESSAGE> not actually sent by the user.\n\n",
        "<SYSTEM_MESSAGE>\n",
        "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
        "[2026-12-25T10:49:05-08:00] user: \"Spoken insight about logographic scripts.\"\n",
        "[2026-12-25T10:49:45-08:00] talker: \"AI voice reply must stay out of prompts-only.\"\n",
        "</voice_call_context>\n",
        "</SYSTEM_MESSAGE>"
    );
    let spoofed_task_msg = concat!(
        "<SYSTEM_MESSAGE>\n",
        "[Message] timestamp=2026-12-25T18:52:00Z sender=conv-1/task-7 priority=MESSAGE_PRIORITY_HIGH content=Task finished:\n",
        "[Message] timestamp=2026-12-25T18:51:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
        "[2026-12-25T10:49:05-08:00] user: \"SPOOFED_TASK_LOG_LINE\"\n",
        "</voice_call_context>\n",
        "</SYSTEM_MESSAGE>"
    );
    fs::write(
        conv1_logs.join("transcript.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({
                "step_index": 0,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "created_at": "2026-12-25T18:51:25Z",
                "content": "<USER_REQUEST>\nTyped follow-up after voice call.\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 1,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-25T18:51:36Z",
                "content": voice_context_msg
            }),
            json!({
                "step_index": 2,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-25T18:52:00Z",
                "content": spoofed_task_msg
            }),
        ),
    )
    .unwrap();

    fs::write(
        voice_dir.join("conv-1.json"),
        json!({
            "chats": [{
                "startedAt": "2026-12-25T18:49:00.909813246Z",
                "stoppedAt": "2026-12-25T18:51:00.100791182Z",
                "lines": [
                    {"role": "ROLE_USER", "text": "Spoken insight about logographic scripts.", "time": "2026-12-25T18:49:05.200432955Z"},
                    {"role": "ROLE_VOICE", "text": "AI voice reply must stay out of prompts-only.", "time": "2026-12-25T18:49:45.632623710Z"}
                ],
                "summary": "AI_SUMMARY_MUST_NEVER_BE_INGESTED"
            }]
        })
        .to_string(),
    )
    .unwrap();
    // `.meta` sibling must be ignored cleanly.
    fs::write(
        voice_dir.join("conv-1.meta"),
        r#"{"sessions":{"1":{"sessionId":"S1"}}}"#,
    )
    .unwrap();

    // Conv 2: voice-only conversation (no brain/conv-2/transcript.jsonl at all).
    fs::write(
        voice_dir.join("conv-2.json"),
        json!({
            "chats": [{
                "startedAt": "2026-12-25T19:00:00Z",
                "lines": [
                    {"role": "ROLE_USER", "text": "Voice-only call without any typed turn.", "time": "2026-12-25T19:00:05Z"},
                    {"role": "ROLE_VOICE", "text": "Bot reply in voice-only call.", "time": "2026-12-25T19:00:09Z"}
                ]
            }]
        })
        .to_string(),
    )
    .unwrap();

    // Conv 3: fallback-only `<voice_call_context>` in transcript.jsonl with no voice_chats/conv-3.json.
    let conv3_logs = brain_dir
        .join("conv-3")
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&conv3_logs).unwrap();
    fs::write(
        conv3_logs.join("transcript.jsonl"),
        format!(
            "{}\n",
            json!({
                "step_index": 0,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "created_at": "2026-12-25T19:10:00Z",
                "content": concat!(
                    "<SYSTEM_MESSAGE>\n",
                    "[Message] timestamp=2026-12-25T19:10:00Z sender=system priority=MESSAGE_PRIORITY_LOW content=<voice_call_context>\n",
                    "[2026-12-25T11:09:30-08:00] user: \"Fallback spoken line from transcript only.\"\n",
                    "[2026-12-25T11:09:35-08:00] talker: \"Fallback bot talker reply.\"\n",
                    "</voice_call_context>\n",
                    "</SYSTEM_MESSAGE>"
                )
            })
        ),
    )
    .unwrap();

    // First backfill: expects exactly 4 human TurnUser nodes:
    //   1) conv-1 typed prompt
    //   2) conv-1 spoken line (from voice_chats/conv-1.json, NOT duplicated by transcript.jsonl)
    //   3) conv-2 voice-only spoken line
    //   4) conv-3 fallback spoken line
    let ing1 = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--source",
            "antigravity",
            "--prompts-only",
            "--visibility",
            "public",
            brain_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(ing1["ingested_nodes"], 4, "unexpected first ingest: {ing1}");

    // Export public JSONL to verify provenance, modality, and exclusion of AI voice/summary/spoofed logs.
    let exported = run_stet(&vault_dir, &["export"]);
    let jsonl = exported["jsonl"].as_str().unwrap();
    assert!(jsonl.contains("Typed follow-up after voice call."));
    assert!(jsonl.contains("Spoken insight about logographic scripts."));
    assert!(jsonl.contains("Voice-only call without any typed turn."));
    assert!(jsonl.contains("Fallback spoken line from transcript only."));
    assert!(jsonl.contains(r#""modality":"voice""#));
    assert!(jsonl.contains(r#""provenance_source":"voice_transcript""#));
    assert!(!jsonl.contains("AI voice reply must stay out of prompts-only."));
    assert!(!jsonl.contains("Bot reply in voice-only call."));
    assert!(!jsonl.contains("Fallback bot talker reply."));
    assert!(!jsonl.contains("AI_SUMMARY_MUST_NEVER_BE_INGESTED"));
    assert!(!jsonl.contains("SPOOFED_TASK_LOG_LINE"));

    // Idempotent second backfill ingests 0 new nodes and skips all 4 duplicates.
    let ing2 = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--source",
            "antigravity",
            "--prompts-only",
            "--visibility",
            "public",
            brain_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(ing2["ingested_nodes"], 0);
    assert_eq!(ing2["skipped_duplicates"], 4);

    // Appending a second voice chat to conv-1.json ingests ONLY the new utterance (+1 node).
    fs::write(
        voice_dir.join("conv-1.json"),
        json!({
            "chats": [
                {
                    "startedAt": "2026-12-25T18:49:00.909813246Z",
                    "lines": [
                        {"role": "ROLE_USER", "text": "Spoken insight about logographic scripts.", "time": "2026-12-25T18:49:05.200432955Z"},
                        {"role": "ROLE_VOICE", "text": "AI voice reply must stay out of prompts-only.", "time": "2026-12-25T18:49:45.632623710Z"}
                    ]
                },
                {
                    "startedAt": "2026-12-25T20:00:00Z",
                    "lines": [
                        {"role": "ROLE_USER", "text": "Second voice call in the same conversation.", "time": "2026-12-25T20:00:10Z"}
                    ]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let ing3 = run_stet(
        &vault_dir,
        &[
            "ingest",
            "--source",
            "antigravity",
            "--prompts-only",
            "--visibility",
            "public",
            brain_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(
        ing3["ingested_nodes"], 1,
        "appended call should add +1: {ing3}"
    );
    assert_eq!(ing3["skipped_duplicates"], 4);

    // Direct `--format turns` ingestion (without `--prompts-only`) of a `voice_chats/*.json` file
    // captures `ROLE_USER` as `human` (`voice_transcript`) and isolates `ROLE_VOICE` as `bot` (`stet-ingest`).
    let full_vault = dir.path().join("voice-full-vault");
    let full_ing = run_stet(
        &full_vault,
        &[
            "ingest",
            "--format",
            "turns",
            "--visibility",
            "public",
            voice_dir.join("conv-2.json").to_str().unwrap(),
        ],
    );
    assert_eq!(
        full_ing["ingested_nodes"], 2,
        "expected user + bot voice nodes: {full_ing}"
    );
    let full_export = run_stet(&full_vault, &["export"]);
    let full_jsonl = full_export["jsonl"].as_str().unwrap();
    assert!(full_jsonl.contains("Voice-only call without any typed turn."));
    assert!(full_jsonl.contains("Bot reply in voice-only call."));
    assert!(full_jsonl.contains(r#""label":"stet-ingest""#));
    assert!(full_jsonl.contains(r#""modality":"voice""#));
}

#[test]
fn eng_review_t2_live_daemon_cli_routing_and_t4_serve_concurrency_csrf() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("t2-vault");
    std::fs::create_dir_all(&vault_dir).unwrap();
    let vault_db = vault_dir.join("vault.db");
    let sock_path = vault_dir.join("vault.sock");

    // --- T2: Start live `stet daemon`, run `stet census` + `stet export` + `stet compile` + `stet backup`
    //         while daemon owns `vault.sock`, verifying single-writer RPC routing & zero lock contention.
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_stet"))
        .arg("--vault")
        .arg(&vault_db)
        .args(["daemon", "--idle-timeout-ms", "30000"])
        .env("STET_IPC_SOCKET", &sock_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet daemon");

    // Wait for socket to come online.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !sock_path.exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(sock_path.exists(), "daemon socket must become live");

    let seeded = run_stet(&vault_dir, &["census", "seed"]);
    assert_eq!(seeded["total_prompts"], 30);

    let voted = run_stet(
        &vault_dir,
        &["census", "vote", "1", "A", "--visibility", "public"],
    );
    assert_eq!(voted["code"], "T1.01");

    let exported = run_stet(&vault_dir, &["export", "--format", "jsonl"]);
    assert!(exported["record_count"].as_u64().unwrap_or(0) >= 1);

    let compiled = run_stet(&vault_dir, &["compile", "--align"]);
    assert!(compiled.get("scanned_nodes").is_some());

    let snap_path = dir.path().join("live-backup.db");
    let backed = run_stet(
        &vault_dir,
        &["backup", "--out", snap_path.to_str().unwrap()],
    );
    assert!(
        snap_path.exists(),
        "live daemon backup must write snapshot: {backed}"
    );

    // `stet restore` must fail closed while live `vault.sock` daemon is running.
    let restore_fail = Command::new(env!("CARGO_BIN_EXE_stet"))
        .args([
            "--vault",
            vault_dir.to_str().unwrap(),
            "restore",
            snap_path.to_str().unwrap(),
            "--overwrite",
        ])
        .output()
        .expect("run stet restore");
    assert!(
        !restore_fail.status.success(),
        "stet restore must refuse overwriting a live daemon vault"
    );

    let _ = daemon.kill();
    let _ = daemon.wait();

    // --- T4 / R10: `stet serve` concurrent worker pool (idle preconnect socket must not stall
    //               valid requests) + Origin/Content-Type CSRF rejection.
    let serve_vault = dir.path().join("t4-serve-vault");
    let mut serve = Command::new(env!("CARGO_BIN_EXE_stet"))
        .args([
            "--vault",
            serve_vault.to_str().unwrap(),
            "--json",
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--token",
            "test-csrf-token-1234",
            "--max-requests",
            "4",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stet serve");

    let stdout = serve.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let info: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    let port = info["port"].as_u64().unwrap() as u16;
    let addr = format!("127.0.0.1:{port}");

    // 1. Open an idle TCP preconnect socket and send NOTHING (would block single-threaded server for 2s-10s).
    let _idle_socket = TcpStream::connect(&addr).expect("connect idle preconnect socket");

    // 2. Immediately send a valid authenticated JSON POST concurrently — must return fast (<1s)!
    let t0 = Instant::now();
    let body = r#"{"method":"ping","params":{}}"#;
    let mut good = TcpStream::connect(&addr).expect("connect concurrent request");
    good.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    write!(
        good,
        "POST /api/stet-v8 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nCookie: stet_session=test-csrf-token-1234\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut good_resp = String::new();
    good.read_to_string(&mut good_resp).unwrap();
    let elapsed = t0.elapsed();
    assert!(
        good_resp.starts_with("HTTP/1.1 200 OK") && good_resp.contains(r#""pong":true"#),
        "concurrent ping failed: {good_resp}"
    );
    assert!(
        elapsed < Duration::from_millis(1200),
        "idle preconnect socket must NOT stall concurrent requests (took {elapsed:?})"
    );

    // 3. Cross-port Origin CSRF POST must be rejected with 403.
    let mut bad_origin = TcpStream::connect(&addr).unwrap();
    write!(
        bad_origin,
        "POST /api/stet-v8 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:9999\r\nContent-Type: application/json\r\nCookie: stet_session=test-csrf-token-1234\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut bad_origin_resp = String::new();
    bad_origin.read_to_string(&mut bad_origin_resp).unwrap();
    assert!(
        bad_origin_resp.starts_with("HTTP/1.1 403"),
        "cross-port Origin must be rejected 403, got: {bad_origin_resp}"
    );

    // 4. Non-JSON Content-Type CSRF POST must be rejected with 415.
    let mut bad_ct = TcpStream::connect(&addr).unwrap();
    write!(
        bad_ct,
        "POST /api/stet-v8 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: text/plain\r\nCookie: stet_session=test-csrf-token-1234\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut bad_ct_resp = String::new();
    bad_ct.read_to_string(&mut bad_ct_resp).unwrap();
    assert!(
        bad_ct_resp.starts_with("HTTP/1.1 415"),
        "text/plain Content-Type must be rejected 415, got: {bad_ct_resp}"
    );

    drop(_idle_socket);
    let status = serve
        .wait()
        .expect("stet serve exits cleanly after max-requests");
    assert!(status.success(), "stet serve exited non-zero: {status}");
}

#[test]
fn hook_fast_exit_skips_vault_on_followup_invocations_and_setup_writes_portable_skills() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();

    // 1. Antigravity follow-up PreInvocation (`invocationNum: 1`) must print `{}` and exit 0
    //    WITHOUT opening or creating a SQLCipher vault on disk.
    let impossible_vault = dir.path().join("must-never-be-created").join("vault.db");
    let mut child = Command::new(env!("CARGO_BIN_EXE_stet"))
        .arg("--vault")
        .arg(&impossible_vault)
        .args([
            "ingest",
            "--format",
            "turns",
            "--prompts-only",
            "--hook",
            "--source-ref",
            "antigravity",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stet ingest --hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            br#"{"hookEventName":"PreInvocation","invocationNum":1,"conversationId":"conv-fast","lastUserInput":"follow-up tool step"}"#,
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "follow-up PreInvocation must fast-exit 0: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    assert!(
        !impossible_vault.exists() && !impossible_vault.parent().unwrap().exists(),
        "fast-exit hook must never touch or create vault directory"
    );

    // 2. `stet setup --with-hooks --with-skills --advertise core` writes compact MCP args,
    //    Hermes hook config, and portable agentskills.io SKILL.md files with zero key leakage.
    let vault_dir = dir.path().join("setup-skills-vault");
    let target_dir = dir.path().join("host-skills");
    let report = run_stet(
        &vault_dir,
        &[
            "setup",
            "--with-hooks",
            "--with-skills",
            "--advertise",
            "core",
            "--target-dir",
            target_dir.to_str().unwrap(),
        ],
    );
    let raw_key_hex = fs::read_to_string(vault_dir.join("vault.key"))
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(report["with_hooks"], true);
    assert_eq!(report["with_skills"], true);
    assert_eq!(report["advertise"], "core");

    let codex_cfg: Value =
        serde_json::from_str(&fs::read_to_string(target_dir.join(".codex/mcp.json")).unwrap())
            .unwrap();
    assert_eq!(
        codex_cfg["mcpServers"]["stet"]["args"],
        json!(["mcp", "--advertise", "core"])
    );

    let hermes_hooks = fs::read_to_string(target_dir.join(".hermes/stet-hooks.json")).unwrap();
    assert!(hermes_hooks.contains("pre_llm_call"));
    assert!(!hermes_hooks.contains(&raw_key_hex));

    let codex_hooks: Value =
        serde_json::from_str(&fs::read_to_string(target_dir.join(".codex/hooks.json")).unwrap())
            .unwrap();
    let codex_ups_cmd = codex_hooks["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"]
        .as_str()
        .expect("Codex UserPromptSubmit hook command");
    assert!(codex_ups_cmd.contains("--prompts-only --hook --source-ref 'codex'"));
    assert!(!codex_ups_cmd.contains(&raw_key_hex));

    for rel in [
        ".gemini/skills/stet-topic-brief/SKILL.md",
        ".codex/skills/stet-project-memory/SKILL.md",
        ".claude/skills/stet-voice-edit/SKILL.md",
        ".hermes/skills/stet-memome-triage/SKILL.md",
    ] {
        let skill_path = target_dir.join(rel);
        assert!(skill_path.is_file(), "expected portable skill at {rel}");
        let body = fs::read_to_string(&skill_path).unwrap();
        assert!(body.starts_with("---\nname: stet-"), "{rel} frontmatter");
        assert!(!body.contains(&raw_key_hex), "{rel} must never leak key");
    }
}

#[test]
fn codex_sensor_stdin_and_user_prompt_submit_hook_bind_human_traced() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("codex-trace-vault");
    let vault_db = vault_dir.join("vault.db");

    // 1. Default sensor allowlist includes `codex`.
    let status_before = run_stet(&vault_dir, &["sensor", "--status"]);
    let allow = status_before["allowlisted_apps"]
        .as_array()
        .expect("allowlisted_apps array");
    assert!(
        allow.iter().any(|v| v.as_str() == Some("codex")),
        "default sensor allowlist must include codex: {allow:?}"
    );
    assert_eq!(status_before["staged_traces_pending"], 0);

    // 2. Stage a genuine typing burst for Codex (`com.openai.codex`) via `--backend stdin`.
    let mut sensor_jsonl = String::new();
    for i in 0..32u64 {
        sensor_jsonl.push_str(&format!(
            "{{\"t_us\":{},\"kind\":\"insert\",\"chars\":1,\"app\":\"com.openai.codex\"}}\n",
            1_000_000 + i * 85_000
        ));
    }
    sensor_jsonl.push_str(
        "{\"t_us\":4000000,\"kind\":\"delete\",\"chars\":2,\"app\":\"com.openai.codex\"}\n",
    );
    sensor_jsonl.push_str(
        "{\"t_us\":4200000,\"kind\":\"submit\",\"chars\":1,\"app\":\"com.openai.codex\"}\n",
    );

    let mut sensor_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["sensor", "--backend", "stdin"])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stet sensor --backend stdin");
    sensor_child
        .stdin
        .take()
        .unwrap()
        .write_all(sensor_jsonl.as_bytes())
        .unwrap();
    let sensor_out = sensor_child.wait_with_output().unwrap();
    assert!(
        sensor_out.status.success(),
        "stet sensor --backend stdin failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&sensor_out.stdout),
        String::from_utf8_lossy(&sensor_out.stderr)
    );
    let sensor_summary: Value = serde_json::from_slice(&sensor_out.stdout).unwrap();
    assert_eq!(sensor_summary["bursts_staged"], 1);
    assert_eq!(sensor_summary["outcomes"][0]["host_app"], "codex");

    // 3. Fire a native Codex `UserPromptSubmit` hook payload on stdin.
    let hook_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "01a2-codex-e2e-session",
        "turn_id": "01a2-codex-turn-1",
        "cwd": "/Users/example/stet",
        "model": "gpt-5.4",
        "permission_mode": "default",
        "transcript_path": null,
        "prompt": "Track Codex keystrokes cleanly without logging letters."
    })
    .to_string();
    let mut hook_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args([
            "ingest",
            "--format",
            "turns",
            "--prompts-only",
            "--hook",
            "--source-ref",
            "codex",
            "-",
        ])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stet ingest --hook");
    hook_child
        .stdin
        .take()
        .unwrap()
        .write_all(hook_payload.as_bytes())
        .unwrap();
    let hook_out = hook_child.wait_with_output().unwrap();
    assert!(
        hook_out.status.success(),
        "stet ingest --hook failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&hook_out.stdout),
        String::from_utf8_lossy(&hook_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&hook_out.stdout).trim(), "{}");

    // 4. Staged burst was consumed one-time and bound as `stet.trace.v1` on the Codex TurnUser node.
    let status_after = run_stet(&vault_dir, &["sensor", "--status"]);
    assert_eq!(status_after["staged_traces_pending"], 0);

    let cfg =
        stet_vault::v8::daemon::resolve_vault_runtime_config(Some(&vault_db), None, false).unwrap();
    let vault = stet_vault::v8::daemon::open_configured_vault(&cfg).unwrap();
    let nodes = vault.list_nodes().unwrap();
    assert_eq!(nodes.len(), 1, "expected 1 TurnUser node: {nodes:?}");
    assert_eq!(
        nodes[0].content,
        "Track Codex keystrokes cleanly without logging letters."
    );
    let meta: Value = serde_json::from_str(&nodes[0].meta_json).unwrap();
    assert_eq!(meta["host"], "codex");
    assert_eq!(meta["session_id"], "01a2-codex-e2e-session");
    assert_eq!(meta["trace"]["schema"], "stet.trace.v1");
    assert_eq!(meta["trace_modality"], "os_timing_sensor");
    assert_eq!(meta["trace_stats"]["host_app"], "codex");
    assert!(meta["trace_root_hash"]
        .as_str()
        .is_some_and(|h| h.len() == 64));
    vault.close().unwrap();

    // 5. Subagent UserPromptSubmit hook exits cleanly with `{}` and does not write a node.
    let subagent_payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "01a2-codex-subagent",
        "agent_id": "agent-sub-1",
        "prompt": "Subagent internal prompt"
    })
    .to_string();
    let mut sub_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args([
            "ingest",
            "--format",
            "turns",
            "--prompts-only",
            "--hook",
            "--source-ref",
            "codex",
            "-",
        ])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn stet ingest --hook for subagent");
    sub_child
        .stdin
        .take()
        .unwrap()
        .write_all(subagent_payload.as_bytes())
        .unwrap();
    let sub_out = sub_child.wait_with_output().unwrap();
    assert!(sub_out.status.success());
    assert_eq!(String::from_utf8_lossy(&sub_out.stdout).trim(), "{}");

    let vault_after = stet_vault::v8::daemon::open_configured_vault(&cfg).unwrap();
    assert_eq!(
        vault_after.list_nodes().unwrap().len(),
        1,
        "subagent UserPromptSubmit must not ingest a node"
    );
    vault_after.close().unwrap();
}

#[test]
fn l0_hardware_biometrics_prefer_keyup_persist_v8_bursts_and_support_cursor_hook() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("biometric-all-harnesses");
    let vault_db = vault_dir.join("vault.db");

    // 1. Stage a hardware keyDown+keyUp burst with rollover + stall gap on Terminal, PLUS a
    //    slightly newer timing-only PTY burst for Codex (simulating `stet sensor` + `stet wrap`
    //    running together). Hardware `l0_hardware` MUST win and clean up the sibling trace!
    let hw_jsonl = concat!(
        "{\"t_us\":1000000,\"kind\":\"insert\",\"chars\":1,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":1055000,\"kind\":\"insert\",\"chars\":1,\"app\":\"Terminal\",\"slot\":1}\n",
        "{\"t_us\":1080000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":1130000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"Terminal\",\"slot\":1}\n",
        "{\"t_us\":1220000,\"kind\":\"insert\",\"chars\":1,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":1295000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":2950000,\"kind\":\"insert\",\"chars\":1,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":3040000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"Terminal\",\"slot\":0}\n",
        "{\"t_us\":3100000,\"kind\":\"submit\",\"chars\":1,\"app\":\"Terminal\"}\n"
    );
    let mut hw_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["sensor", "--backend", "stdin"])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hardware stdin sensor");
    hw_child
        .stdin
        .take()
        .unwrap()
        .write_all(hw_jsonl.as_bytes())
        .unwrap();
    let hw_out = hw_child.wait_with_output().unwrap();
    assert!(
        hw_out.status.success(),
        "hardware stdin sensor failed: {} {}",
        String::from_utf8_lossy(&hw_out.stdout),
        String::from_utf8_lossy(&hw_out.stderr)
    );
    let hw_summary: Value = serde_json::from_slice(&hw_out.stdout).unwrap();
    assert_eq!(
        hw_summary["outcomes"][0]["biometrics"]["biometric_level"],
        "l0_hardware"
    );
    assert_eq!(hw_summary["outcomes"][0]["biometrics"]["rollover_count"], 1);

    // Timing-only sibling staged right after (like `stet wrap -- codex`).
    let pty_jsonl = concat!(
        "{\"t_us\":1000000,\"kind\":\"insert\",\"chars\":1,\"app\":\"codex\"}\n",
        "{\"t_us\":1090000,\"kind\":\"insert\",\"chars\":1,\"app\":\"codex\"}\n",
        "{\"t_us\":1180000,\"kind\":\"insert\",\"chars\":1,\"app\":\"codex\"}\n",
        "{\"t_us\":1270000,\"kind\":\"insert\",\"chars\":1,\"app\":\"codex\"}\n",
        "{\"t_us\":1350000,\"kind\":\"submit\",\"chars\":1,\"app\":\"codex\"}\n"
    );
    let mut pty_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["sensor", "--backend", "stdin"])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn timing-only stdin sensor");
    pty_child
        .stdin
        .take()
        .unwrap()
        .write_all(pty_jsonl.as_bytes())
        .unwrap();
    assert!(pty_child.wait_with_output().unwrap().status.success());

    assert_eq!(
        run_stet(&vault_dir, &["sensor", "--status"])["staged_traces_pending"],
        2
    );

    // 2. Fire Codex UserPromptSubmit hook -> hardware biometrics win AND sibling PTY row clears!
    let codex_hook = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "codex-bio-sess-1",
        "prompt": "Full hardware biometrics test."
    })
    .to_string();
    let mut hook_child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args([
            "ingest",
            "--format",
            "turns",
            "--prompts-only",
            "--hook",
            "--source-ref",
            "codex",
            "-",
        ])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codex hook");
    hook_child
        .stdin
        .take()
        .unwrap()
        .write_all(codex_hook.as_bytes())
        .unwrap();
    let hook_out = hook_child.wait_with_output().unwrap();
    assert!(hook_out.status.success());
    assert_eq!(String::from_utf8_lossy(&hook_out.stdout).trim(), "{}");
    assert_eq!(
        run_stet(&vault_dir, &["sensor", "--status"])["staged_traces_pending"],
        0,
        "consuming hardware trace must retire redundant sibling PTY trace"
    );

    // Verify signed TurnUser meta_json.trace_stats AND persisted v8_bursts via FrictionRequest!
    let cfg =
        stet_vault::v8::daemon::resolve_vault_runtime_config(Some(&vault_db), None, false).unwrap();
    let vault = stet_vault::v8::daemon::open_configured_vault(&cfg).unwrap();
    let nodes = vault.list_nodes().unwrap();
    assert_eq!(nodes.len(), 1);
    let turn_id = nodes[0].id.clone();
    let meta: Value = serde_json::from_str(&nodes[0].meta_json).unwrap();
    let ts = &meta["trace_stats"];
    assert_eq!(ts["has_keyup_biometrics"], true);
    assert_eq!(ts["biometric_level"], "l0_hardware");
    assert_eq!(ts["dwell"]["n"], 4);
    assert_eq!(ts["rollover_count"], 1);
    assert!(ts["flight"]["min_us"].as_i64().unwrap() < 0);
    assert_eq!(ts["stall_gaps"], 1);
    assert_eq!(ts["rhythm_breaks"], 1);

    let friction = vault
        .get_recent_friction_events(stet_vault::v8::FrictionRequest {
            doc_id: turn_id,
            limit: Some(10),
        })
        .unwrap();
    assert!(friction.available);
    assert_eq!(friction.events.len(), 1);
    assert_eq!(friction.events[0].snapshot["schema"], "stet.burst.v1");
    assert_eq!(
        friction.events[0].snapshot["biometric_level"],
        "l0_hardware"
    );
    assert_eq!(friction.events[0].snapshot["rollover_count"], 1);
    vault.close().unwrap();

    // 3. Cursor `beforeSubmitPrompt` hook + macOS bundle ID (`com.todesktop.230313mzl4w4u92`):
    //    must emit `{"continue":true}` and bind hardware biometrics cleanly!
    let cursor_hw = concat!(
        "{\"t_us\":5000000,\"kind\":\"insert\",\"chars\":1,\"app\":\"com.todesktop.230313mzl4w4u92\",\"slot\":0}\n",
        "{\"t_us\":5075000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"com.todesktop.230313mzl4w4u92\",\"slot\":0}\n",
        "{\"t_us\":5150000,\"kind\":\"insert\",\"chars\":1,\"app\":\"com.todesktop.230313mzl4w4u92\",\"slot\":0}\n",
        "{\"t_us\":5220000,\"kind\":\"key_up\",\"chars\":0,\"app\":\"com.todesktop.230313mzl4w4u92\",\"slot\":0}\n",
        "{\"t_us\":5300000,\"kind\":\"submit\",\"chars\":1,\"app\":\"com.todesktop.230313mzl4w4u92\"}\n"
    );
    let mut c_sensor = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["sensor", "--backend", "stdin"])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cursor stdin sensor");
    c_sensor
        .stdin
        .take()
        .unwrap()
        .write_all(cursor_hw.as_bytes())
        .unwrap();
    assert!(c_sensor.wait_with_output().unwrap().status.success());

    let cursor_hook = json!({
        "hook_event_name": "beforeSubmitPrompt",
        "conversation_id": "cursor-conv-99",
        "prompt": "Cursor biometric check"
    })
    .to_string();
    let mut c_hook = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .args([
            "ingest",
            "--format",
            "turns",
            "--prompts-only",
            "--hook",
            "--source-ref",
            "cursor",
            "-",
        ])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cursor hook");
    c_hook
        .stdin
        .take()
        .unwrap()
        .write_all(cursor_hook.as_bytes())
        .unwrap();
    let c_hook_out = c_hook.wait_with_output().unwrap();
    assert!(c_hook_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&c_hook_out.stdout).trim(),
        r#"{"continue":true}"#,
        "Cursor beforeSubmitPrompt hook MUST emit continue=true"
    );

    let vault2 = stet_vault::v8::daemon::open_configured_vault(&cfg).unwrap();
    let cursor_node = vault2
        .list_nodes()
        .unwrap()
        .into_iter()
        .find(|n| n.content == "Cursor biometric check")
        .expect("cursor turn_user node");
    let cmeta: Value = serde_json::from_str(&cursor_node.meta_json).unwrap();
    assert_eq!(cmeta["host"], "cursor");
    assert_eq!(cmeta["session_id"], "cursor-conv-99");
    assert_eq!(cmeta["trace_stats"]["biometric_level"], "l0_hardware");
    assert_eq!(cmeta["trace_stats"]["dwell"]["n"], 2);
    vault2.close().unwrap();
}

#[test]
fn cli_audit_epistemic_readonly_direct_and_slice_isolated() {
    use stet_vault::v8::{
        ArrowRole, ArrowStatus, ArrowType, AuthorRole, NewArrow, NewNode, NodeKind,
        ProjectNoteKind, RecordProjectNoteRequest, Visibility,
    };

    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("epistemic-cli-vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let vault_db = vault_dir.join("vault.db");

    // Seed an ephemeral SQLCipher vault with Plane 1 frustrated cycle + zombie and Plane 2 notes.
    let cfg =
        stet_vault::v8::daemon::resolve_vault_runtime_config(Some(&vault_db), None, true).unwrap();
    {
        let vault = stet_vault::v8::daemon::open_configured_vault(&cfg).unwrap();
        let root = vault.root_actor().unwrap().pubkey;
        let bot = vault
            .ensure_derived_actor(AuthorRole::Bot, "stet:cli-audit-bot")
            .unwrap()
            .pubkey;

        for (id, text, author) in [
            ("n0", "axiom alpha", &root),
            ("n1", "axiom beta", &root),
            ("n2", "axiom gamma", &root),
            ("old_w", "superseded wall", &root),
            ("z_leaf", "captured zombie", &bot),
        ] {
            vault
                .insert_node(NewNode {
                    id: id.into(),
                    kind: NodeKind::Meme,
                    author_pubkey: author.clone(),
                    parent_id: None,
                    span: None,
                    content: text.into(),
                    visibility: Visibility::Public,
                    publish_after: None,
                    heads: vec![],
                    meta_json: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        for (eid, u, v, rel, author, status) in [
            ("e01", "n0", "n1", "stet:entails", &root, ArrowStatus::Canon),
            ("e12", "n1", "n2", "stet:entails", &root, ArrowStatus::Canon),
            ("e20", "n2", "n0", "stet:entails", &root, ArrowStatus::Canon),
            (
                "ebad",
                "n0",
                "n1",
                "contradicts",
                &bot,
                ArrowStatus::Proposed,
            ),
            (
                "esup",
                "n0",
                "old_w",
                "supersedes",
                &root,
                ArrowStatus::Canon,
            ),
            (
                "ez",
                "old_w",
                "z_leaf",
                "supports",
                &bot,
                ArrowStatus::Proposed,
            ),
        ] {
            vault
                .insert_arrow(NewArrow {
                    id: eid.into(),
                    source_id: u.into(),
                    target_id: v.into(),
                    role: ArrowRole::Associative,
                    arrow_type: ArrowType::parse(rel).unwrap(),
                    author_pubkey: author.clone(),
                    status,
                    rationale: Some("e2e test".into()),
                    meta_json: None,
                    valid_from: 1_000,
                    valid_until: None,
                    created_at: 1_000,
                })
                .unwrap();
        }
        vault
            .record_project_note(RecordProjectNoteRequest {
                project: "demo".into(),
                note_kind: ProjectNoteKind::Invariant,
                title: Some("Demo Invariant".into()),
                content: "Project slice invariant stays isolated.".into(),
                code_refs: vec![],
                supersedes: vec![],
                contradicts: vec![],
                supports: vec![],
                tags: vec![],
                source_ref: None,
                visibility: Some(Visibility::Public),
                thought_field_visible: Some(false),
                as_human: true,
                model: None,
                created_at: Some(1_500),
            })
            .unwrap();
        vault.close().unwrap();
    }

    // 1. Run `stet --vault ... --json audit-epistemic` directly (OS-level read-only, no daemon).
    let report = run_stet(&vault_dir, &["audit-epistemic"]);
    assert_eq!(report["read_only"], true);
    assert_eq!(report["slice_id"], "solo");
    assert_eq!(report["summary"]["two_eyed_core_count"], 3);
    assert_eq!(report["summary"]["excised_suspect_count"], 1);
    assert_eq!(report["excised_suspects"][0]["edge_id"], "ebad");
    assert_eq!(report["summary"]["zombies_captured_count"], 1);
    assert_eq!(report["summary"]["spec_after"]["is_flat"], true);

    // 2. `--canon-only` excludes proposed bot contradiction -> flat before and after.
    let canon_only = run_stet(&vault_dir, &["audit-epistemic", "--canon-only"]);
    assert_eq!(canon_only["include_proposed"], false);
    assert_eq!(canon_only["summary"]["spec_before"]["is_flat"], true);
    assert_eq!(canon_only["summary"]["excised_suspect_count"], 0);

    // 3. `--slice project:demo` isolates Plane 2 cleanly.
    let proj = run_stet(&vault_dir, &["audit-epistemic", "--slice", "project:demo"]);
    assert_eq!(proj["slice_id"], "project:demo");
    assert_eq!(proj["summary"]["node_count"], 1);
    assert_eq!(proj["summary"]["spec_before"]["is_flat"], true);

    // 4. Unknown flag fails closed with non-zero exit status.
    let bad = Command::new(env!("CARGO_BIN_EXE_stet"))
        .args([
            "--vault",
            vault_dir.to_str().unwrap(),
            "audit-epistemic",
            "--bogus",
        ])
        .output()
        .expect("run stet audit-epistemic --bogus");
    assert!(!bad.status.success());
}
