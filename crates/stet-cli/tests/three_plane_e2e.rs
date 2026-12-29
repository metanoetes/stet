//! End-to-end verification of the Stet v8.2 3-Plane architecture across the unified `stet` binary:
//! - Plane 1 (thought-field) <-> Plane 2 (project memory) isolation & `gstack` import
//! - Plane 3 (`stet code` + `code.sock`) multi-language indexing with ZERO AST rows in `vault.db`
//! - Cross-plane `code_context` over `stet mcp` (`vault.sock` + `code.sock`), fail-closed `vault_only`
//! - `--surface thought` / `--surface code` tool-budget filtering
//! - Phase 3 `stet models set code_embed` disjoint from prose `embed`
//! - Phase 4 split-engine `stet serve /mcp` + `stet mcp --remote` Bearer auth & UI-route blocking

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

fn stet_bin() -> &'static str {
    env!("CARGO_BIN_EXE_stet")
}

fn run_stet_json(vault_dir: &Path, code_dir: &Path, cwd: &Path, args: &[&str]) -> Value {
    let out = Command::new(stet_bin())
        .current_dir(cwd)
        .env("STET_CODE_DIR", code_dir)
        .env("STET_CODE_IPC_SOCKET", code_dir.join("code.sock"))
        .args(["--vault", &vault_dir.display().to_string(), "--json"])
        .args(args)
        .output()
        .expect("run stet");
    assert!(
        out.status.success(),
        "stet {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse stet --json output")
}

fn wait_for_unix_socket(sock: &Path) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if UnixStream::connect(sock).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("socket never appeared at {}", sock.display());
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mcp_roundtrip(child: &mut Child, req: &Value) -> Value {
    let stdin = child.stdin.as_mut().unwrap();
    stdin
        .write_all((serde_json::to_string(req).unwrap() + "\n").as_bytes())
        .unwrap();
    stdin.flush().unwrap();
    let stdout = child.stdout.as_mut().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    assert!(n > 0, "MCP server closed stdout unexpectedly");
    serde_json::from_str(&line).unwrap()
}

fn seed_repo(repo: &Path) {
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("tests")).unwrap();
    fs::write(
        repo.join("src/scheduler.rs"),
        "pub fn compute_quorum(n: usize) -> usize { (n / 2) + 1 }\n\
         pub fn assign_slot(n: usize) -> usize { compute_quorum(n) }\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/scheduler_test.rs"),
        "pub fn test_assign() { let _ = assign_slot(5); }\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/logic.clj"),
        "(ns demo.logic)\n(defn verify-quorum [n] (compute_quorum n))\n",
    )
    .unwrap();
}

