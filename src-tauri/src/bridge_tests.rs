// Included into `crate::bridge` by `include!`. No socket for the protocol tests: `handle` is a function, so the whole
// surface is exercised with a real (file-backed) vault and a fake clock. One test does bind a socket, because a loop that
// is never run is not a loop.

use crate::store::{migrate, text, wire};

const D1: &str = "d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1d1";
const N1: &str = "n_aaaaaaaaaaaa";
const AGENT: [u8; 32] = [9; 32];
const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A file-backed vault in a temp dir, plus the bridge wired to it: an `open` that answers a new connection, and a `write`
/// that runs one transaction on the same file.
struct Harness {
    dir: std::path::PathBuf,
    bridge: Bridge,
    writes: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Harness {
    fn new() -> Self {
        // A unix socket path must fit in SUN_LEN (~104 bytes), so the directory name is short on purpose. A counter, not a
        // clock: two tests running at once got the same nanosecond and migrated the same file twice.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::path::PathBuf::from(format!("/tmp/sb{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stet.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            migrate::to_latest(&mut conn).unwrap();
            conn.execute("INSERT INTO docs (doc_id, title, created_ms) VALUES (?1, 't', 1)", [D1]).unwrap();
            conn.execute("INSERT INTO nodes (node_id, doc_id, born_kind, born_tx) VALUES (?1, ?2, 'init', 1)", [N1, D1]).unwrap();
            conn.execute(
                "INSERT INTO am_changes (hash, doc_id, actor, seq, author, am_time_s, bytes, ingest_ord, ingested_ms)
                 VALUES (?1, ?2, ?3, 1, NULL, 1, ?4, 1, 1)",
                rusqlite::params![&[1u8; 32][..], D1, vec![1u8; 16], vec![1u8]],
            )
            .unwrap();
            let tx = conn.transaction().unwrap();
            text::upsert_projection(
                &tx,
                D1,
                &[wire::hex_encode(&[1u8; 32])],
                &[text::Projection { node_id: N1.into(), text: "the quick brown fox".into(), attribution: None }],
                1,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let open_path = path.clone();
        let write_path = path.clone();
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&writes);
        let bridge = Bridge {
            token: TOKEN.into(),
            open: Box::new(move || Ok(Connection::open(&open_path)?)),
            write: Box::new(move |job| {
                let mut conn = Connection::open(&write_path).map_err(StoreError::Sqlite)?;
                let tx = conn.transaction().map_err(StoreError::Sqlite)?;
                match job(&tx) {
                    Ok(()) => {
                        tx.commit().map_err(StoreError::Sqlite)?;
                        seen.lock().unwrap().push("commit".into());
                        Ok(WriteOutcome::Committed)
                    }
                    // A refusal rolls the transaction back: nothing was written, and the caller is told why.
                    Err(ToolError::Refused(r)) => Ok(WriteOutcome::Refused(r)),
                    Err(ToolError::Store(e)) => Err(e),
                }
            }),
            session: Session::new(1_000),
            clock: Arc::new(|| 5_000),
            mint: Arc::new(|p: &str| format!("{p}aaaaaaaaaaaa")),
            agent_pubkey: AGENT,
        };
        Harness { dir, bridge, writes }
    }

    fn call(&self, tool: &str, args: serde_json::Value) -> serde_json::Value {
        let line = serde_json::json!({ "token": TOKEN, "tool": tool, "args": args }).to_string();
        serde_json::from_str(&self.bridge.handle(&line)).unwrap()
    }

    fn refusal(&self, tool: &str, args: serde_json::Value) -> String {
        let out = self.call(tool, args);
        out["error"]["code"].as_str().unwrap_or_else(|| panic!("expected a refusal, got {out}")).to_owned()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn the_token_is_checked_before_the_tool_name() {
    let h = Harness::new();
    let wrong = serde_json::json!({ "token": "not-the-token", "tool": "health" }).to_string();
    let out: serde_json::Value = serde_json::from_str(&h.bridge.handle(&wrong)).unwrap();
    assert_eq!(out["error"]["code"], "unauthorized");
    // Even an unknown tool with a bad token says nothing about this build.
    let unknown = serde_json::json!({ "token": "nope", "tool": "no_such_tool" }).to_string();
    let out: serde_json::Value = serde_json::from_str(&h.bridge.handle(&unknown)).unwrap();
    assert_eq!(out["error"]["code"], "unauthorized");
}

#[test]
fn health_lists_the_surface_and_a_malformed_line_is_a_refusal_not_a_panic() {
    let h = Harness::new();
    let out = h.call("health", serde_json::json!({}));
    assert_eq!(out["ok"]["running"], true);
    assert_eq!(out["ok"]["tools"].as_array().unwrap().len(), TOOLS.len());
    let bad: serde_json::Value = serde_json::from_str(&h.bridge.handle("{not json")).unwrap();
    assert_eq!(bad["error"]["code"], "bad_request");
    assert_eq!(h.refusal("no_such_tool", serde_json::json!({})), "unknown_tool");
}

#[test]
fn the_reads_answer_through_the_socket_protocol() {
    let h = Harness::new();
    let doc = h.call("get_document_with_attribution", serde_json::json!({ "doc_id": D1 }));
    assert_eq!(doc["ok"]["paragraphs"][0]["text"], "the quick brown fox");
    assert_eq!(doc["ok"]["paragraphs"][0]["node_id"], N1);
    assert_eq!(doc["ok"]["projection_current"], true);

    let lineage = h.call("replay_node_lineage", serde_json::json!({ "doc_id": D1, "node_id": N1 }));
    assert!(lineage["ok"]["lineage"].as_array().unwrap().is_empty());
    let friction = h.call("get_recent_friction_events", serde_json::json!({ "doc_id": D1, "limit": 5 }));
    assert!(friction["ok"]["bursts"].as_array().unwrap().is_empty());
    let taste = h.call("get_taste_profile", serde_json::json!({ "doc_id": D1 }));
    assert_eq!(taste["ok"]["settings"]["docId"], D1);
    // A missing argument is the caller's mistake, named as one.
    assert_eq!(h.refusal("get_document_with_attribution", serde_json::json!({})), "bad_request");
}

#[test]
fn a_vault_only_document_is_refused_by_every_tool_including_the_write() {
    let h = Harness::new();
    {
        let mut conn = Connection::open(h.dir.join("stet.db")).unwrap();
        let tx = conn.transaction().unwrap();
        policy::set_vault_only(&tx, D1, true, 2).unwrap();
        tx.commit().unwrap();
    }
    for tool in ["get_document_with_attribution", "replay_node_lineage", "get_recent_friction_events", "get_taste_profile"] {
        let args = serde_json::json!({ "doc_id": D1, "node_id": N1 });
        assert_eq!(h.refusal(tool, args), "vault_only", "{tool}");
    }
    let card = serde_json::json!({
        "doc_id": D1, "target_node_id": N1, "action": "COMMENT", "body": "a note"
    });
    assert_eq!(h.refusal("propose_margin_card", card), "vault_only");
    assert!(h.writes.lock().unwrap().is_empty(), "the writer was never asked");
}

#[test]
fn a_comment_card_goes_through_the_writer_and_answers_its_id() {
    let h = Harness::new();
    let out = h.call(
        "propose_margin_card",
        serde_json::json!({ "doc_id": D1, "target_node_id": N1, "action": "COMMENT", "body": "the opening is doing too much" }),
    );
    assert_eq!(out["ok"]["written"], true);
    assert_eq!(out["ok"]["id"], "m_aaaaaaaaaaaa");
    assert_eq!(h.writes.lock().unwrap().len(), 1, "one committed transaction");

    let conn = Connection::open(h.dir.join("stet.db")).unwrap();
    let body: String = conn.query_row("SELECT body FROM thread_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(body, "the opening is doing too much");
    let proposals: i64 = conn.query_row("SELECT COUNT(*) FROM proposals", [], |r| r.get(0)).unwrap();
    assert_eq!(proposals, 0, "a comment is not a proposal");
}

#[test]
fn an_inline_edit_needs_its_evidence_and_its_heads() {
    let h = Harness::new();
    let missing_heads = serde_json::json!({
        "doc_id": D1, "target_node_id": N1, "action": "INLINE_EDIT",
        "before_text": "the quick brown fox", "proposed_text": "the quick brown fox, mid-stride", "rationale": "r"
    });
    assert_eq!(h.refusal("propose_margin_card", missing_heads), "bad_request");

    let stale = serde_json::json!({
        "doc_id": D1, "target_node_id": N1, "action": "INLINE_EDIT",
        "before_text": "the quick brown fox", "proposed_text": "the quick brown fox, mid-stride", "rationale": "r",
        "base_heads": ["f".repeat(64)]
    });
    assert_eq!(h.refusal("propose_margin_card", stale), "stale");

    let good = serde_json::json!({
        "doc_id": D1, "target_node_id": N1, "action": "INLINE_EDIT",
        "before_text": "the quick brown fox", "proposed_text": "the quick brown fox, mid-stride", "rationale": "tightens the image",
        "base_heads": [wire::hex_encode(&[1u8; 32])]
    });
    let out = h.call("propose_margin_card", good);
    assert_eq!(out["ok"]["written"], true);
    assert_eq!(out["ok"]["id"], "p_aaaaaaaaaaaa");
}

#[test]
fn a_recipe_the_session_does_not_allow_is_refused_across_the_boundary() {
    let h = Harness::new();
    // The session starts in Summoned: no automatic recipe is allowed, so a card claiming one is refused.
    let out = h.call(
        "propose_margin_card",
        serde_json::json!({
            "doc_id": D1, "target_node_id": N1, "action": "COMMENT", "body": "x", "recipe": "cut_check"
        }),
    );
    assert_eq!(out["error"]["code"], "recipe_not_enabled", "{out}");
}

#[test]
fn the_socket_answers_one_line_and_stops() {
    let h = Harness::new();
    let socket = h.dir.join("stet.sock");
    let bridge = Arc::new(Bridge {
        token: h.bridge.token.clone(),
        open: Box::new({
            let path = h.dir.join("stet.db");
            move || Ok(Connection::open(&path)?)
        }),
        write: Box::new(|_job| Ok(WriteOutcome::Committed)),
        session: Session::new(1_000),
        clock: Arc::new(|| 5_000),
        mint: Arc::new(|p: &str| format!("{p}aaaaaaaaaaaa")),
        agent_pubkey: AGENT,
    });
    let socket_for_thread = socket.clone();
    std::thread::spawn(move || {
        let _ = serve(&socket_for_thread, TOKEN, bridge);
    });
    // The listener binds asynchronously: wait for the socket to exist rather than sleeping a fixed time.
    for _ in 0..200 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let mut stream = UnixStream::connect(&socket).unwrap();
    writeln!(stream, "{}", serde_json::json!({ "token": TOKEN, "tool": "health" })).unwrap();
    stream.flush().unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    let out: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(out["ok"]["running"], true);
    // The socket file is not world-readable.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "the socket is for this user, not the machine");
}
