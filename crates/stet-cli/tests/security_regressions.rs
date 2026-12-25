//! Deterministic CLI integration regression tests covering security fixes across
//! `stet serve`, `web_ui.html`, `stet ingest`, `stet setup`, and `stet wrap`:
//! 1. `serve_blocks_dns_rebinding_cross_origin_and_non_json_csrf`
//! 2. `ingest_markdown_non_credo_does_not_recurse_and_external_uses_proxy_sim`
//! 3. `setup_refuses_jsonc_and_preserves_existing_stop_hooks_with_single_quoted_paths`
//! 4. `wrap_pty_blocks_multiline_unbracketed_paste_with_trailing_cr_from_staging` (Unix PTY)

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use serde_json::{json, Value};
use stet_vault::store::Key;
use stet_vault::v8::{AuthorRole, Vault};

fn stet_bin() -> &'static str {
    env!("CARGO_BIN_EXE_stet")
}

/// RAII child process guard that always kills and reaps the spawned process even on assertion
/// failure or panic unwind.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn as_mut(&mut self) -> &mut Child {
        self.child.as_mut().expect("child still owned")
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn run_stet_raw(vault_dir: &Path, args: &[&str], home_override: Option<&Path>) -> Output {
    let vault_db = vault_dir.join("vault.db");
    let mut cmd = Command::new(stet_bin());
    cmd.arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(args)
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET");
    if let Some(home) = home_override {
        cmd.env("HOME", home);
    }
    cmd.output().expect("execute stet")
}

fn run_stet_json(vault_dir: &Path, args: &[&str]) -> Value {
    let output = run_stet_raw(vault_dir, args, None);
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

fn raw_http_exchange(port: u16, raw_req: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to stet serve");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");
    stream
        .write_all(raw_req.as_bytes())
        .expect("write raw HTTP request");
    stream.flush().expect("flush raw HTTP request");

    let mut resp = String::new();
    stream
        .read_to_string(&mut resp)
        .expect("read raw HTTP response");
    let (head, body) = resp
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {resp:?}"));
    let status_line = head.lines().next().expect("HTTP status line");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("missing status code in `{status_line}`"))
        .parse()
        .unwrap_or_else(|err| panic!("invalid status code in `{status_line}`: {err}"));
    (code, head.to_owned(), body.to_owned())
}