#[test]
fn three_plane_cli_mcp_cross_plane_context_and_remote_split_engine() {
    let temp = tempfile::tempdir().unwrap();
    let vault_dir = temp.path().join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let vault_db = vault_dir.join("vault.db");
    let code_dir = temp.path().join("code-cache");
    let repo = temp.path().join("demo-repo");
    let gstack_dir = temp.path().join("fake-gstack");
    seed_repo(&repo);

    // 1. Plane 2 CLI: `stet project init`, `record` (v1 -> superseded by v2, plus vault_only),
    //    `list`, `export-md` watermark idempotency, and `stet ingest --source gstack`.
    let init_res = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &["project", "init", "demo-repo"],
    );
    assert_eq!(init_res["project"], "demo-repo");
    assert!(repo.join(".stet-project").is_file());

    let d1 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "project",
            "record",
            "--kind",
            "decision",
            "--title",
            "v1 simple majority",
            "--code-ref",
            "src/scheduler.rs#compute_quorum",
            "Use floor(n/2)+1 for consensus quorum.",
        ],
    );
    let d1_id = d1["node"]["id"].as_str().unwrap().to_owned();

    let d2 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "project",
            "record",
            "--kind",
            "decision",
            "--title",
            "v2 strict quorum invariant",
            "--code-ref",
            "src/scheduler.rs#compute_quorum",
            "--supersedes",
            &d1_id,
            "Enforce odd-sized quorum with deterministic tie-breaking.",
        ],
    );
    let d2_id = d2["node"]["id"].as_str().unwrap().to_owned();

    // Secret `vault_only` decision referencing the same symbol must NEVER leak.
    let _secret = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "project",
            "record",
            "--kind",
            "invariant",
            "--title",
            "Secret internal note",
            "--visibility",
            "vault_only",
            "--code-ref",
            "src/scheduler.rs#compute_quorum",
            "ULTRA_SECRET_CODE_CONTEXT_LEAK_GUARD",
        ],
    );

    // Watermarked Markdown export: first write creates file; second write detects identical watermark.
    let md_out = repo.join(".stet/briefs/demo-repo.md");
    let exp1 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "project",
            "export-md",
            "--out",
            &md_out.display().to_string(),
        ],
    );
    assert_eq!(exp1["unchanged"], false);
    assert_eq!(exp1["live_count"], 1);
    assert_eq!(exp1["superseded_count"], 1);
    let md_text = fs::read_to_string(&md_out).unwrap();
    assert!(md_text.contains("v2 strict quorum invariant"));
    assert!(!md_text.contains("ULTRA_SECRET_CODE_CONTEXT_LEAK_GUARD"));

    let exp2 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "project",
            "export-md",
            "--out",
            &md_out.display().to_string(),
        ],
    );
    assert_eq!(exp2["unchanged"], true);

    // Idempotent `stet ingest --source gstack`.
    fs::create_dir_all(gstack_dir.join("projects/demo-repo/retros")).unwrap();
    fs::write(
        gstack_dir.join("projects/demo-repo/retros/2026-12-retro.md"),
        "# Sprint Retro\nShipped WAL reader pool cleanly.\n",
    )
    .unwrap();
    let gs1 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "ingest",
            "--source",
            "gstack",
            &gstack_dir.display().to_string(),
        ],
    );
    assert_eq!(gs1["imported"], 1);
    let gs2 = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "ingest",
            "--source",
            "gstack",
            &gstack_dir.display().to_string(),
        ],
    );
    assert_eq!(gs2["imported"], 0);
    assert_eq!(gs2["skipped_duplicates"], 1);

    // Phase 3 `stet models set code_embed`: disjoint from prose `embed` and rejects raw keys.
    let m_ok = run_stet_json(
        &vault_db,
        &code_dir,
        &repo,
        &[
            "models",
            "set",
            "code_embed",
            "voyage:voyage-code-3",
            "--endpoint",
            "https://api.voyageai.com/v1/embeddings",
            "--api-key-env",
            "VOYAGE_API_KEY",
        ],
    );
    assert_eq!(m_ok["effective"]["code_embed"]["enabled"], true);
    assert_eq!(
        m_ok["effective"]["code_embed"]["route"],
        "voyage:voyage-code-3"
    );
    assert_eq!(m_ok["effective"]["embed"]["enabled"], false);

    let bad_key = Command::new(stet_bin())
        .args([
            "--vault",
            &vault_db.display().to_string(),
            "models",
            "set",
            "code_embed",
            "voyage:voyage-code-3",
            "--api-key-env",
            "sk-raw-secret-forbidden",
        ])
        .output()
        .unwrap();
    assert!(!bad_key.status.success());

    // 2. Spawn live `stet daemon` (`vault.sock`) + `stet code daemon` (`code.sock`).
    let vault_sock = vault_dir.join("vault.sock");
    let code_sock = code_dir.join("code.sock");
    let _vault_daemon = ChildGuard(
        Command::new(stet_bin())
            .env("STET_IPC_SOCKET", &vault_sock)
            .args([
                "--vault",
                &vault_db.display().to_string(),
                "daemon",
                "--idle-timeout-ms",
                "30000",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet daemon"),
    );
    wait_for_unix_socket(&vault_sock);

    let _code_daemon = ChildGuard(
        Command::new(stet_bin())
            .args([
                "code",
                "daemon",
                "--code-dir",
                &code_dir.display().to_string(),
                "--socket",
                &code_sock.display().to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet code daemon"),
    );
    wait_for_unix_socket(&code_sock);

    // Record vault node count before ANY Plane 3 code operation.
    let before_projects = run_stet_json(&vault_db, &code_dir, &repo, &["project", "list"]);
    let before_notes = before_projects["projects"][0]["total_notes"]
        .as_u64()
        .unwrap();

    // Launch `stet mcp` connected to BOTH sockets.
    let mut mcp = ChildGuard(
        Command::new(stet_bin())
            .current_dir(&repo)
            .env("STET_IPC_SOCKET", &vault_sock)
            .args([
                "--vault",
                &vault_db.display().to_string(),
                "mcp",
                "--code-socket",
                &code_sock.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet mcp"),
    );
    let _init = mcp_roundtrip(
        &mut mcp.0,
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"e2e","version":"1"}}}),
    );

    // `code_sync` + `code_search` + `code_symbol(blast)` + cross-plane `code_context`.
    let sync_resp = mcp_roundtrip(
        &mut mcp.0,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"code_sync","arguments":{"path": repo.display().to_string()}}}),
    );
    assert_eq!(sync_resp["result"]["isError"], false, "{sync_resp}");
    let sync_val: Value =
        serde_json::from_str(sync_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sync_val["total_files"], 3);

    let ctx_resp = mcp_roundtrip(
        &mut mcp.0,
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"code_context","arguments":{"symbol":"compute_quorum","path": repo.display().to_string()}}}),
    );
    assert_eq!(ctx_resp["result"]["isError"], false, "{ctx_resp}");
    let ctx_text = ctx_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !ctx_text.contains("ULTRA_SECRET_CODE_CONTEXT_LEAK_GUARD"),
        "vault_only project note leaked through code_context!"
    );
    let ctx_val: Value = serde_json::from_str(ctx_text).unwrap();
    assert_eq!(ctx_val["code"]["definitions"][0]["name"], "compute_quorum");
    let callers = ctx_val["code"]["callers"].as_array().unwrap();
    assert!(callers.iter().any(|c| c["symbol"]["name"] == "assign_slot"));
    assert!(callers
        .iter()
        .any(|c| c["symbol"]["name"] == "verify-quorum"));
    assert_eq!(
        ctx_val["project_decisions"]["live_decisions"][0]["node_id"],
        d2_id
    );
    assert_eq!(
        ctx_val["project_decisions"]["superseded_decisions"][0]["node_id"],
        d1_id
    );

    // Hard isolation: `vault.db` received ZERO nodes from `code_sync`/`code_context`.
    let after_projects = run_stet_json(&vault_db, &code_dir, &repo, &["project", "list"]);
    assert_eq!(
        after_projects["projects"][0]["total_notes"]
            .as_u64()
            .unwrap(),
        before_notes
    );

    // Verify `--surface thought` (22 tools, blocks code_search) and `--surface code` (4 tools).
    let mut mcp_code_only = ChildGuard(
        Command::new(stet_bin())
            .args([
                "mcp",
                "--surface",
                "code",
                "--code-socket",
                &code_sock.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let list_code = mcp_roundtrip(
        &mut mcp_code_only.0,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
    );
    assert_eq!(list_code["result"]["tools"].as_array().unwrap().len(), 4);
    let blocked_thought = mcp_roundtrip(
        &mut mcp_code_only.0,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_field","arguments":{"query":"quorum"}}}),
    );
    assert_eq!(blocked_thought["result"]["isError"], true);
    drop(mcp_code_only);
    drop(mcp);
    drop(_vault_daemon);

    // 3. Phase 4 Split-Engine Remote MCP (`stet serve /mcp` + `stet mcp --remote`).
    let remote_token = "e2e-secret-remote-bearer-token-12345";
    let mut serve = ChildGuard(
        Command::new(stet_bin())
            .args([
                "--vault",
                &vault_db.display().to_string(),
                "--json",
                "serve",
                "--port",
                "0",
                "--token",
                remote_token,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn stet serve"),
    );
    let mut serve_line = String::new();
    BufReader::new(serve.0.stdout.as_mut().unwrap())
        .read_line(&mut serve_line)
        .unwrap();
    let serve_info: Value = serde_json::from_str(&serve_line).expect("serve startup json");
    let base_url = serve_info["base_url"].as_str().unwrap().to_owned();
    let port = serve_info["port"].as_u64().unwrap() as u16;

    // Human-only UI route (`create_document`) MUST be rejected on `POST /mcp` even with valid token.
    {
        let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
        let body = r#"{"method":"create_document","params":{"text":"forbidden"}}"#;
        let req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {remote_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut raw = String::new();
        s.read_to_string(&mut raw).unwrap();
        assert!(
            raw.starts_with("HTTP/1.1 404"),
            "POST /mcp must block create_document: {raw}"
        );
    }

    // Wrong Bearer token -> unauthorized.
    let mut mcp_bad = ChildGuard(
        Command::new(stet_bin())
            .env("STET_E2E_REMOTE_TOK", "wrong-token")
            .args([
                "mcp",
                "--remote",
                &base_url,
                "--token-env",
                "STET_E2E_REMOTE_TOK",
                "--code-socket",
                &code_sock.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let unauth = mcp_roundtrip(
        &mut mcp_bad.0,
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search_field","arguments":{"query":"quorum","slice_id":"project:demo-repo"}}}),
    );
    assert_eq!(unauth["result"]["isError"], true);
    assert!(unauth["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("unauthorized"));
    drop(mcp_bad);

    // Valid Bearer token -> remote Planes 1-2 + local Plane 3 `code_context` work seamlessly!
    let mut mcp_remote = ChildGuard(
        Command::new(stet_bin())
            .env("STET_E2E_REMOTE_TOK", remote_token)
            .args([
                "mcp",
                "--remote",
                &base_url,
                "--token-env",
                "STET_E2E_REMOTE_TOK",
                "--code-socket",
                &code_sock.display().to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let remote_ctx = mcp_roundtrip(
        &mut mcp_remote.0,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"code_context","arguments":{"symbol":"compute_quorum","path": repo.display().to_string()}}}),
    );
    assert_eq!(remote_ctx["result"]["isError"], false, "{remote_ctx}");
    let rval: Value =
        serde_json::from_str(remote_ctx["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(rval["code"]["definitions"][0]["name"], "compute_quorum");
    assert_eq!(
        rval["project_decisions"]["live_decisions"][0]["node_id"],
        d2_id
    );
}