fn extract_js_function<'a>(html: &'a str, signature: &str) -> &'a str {
    let start = html
        .find(signature)
        .unwrap_or_else(|| panic!("missing JS function `{signature}` in web_ui.html"));
    let rest = &html[start..];
    let end = rest
        .find("\n}\n")
        .unwrap_or_else(|| panic!("unterminated JS function `{signature}` in web_ui.html"));
    &rest[..end + 2]
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[test]
fn serve_blocks_dns_rebinding_cross_origin_and_non_json_csrf() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("serve-sec-vault");
    let vault_db = vault_dir.join("vault.db");

    let child = Command::new(stet_bin())
        .arg("--vault")
        .arg(&vault_db)
        .arg("--json")
        .args(["serve", "--port", "0"])
        .env_remove("STET_VAULT_DB")
        .env_remove("STET_VAULT_KEY_HEX")
        .env_remove("STET_VAULT_KEY_FILE")
        .env_remove("STET_IPC_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn stet serve");
    let mut server = ChildGuard::new(child);

    let stdout = server.as_mut().stdout.take().expect("stet serve stdout");
    let mut stdout_reader = BufReader::new(stdout);
    let mut banner = String::new();
    let n = stdout_reader
        .read_line(&mut banner)
        .expect("read serve startup banner");
    assert!(n > 0, "stet serve exited before printing startup banner");

    let info: Value = serde_json::from_str(&banner)
        .unwrap_or_else(|err| panic!("invalid startup banner JSON ({err}): {banner}"));
    let port = info["port"].as_u64().expect("bound port") as u16;
    let token = info["token"].as_str().expect("ephemeral token").to_owned();
    assert!(port > 0, "expected ephemeral port > 0");
    assert!(!token.is_empty(), "expected non-empty bearer token");

    // 1. DNS rebinding: non-loopback `Host` header must be rejected with 403 Forbidden (both
    //    unauthenticated and even with a valid Bearer token).
    let (code_host_unauth, _, body_host_unauth) = raw_http_exchange(
        port,
        "GET / HTTP/1.1\r\n\
         Host: attacker.example:12345\r\n\
         Connection: close\r\n\r\n",
    );
    assert_eq!(
        code_host_unauth, 403,
        "non-loopback Host must return 403 Forbidden: {body_host_unauth}"
    );
    let host_err: Value = serde_json::from_str(&body_host_unauth).unwrap();
    assert_eq!(host_err["ok"], false);
    assert_eq!(host_err["error"]["code"], "forbidden_host");

    let (code_host_auth, _, body_host_auth) = raw_http_exchange(
        port,
        &format!(
            "GET / HTTP/1.1\r\n\
             Host: attacker.example:12345\r\n\
             Authorization: Bearer {token}\r\n\
             Connection: close\r\n\r\n"
        ),
    );
    assert_eq!(
        code_host_auth, 403,
        "non-loopback Host must still return 403 even with valid Bearer token: {body_host_auth}"
    );

    let rpc_body = r#"{"method":"field_state"}"#;

    // 2. Simple-request CSRF (`Content-Type: text/plain`) must return 415 Unsupported Media Type.
    let (code_ct, _, body_ct) = raw_http_exchange(
        port,
        &format!(
            "POST /api/stet-v8 HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {token}\r\n\
             Content-Type: text/plain\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {rpc_body}",
            rpc_body.len()
        ),
    );
    assert_eq!(
        code_ct, 415,
        "text/plain POST /api/stet-v8 must return 415 Unsupported Media Type: {body_ct}"
    );
    let ct_err: Value = serde_json::from_str(&body_ct).unwrap();
    assert_eq!(ct_err["error"]["code"], "unsupported_media_type");

    // 3. Cross-origin (wrong localhost port) `Origin` must return 403 Forbidden.
    let wrong_port = if port == 9999 { 9998 } else { 9999 };
    let (code_origin, _, body_origin) = raw_http_exchange(
        port,
        &format!(
            "POST /api/stet-v8 HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {token}\r\n\
             Content-Type: application/json\r\n\
             Origin: http://127.0.0.1:{wrong_port}\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {rpc_body}",
            rpc_body.len()
        ),
    );
    assert_eq!(
        code_origin, 403,
        "wrong-port loopback Origin must return 403 Forbidden: {body_origin}"
    );
    let origin_err: Value = serde_json::from_str(&body_origin).unwrap();
    assert_eq!(origin_err["error"]["code"], "forbidden_origin");

    // 4. `Sec-Fetch-Site: cross-site` must return 403 Forbidden.
    let (code_sfs, _, body_sfs) = raw_http_exchange(
        port,
        &format!(
            "POST /api/stet-v8 HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {token}\r\n\
             Content-Type: application/json\r\n\
             Sec-Fetch-Site: cross-site\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {rpc_body}",
            rpc_body.len()
        ),
    );
    assert_eq!(
        code_sfs, 403,
        "Sec-Fetch-Site: cross-site must return 403 Forbidden: {body_sfs}"
    );
    let sfs_err: Value = serde_json::from_str(&body_sfs).unwrap();
    assert_eq!(sfs_err["error"]["code"], "forbidden_origin");

    // 5. Valid same-origin JSON request returns 200 OK with `"ok": true`.
    let (code_ok, _, body_ok) = raw_http_exchange(
        port,
        &format!(
            "POST /api/stet-v8 HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {token}\r\n\
             Content-Type: application/json\r\n\
             Origin: http://127.0.0.1:{port}\r\n\
             Sec-Fetch-Site: same-origin\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {rpc_body}",
            rpc_body.len()
        ),
    );
    assert_eq!(
        code_ok, 200,
        "matching same-origin application/json POST must succeed: {body_ok}"
    );
    let ok_json: Value = serde_json::from_str(&body_ok).unwrap();
    assert_eq!(ok_json["ok"], true, "expected ok:true response: {ok_json}");

    // 6. `GET /` with valid loopback Host serves hardened `web_ui.html`.
    let (code_html, head_html, raw_html) = raw_http_exchange(
        port,
        &format!(
            "GET / HTTP/1.1\r\n\
             Host: 127.0.0.1:{port}\r\n\
             Authorization: Bearer {token}\r\n\
             Connection: close\r\n\r\n"
        ),
    );
    assert_eq!(code_html, 200, "GET / with valid Host must return 200 OK");
    assert!(
        head_html.contains("SameSite=Strict") && head_html.contains("HttpOnly"),
        "expected HttpOnly SameSite=Strict session cookie in headers: {head_html}"
    );
    assert!(
        head_html.contains("X-Content-Type-Options: nosniff"),
        "expected nosniff header: {head_html}"
    );

    let html = raw_html.replace("\r\n", "\n");
    assert!(html.contains("Stet Protocol Studio"));

    // Thread and census buttons must use `data-thread-id` / `data-vote-prompt` delegated listeners
    // with ZERO dynamic `onclick="..."` template interpolation.
    assert!(
        html.contains("data-thread-id=\"${esc(tid)}\""),
        "thread buttons must use data-thread-id"
    );
    assert!(
        html.contains("data-vote-prompt=\"${esc(p.prompt_id)}\""),
        "census vote buttons must use data-vote-prompt"
    );
    assert!(
        html.contains("button[data-thread-id]") && html.contains("button[data-vote-prompt]"),
        "delegated click listeners for data-thread-id and data-vote-prompt must be wired"
    );
    assert!(
        !html.contains("onclick=\"vote(") && !html.contains("onclick=\"activeThreadId"),
        "dynamic inline onclick handlers must not appear on thread or census buttons"
    );
    for line in html.lines() {
        if line.contains("onclick=") {
            assert!(
                !line.contains("${"),
                "found dynamic interpolation inside onclick attribute: {line}"
            );
        }
    }

    // `shootPrompt` must link thread replies via `create_arrow`, not `parent_id:` inside `create_node`.
    let shoot_fn = extract_js_function(&html, "async function shootPrompt()");
    assert!(
        shoot_fn.contains("rpc('create_node'"),
        "shootPrompt must call create_node: {shoot_fn}"
    );
    assert!(
        shoot_fn.contains("rpc('create_arrow'"),
        "shootPrompt must link replies via create_arrow: {shoot_fn}"
    );
    assert!(
        !shoot_fn.contains("parent_id:"),
        "shootPrompt must NOT pass parent_id inside create_node: {shoot_fn}"
    );
    assert!(
        !shoot_fn.contains("relation_type:"),
        "shootPrompt must NOT pass relation_type inside create_node: {shoot_fn}"
    );

    // `vote` must NOT hardcode `visibility: 'public'` (so Tier 3 Inner Chamber defaults to `vault_only`).
    let vote_fn = extract_js_function(&html, "async function vote(");
    assert!(
        vote_fn.contains("rpc('answer_census'"),
        "vote must invoke answer_census: {vote_fn}"
    );
    assert!(
        !vote_fn.contains("visibility"),
        "vote must NOT hardcode visibility: {vote_fn}"
    );

    // `esc` must escape single quotes (`&#39;`) alongside `&`, `<`, `>`, and `"`.
    let esc_fn = extract_js_function(&html, "function esc(s)");
    assert!(
        esc_fn.contains("&#39;")
            && esc_fn.contains("&quot;")
            && esc_fn.contains("&amp;")
            && esc_fn.contains("&lt;")
            && esc_fn.contains("&gt;"),
        "esc must escape single quotes and HTML metacharacters: {esc_fn}"
    );

    drop(stdout_reader);
    server.kill_and_wait();
}

#[test]
fn ingest_markdown_non_credo_does_not_recurse_and_external_uses_proxy_sim() {
    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("ingest-sec-vault");
    let vault_db = vault_dir.join("vault.db");

    // 1. Non-Credo Markdown containing a small Mermaid flowchart block exits 0 and ingests as
    //    regular Markdown (no stack overflow / infinite recursion).
    let non_credo_md = dir.path().join("non_credo_flowchart.md");
    fs::write(
        &non_credo_md,
        "# Architecture Sketch\n\n```mermaid\nflowchart TD\nA --> B\n```\n",
    )
    .unwrap();
    let non_credo_out = run_stet_json(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            non_credo_md.to_str().unwrap(),
        ],
    );
    assert_eq!(non_credo_out["format"], "markdown");
    assert!(
        non_credo_out["ingested_nodes"].as_u64().unwrap() >= 2,
        "expected non-Credo Mermaid Markdown to ingest cleanly: {non_credo_out}"
    );

    // Also test a comment-only Mermaid flowchart block where `extract_mermaid_flowchart_block`
    // matches `Some(...)` while `parse_mermaid_credo` returns `None` (the exact case that
    // previously caused unbounded recursion in `ingest_markdown_doc`).
    let empty_mermaid_md = dir.path().join("empty_flowchart.md");
    fs::write(
        &empty_mermaid_md,
        "# Empty Diagram\n\n```mermaid\nflowchart TD\n%% placeholder comment only\n```\n",
    )
    .unwrap();
    let empty_mermaid_out = run_stet_json(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            empty_mermaid_md.to_str().unwrap(),
        ],
    );
    assert_eq!(empty_mermaid_out["format"], "markdown");
    assert!(
        empty_mermaid_out["ingested_nodes"].as_u64().unwrap() >= 2,
        "expected unparseable Mermaid flowchart to fall through without recursion: {empty_mermaid_out}"
    );

    // 2. External provenance via YAML frontmatter (`provenance: external`) AND inline external
    //    quote attribution (`— Laozi, Daode Jing 38`) must be signed by a derived `ProxySim`
    //    actor, NEVER by the human root pubkey.
    let external_md = dir.path().join("seneca_external.md");
    fs::write(
        &external_md,
        "---\n\
         title: On the Shortness of Life\n\
         provenance: external\n\
         author: Seneca\n\
         ---\n\n\
         # On the Shortness of Life\n\n\
         It is not that we have a short time to live, but that we waste a lot of it.\n",
    )
    .unwrap();
    let ext_out = run_stet_json(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            external_md.to_str().unwrap(),
        ],
    );
    let ext_doc_id = ext_out["root_node_ids"][0]
        .as_str()
        .expect("external doc root node id")
        .to_owned();

    let mixed_md = dir.path().join("mixed_inline_external.md");
    fs::write(
        &mixed_md,
        "---\n\
         title: Notes on Virtue\n\
         provenance: human\n\
         author: Peter Wei\n\
         ---\n\n\
         # Notes on Virtue\n\n\
         > Superior virtue is not conscious of itself as virtue.\n\
         > — Laozi, Daode Jing 38\n",
    )
    .unwrap();
    let _mixed_out = run_stet_json(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "markdown",
            "--visibility",
            "public",
            mixed_md.to_str().unwrap(),
        ],
    );

    // 3. Non-ASCII ISO-8601-like timestamps in `stet ingest --format turns` must never panic on
    //    UTF-8 byte slicing.
    let utf8_turns = dir.path().join("utf8_timestamps.jsonl");
    fs::write(
        &utf8_turns,
        concat!(
            r#"{"session_id":"utf8-ts","turn_index":0,"prompt":"Non-ASCII year prefix timestamp check","timestamp":"éé-12-25T00:00:00Z"}"#,
            "\n",
            r#"{"session_id":"utf8-ts","turn_index":1,"prompt":"Non-ASCII timezone offset timestamp check","created_at":"2026-12-25T12:00:00+0é:00"}"#,
            "\n",
            r#"{"session_id":"utf8-ts","turn_index":2,"prompt":"Fullwidth digits timestamp check","timestamp":"２０２６-12-25T00:00:00Z"}"#,
            "\n"
        ),
    )
    .unwrap();
    let turns_out = run_stet_json(
        &vault_dir,
        &[
            "ingest",
            "--format",
            "turns",
            "--visibility",
            "public",
            utf8_turns.to_str().unwrap(),
        ],
    );
    assert_eq!(
        turns_out["ingested_nodes"], 3,
        "all turns with non-ASCII timestamps must ingest without panicking: {turns_out}"
    );

    // Open the vault directly and verify external-provenance actor keys and roles.
    let key_hex = fs::read_to_string(vault_dir.join("vault.key"))
        .expect("read vault.key")
        .trim()
        .to_owned();
    let vault = Vault::open(&vault_db, Key::from_hex(&key_hex).unwrap()).expect("open vault");
    let root = vault.root_actor().expect("root actor");

    let ext_doc = vault
        .node(&ext_doc_id)
        .unwrap()
        .expect("external doc node present");
    assert_ne!(
        ext_doc.author_pubkey, root.pubkey,
        "external provenance doc must NOT use human root pubkey"
    );
    assert_eq!(ext_doc.author_role, AuthorRole::ProxySim);
    let ext_actor = vault
        .actor(&ext_doc.author_pubkey)
        .unwrap()
        .expect("external actor row");
    assert_eq!(ext_actor.author_role, AuthorRole::ProxySim);
    assert_eq!(ext_actor.display_name.as_deref(), Some("external:Seneca"));

    let all_nodes = vault.list_nodes().expect("list nodes");

    let seneca_body = all_nodes
        .iter()
        .find(|n| n.content.contains("waste a lot of it"))
        .expect("Seneca paragraph node");
    assert_ne!(seneca_body.author_pubkey, root.pubkey);
    assert_eq!(seneca_body.author_role, AuthorRole::ProxySim);

    let laozi_quote = all_nodes
        .iter()
        .find(|n| n.content.contains("Superior virtue is not conscious"))
        .expect("inline Laozi quote node");
    assert_ne!(
        laozi_quote.author_pubkey, root.pubkey,
        "inline external quote must NOT be signed with human root pubkey"
    );
    assert_eq!(laozi_quote.author_role, AuthorRole::ProxySim);
    let laozi_actor = vault
        .actor(&laozi_quote.author_pubkey)
        .unwrap()
        .expect("inline external actor row");
    assert_eq!(laozi_actor.author_role, AuthorRole::ProxySim);
    assert_eq!(
        laozi_actor.display_name.as_deref(),
        Some("external:Laozi, Daode Jing 38")
    );

    let human_heading = all_nodes
        .iter()
        .find(|n| n.content == "# Notes on Virtue")
        .expect("human-authored heading node");
    assert_eq!(human_heading.author_pubkey, root.pubkey);
    assert_eq!(human_heading.author_role, AuthorRole::Human);

    vault.close().unwrap();
}

#[test]
fn setup_refuses_jsonc_and_preserves_existing_stop_hooks_with_single_quoted_paths() {
    let dir = tempfile::tempdir().unwrap();
    let jsonc_vault_dir = dir.path().join("setup-jsonc-vault");

    // 1a. Existing Claude `.mcp.json` with JSONC comments -> non-zero exit + file untouched.
    let claude_jsonc_dir = dir.path().join("claude-jsonc");
    fs::create_dir_all(&claude_jsonc_dir).unwrap();
    let claude_mcp_path = claude_jsonc_dir.join(".mcp.json");
    let claude_jsonc_bytes = b"// comment\n{\n  \"existing\": true\n}\n";
    fs::write(&claude_mcp_path, claude_jsonc_bytes).unwrap();

    let out_claude = run_stet_raw(
        &jsonc_vault_dir,
        &[
            "setup",
            "--host",
            "claude-code",
            "--target-dir",
            claude_jsonc_dir.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        !out_claude.status.success(),
        "stet setup must fail closed on JSONC .mcp.json: stdout={} stderr={}",
        String::from_utf8_lossy(&out_claude.stdout),
        String::from_utf8_lossy(&out_claude.stderr)
    );
    assert_eq!(
        fs::read(&claude_mcp_path).unwrap(),
        claude_jsonc_bytes,
        "JSONC .mcp.json bytes must remain completely untouched"
    );

    // 1b. Existing Antigravity config under temp HOME with JSONC comments -> non-zero exit +
    //     file untouched.
    let fake_home = dir.path().join("fake-home");
    let agy_cfg_path = fake_home
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
    fs::create_dir_all(agy_cfg_path.parent().unwrap()).unwrap();
    let agy_jsonc_bytes = b"// antigravity jsonc comment\n{}\n";
    fs::write(&agy_cfg_path, agy_jsonc_bytes).unwrap();

    let out_agy = run_stet_raw(
        &jsonc_vault_dir,
        &["setup", "--host", "antigravity"],
        Some(&fake_home),
    );
    assert!(
        !out_agy.status.success(),
        "stet setup must fail closed on JSONC Antigravity mcp_config.json"
    );
    assert_eq!(
        fs::read(&agy_cfg_path).unwrap(),
        agy_jsonc_bytes,
        "JSONC Antigravity mcp_config.json bytes must remain completely untouched"
    );

    // 1c. Existing Claude hook config `.claude/settings.json` with JSONC comments -> non-zero
    //     exit + file untouched.
    let hook_jsonc_dir = dir.path().join("hook-jsonc");
    let hook_jsonc_path = hook_jsonc_dir.join(".claude").join("settings.json");
    fs::create_dir_all(hook_jsonc_path.parent().unwrap()).unwrap();
    let hook_jsonc_bytes = b"// existing settings comment\n{}\n";
    fs::write(&hook_jsonc_path, hook_jsonc_bytes).unwrap();

    let out_hook_jsonc = run_stet_raw(
        &jsonc_vault_dir,
        &[
            "setup",
            "--host",
            "claude-code",
            "--with-hooks",
            "--target-dir",
            hook_jsonc_dir.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        !out_hook_jsonc.status.success(),
        "stet setup --with-hooks must fail closed on JSONC settings.json"
    );
    assert_eq!(
        fs::read(&hook_jsonc_path).unwrap(),
        hook_jsonc_bytes,
        "JSONC settings.json bytes must remain completely untouched"
    );

    // 2. Preserve existing non-Stet `hooks.Stop` entry while replacing stale Stet entries, and
    //    single-quote vault paths containing spaces and literal `$USER` without double-quote
    //    shell expansion.
    let special_vault_dir = dir.path().join("stet vault $USER");
    let special_vault_db = special_vault_dir.join("vault.db");
    let special_key_file = special_vault_dir.join("vault.key");

    let preserve_dir = dir.path().join("preserve-hooks");
    let settings_path = preserve_dir.join(".claude").join("settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    let existing_settings = json!({
        "theme": "dark",
        "hooks": {
            "Stop": [
                {
                    "matcher": "*",
                    "hooks": [{
                        "type": "command",
                        "command": "echo keep-existing-stop-hook"
                    }]
                },
                {
                    "matcher": "*",
                    "hooks": [{
                        "type": "command",
                        "command": "STET_VAULT_KEY_FILE='/old/vault.key' '/old/stet' --vault '/old/vault.db' ingest --format turns --source-ref 'claude-code' -"
                    }]
                }
            ]
        }
    });
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&existing_settings).unwrap(),
    )
    .unwrap();

    let setup_report = run_stet_json(
        &special_vault_dir,
        &[
            "setup",
            "--host",
            "claude-code",
            "--with-hooks",
            "--target-dir",
            preserve_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(setup_report["with_hooks"], true);

    let settings_text = fs::read_to_string(&settings_path).unwrap();
    let parsed: Value = serde_json::from_str(&settings_text).unwrap();
    assert_eq!(parsed["theme"], "dark");

    let stop = parsed["hooks"]["Stop"]
        .as_array()
        .expect("hooks.Stop must be a JSON array");
    assert_eq!(
        stop.len(),
        2,
        "existing non-Stet Stop hook must be preserved alongside one Stet Stop hook: {parsed}"
    );
    assert_eq!(
        stop[0]["hooks"][0]["command"], "echo keep-existing-stop-hook",
        "existing non-Stet Stop hook must remain intact"
    );

    let stet_cmd = stop[1]["hooks"][0]["command"]
        .as_str()
        .expect("generated Stet Stop hook command");
    let expected_key_arg = format!(
        "STET_VAULT_KEY_FILE={}",
        shell_single_quote(&special_key_file.display().to_string())
    );
    let expected_db_arg = format!(
        "--vault {}",
        shell_single_quote(&special_vault_db.display().to_string())
    );
    assert!(
        stet_cmd.contains(&expected_key_arg),
        "STET_VAULT_KEY_FILE path must be single-quoted cleanly: {stet_cmd}"
    );
    assert!(
        stet_cmd.contains(&expected_db_arg),
        "--vault path must be single-quoted cleanly: {stet_cmd}"
    );
    assert!(
        stet_cmd.contains("stet vault $USER"),
        "spaces and literal `$USER` must remain intact inside single quotes: {stet_cmd}"
    );
    assert!(
        !stet_cmd.contains('"'),
        "generated hook command must not use double quotes that enable shell expansion: {stet_cmd}"
    );

    // Raw 64-hex vault key must never leak into either config file.
    let raw_key_hex = fs::read_to_string(&special_key_file)
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(raw_key_hex.len(), 64);
    assert!(!settings_text.contains(&raw_key_hex));
    let mcp_text = fs::read_to_string(preserve_dir.join(".mcp.json")).unwrap();
    assert!(!mcp_text.contains(&raw_key_hex));

    // Re-running `stet setup --with-hooks` must remain idempotent (still 2 entries).
    let _rerun = run_stet_json(
        &special_vault_dir,
        &[
            "setup",
            "--host",
            "claude-code",
            "--with-hooks",
            "--target-dir",
            preserve_dir.to_str().unwrap(),
        ],
    );
    let parsed_again: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    let stop_again = parsed_again["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop_again.len(), 2);
    assert_eq!(
        stop_again[0]["hooks"][0]["command"],
        "echo keep-existing-stop-hook"
    );
}

#[cfg(unix)]
mod pty_helpers {
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::{stet_bin, ChildGuard};

    fn open_outer_pty() -> (OwnedFd, OwnedFd) {
        let mut master: RawFd = -1;
        let mut slave: RawFd = -1;
        let mut ws = libc::winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        assert_eq!(rc, 0, "openpty failed: {}", io::Error::last_os_error());
        unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
    }

    pub fn spawn_wrap_in_outer_pty(vault_db: &Path, wrap_args: &[&str]) -> (OwnedFd, ChildGuard) {
        let (master, slave) = open_outer_pty();
        let s_in = slave.try_clone().unwrap();
        let s_out = slave.try_clone().unwrap();
        let s_err = slave;

        let mut cmd = Command::new(stet_bin());
        cmd.env_remove("STET_WRAP_ACTIVE")
            .env_remove("STET_WRAP_HOST")
            .env_remove("STET_VAULT_DB")
            .env_remove("STET_VAULT_KEY_HEX")
            .env_remove("STET_VAULT_KEY_FILE")
            .env_remove("STET_IPC_SOCKET")
            .arg("--vault")
            .arg(vault_db)
            .arg("wrap")
            .args(wrap_args)
            .stdin(Stdio::from(s_in))
            .stdout(Stdio::from(s_out))
            .stderr(Stdio::from(s_err));

        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().expect("spawn stet wrap in outer pty");
        (master, ChildGuard::new(child))
    }

    pub fn write_all_raw(fd: RawFd, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let n = unsafe { libc::write(fd, bytes.as_ptr().cast::<libc::c_void>(), bytes.len()) };
            assert!(
                n > 0,
                "write to outer pty failed: {}",
                io::Error::last_os_error()
            );
            bytes = &bytes[n as usize..];
        }
    }

    pub fn wait_for_marker(master_fd: RawFd, marker: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut captured = Vec::new();
        let mut buf = [0u8; 1024];
        while Instant::now() < deadline {
            let mut pfd = libc::pollfd {
                fd: master_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 25) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let n = unsafe {
                    libc::read(
                        master_fd,
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if n <= 0 {
                    break;
                }
                captured.extend_from_slice(&buf[..n as usize]);
                let text = String::from_utf8_lossy(&captured);
                if text.contains(marker) {
                    return text.into_owned();
                }
            }
        }
        String::from_utf8_lossy(&captured).into_owned()
    }

    pub fn drain_until_exit(master_fd: RawFd, guard: &mut ChildGuard) -> (i32, String) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut captured = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            let mut pfd = libc::pollfd {
                fd: master_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 25) };
            if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let n = unsafe {
                    libc::read(
                        master_fd,
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        buf.len(),
                    )
                };
                if n > 0 {
                    captured.extend_from_slice(&buf[..n as usize]);
                }
            }
            if let Some(status) = guard.as_mut().try_wait().unwrap() {
                let mut drain_pfd = libc::pollfd {
                    fd: master_fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                while unsafe { libc::poll(&mut drain_pfd, 1, 20) } > 0
                    && (drain_pfd.revents & libc::POLLIN) != 0
                {
                    let n = unsafe {
                        libc::read(
                            master_fd,
                            buf.as_mut_ptr().cast::<libc::c_void>(),
                            buf.len(),
                        )
                    };
                    if n <= 0 {
                        break;
                    }
                    captured.extend_from_slice(&buf[..n as usize]);
                }
                return (
                    status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&captured).into_owned(),
                );
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for wrapped child; output so far: {}",
                String::from_utf8_lossy(&captured)
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn wrap_pty_blocks_multiline_unbracketed_paste_with_trailing_cr_from_staging() {
    use std::os::fd::AsRawFd;
    use std::thread;

    use pty_helpers::{drain_until_exit, spawn_wrap_in_outer_pty, wait_for_marker, write_all_raw};

    let dir = tempfile::tempdir().unwrap();
    let vault_dir = dir.path().join("wrap-sec-vault");
    let vault_db = vault_dir.join("vault.db");

    let script = r#"printf "READY\n"; IFS= read -r l1; IFS= read -r l2; printf "DONE\n""#;
    let (master, mut child) = spawn_wrap_in_outer_pty(
        &vault_db,
        &[
            "--host",
            "claude-code",
            "--quiet",
            "--",
            "/bin/sh",
            "-c",
            script,
        ],
    );

    let ready = wait_for_marker(master.as_raw_fd(), "READY", Duration::from_secs(5));
    assert!(ready.contains("READY"), "child never became ready: {ready}");

    // Type a short human prefix, then deliver a multi-line unbracketed paste ending in `\r` in one
    // write. Previously, the embedded `\n` and trailing `\r` bypassed bulk-paste classification
    // and forged a `human_traced` commitment.
    for b in b"hi " {
        write_all_raw(master.as_raw_fd(), &[*b]);
        thread::sleep(Duration::from_millis(15));
    }
    thread::sleep(Duration::from_millis(30));
    write_all_raw(
        master.as_raw_fd(),
        b"pasted first line of prompt\npasted second line of prompt\r",
    );

    let (code, output) = drain_until_exit(master.as_raw_fd(), &mut child);
    assert_eq!(code, 0, "wrapped child failed: {output}");
    assert!(
        output.contains("DONE"),
        "missing child completion: {output}"
    );

    let status = run_stet_json(&vault_dir, &["sensor", "--status"]);
    assert_eq!(
        status["staged_traces_pending"].as_u64(),
        Some(0),
        "multi-line unbracketed paste with trailing CR must NEVER stage a trace: {status}"
    );
}
