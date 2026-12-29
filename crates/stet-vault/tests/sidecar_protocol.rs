//! WP3 sidecar protocol and the small store mutation it needs.
//!
//! These tests spawn the real `stet-vault-host` binary with a temporary SQLCipher database and a
//! test key in the environment. They exercise the JSON-lines protocol end to end: actor
//! bootstrap, createPost / cueTurn / prunePost, pulse ingestion with deterministic burst
//! derivation, state reloads, bad keys, bad methods, and pipelined request ids.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{json, Value};
use stet_vault::burst::{
    analyze, BurstEvent, BurstThresholds, DiffSnapshot, L1Edit, StructuralSignals,
};
use stet_vault::store::{
    ActorKind, CloseReason as StoreCloseReason, Key, NewActor, NewBurst, NewEdge, NewMarginCard,
    NewPost, StoreError, Vault, Visibility,
};

fn key_hex(byte: u8) -> String {
    format!("{byte:02x}").repeat(32)
}

struct Sidecar {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Sidecar {
    fn spawn(db: &Path, key: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stet-vault-host"))
            .env("STET_VAULT_DB", db)
            .env("STET_VAULT_KEY_HEX", key)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stet-vault-host");
        let stdout = child.stdout.take().expect("sidecar stdout");
        let stdin = child.stdin.take().expect("sidecar stdin");
        Sidecar {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        }
    }

    fn send(&mut self, id: u64, method: &str, params: Value) -> u64 {
        writeln!(
            self.stdin,
            "{}",
            json!({"id": id, "method": method, "params": params})
        )
        .expect("write request");
        self.stdin.flush().expect("flush request");
        id
    }

    fn send_next(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(id, method, params)
    }

    fn read_response(&mut self) -> Value {
        let mut line = String::new();
        let read = self.stdout.read_line(&mut line).expect("read response");
        assert!(read > 0, "sidecar closed stdout instead of answering");
        serde_json::from_str(&line).unwrap_or_else(|error| panic!("invalid JSON response: {error}"))
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_next(method, params);
        let response = self.read_response();
        assert_eq!(
            response["id"],
            json!(id),
            "response id must match request id"
        );
        response
    }

    fn value(&mut self, method: &str, params: Value) -> Value {
        let response = self.request(method, params);
        assert_eq!(response["ok"], json!(true), "request failed: {response}");
        response["value"].clone()
    }

    fn exit_status(&mut self) -> std::process::ExitStatus {
        self.child.wait().expect("wait for sidecar")
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_post<'a>(state: &'a Value, post_id: &str) -> &'a Value {
    state["posts"]
        .as_array()
        .expect("posts array")
        .iter()
        .find(|post| post["post_id"] == json!(post_id))
        .unwrap_or_else(|| panic!("post {post_id} missing from state: {state}"))
}

fn key_event_payload(kind: &str) -> Value {
    match kind {
        "keydown" => json!({
            "clock_source": "event_timeStamp",
            "key": "a",
            "code": "KeyA",
            "repeat": false,
            "is_composing": false,
            "modifiers": {"alt": false, "ctrl": false, "meta": false, "shift": false},
            "typing_key": true,
            "flight_us": null,
            "rollover": false
        }),
        "keyup" => json!({
            "clock_source": "event_timeStamp",
            "key": "a",
            "code": "KeyA",
            "is_composing": false,
            "modifiers": {"alt": false, "ctrl": false, "meta": false, "shift": false},
            "typing_key": true,
            "dwell_us": 50_000
        }),
        _ => json!({"clock_source": "event_timeStamp"}),
    }
}

fn pulse_event(
    post_id: &str,
    session_id: &str,
    node_id: Option<&str>,
    seq: i64,
    hw_ts_us: i64,
    kind: &str,
    payload: Value,
) -> Value {
    json!({
        "session_id": session_id,
        "doc_id": post_id,
        "node_id": node_id,
        "seq": seq,
        "hw_ts_us": hw_ts_us,
        "kind": kind,
        "payload": payload
    })
}

fn pulse_batch(
    post_id: &str,
    session_id: &str,
    batch_seq: i64,
    flushed_at_hw_us: i64,
    events: Vec<Value>,
) -> Value {
    json!({
        "schema": "stet.pulse.batch.v1",
        "session_id": session_id,
        "doc_id": post_id,
        "batch_seq": batch_seq,
        "adapter": "dsh-slot",
        "flushed_at_hw_us": flushed_at_hw_us,
        "close_reason": "manual",
        "events": events,
        "dropped": []
    })
}

#[test]
fn sidecar_round_trip_create_cue_turn_prune_and_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x11));

    let ping = sidecar.request("ping", json!({}));
    assert_eq!(ping["ok"], json!(true), "ping failed: {ping}");
    assert_eq!(ping["value"]["pong"], json!(true));

    let initial = sidecar.value("state", json!({}));
    assert_eq!(initial["posts"], json!([]));
    assert_eq!(initial["edges"], json!([]));
    assert_eq!(initial["bursts"], json!([]));
    let author = initial["author_pubkey"]
        .as_str()
        .expect("author_pubkey is a string")
        .to_string();
    assert_eq!(author.len(), 64);
    assert!(author.chars().all(|ch| ch.is_ascii_hexdigit()));

    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Hello from the host."}),
    );
    let post_id = created["post_id"].as_str().expect("post_id").to_string();
    let tx_id = created["tx_id"].as_i64().expect("tx_id");
    assert!(post_id.starts_with("p_"));
    assert!(tx_id > 0);

    let state = sidecar.value("state", json!({}));
    assert_eq!(state["author_pubkey"], json!(author));
    let post = find_post(&state, &post_id);
    assert_eq!(post["parent_post_id"], Value::Null);
    assert_eq!(post["board"], json!("stet"));
    assert_eq!(post["visibility"], json!("canon"));
    assert_eq!(post["vault_only"], json!(false));
    assert_eq!(post["author_pubkey"], json!(author));
    assert_eq!(post["tx_id"], json!(tx_id));
    let nodes = post["nodes"].as_array().expect("nodes array");
    let nodes_json = post["nodes"].clone();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["ordinal"], json!(0));
    assert_eq!(nodes[0]["kind"], json!("paragraph"));
    assert_eq!(nodes[0]["text"], json!("Hello from the host."));
    assert_eq!(nodes[0]["attribution_json"], json!("[]"));
    assert_eq!(nodes[0]["tx_id"], json!(tx_id));
    let node_id = nodes[0]["node_id"].as_str().expect("node_id").to_string();
    assert!(node_id.starts_with("n_"));

    // An empty createPost has no nodes but still has a change tx.
    let empty = sidecar.value("createPost", json!({"parent_post_id": null, "text": ""}));
    let empty_id = empty["post_id"].as_str().expect("empty post id");
    let state = sidecar.value("state", json!({}));
    assert_eq!(find_post(&state, empty_id)["nodes"], json!([]));
    assert!(find_post(&state, empty_id)["tx_id"].as_i64().is_some());

    let turn = sidecar.value("cueTurn", json!({"post_id": post_id}));
    let child_id = turn["post_id"].as_str().expect("child post id").to_string();
    assert_ne!(child_id, post_id);
    let child_tx = turn["tx_id"].as_i64().expect("child tx_id");
    assert!(child_tx > tx_id);

    let state = sidecar.value("state", json!({}));
    let child = find_post(&state, &child_id);
    assert_eq!(child["parent_post_id"], json!(post_id));
    assert_eq!(child["nodes"], json!([]));
    assert_eq!(child["board"], json!("stet"));
    assert_eq!(child["visibility"], json!("canon"));

    // Prune only flips visibility: the parent/child shape and the node projection survive.
    let pruned = sidecar.value("prunePost", json!({"post_id": post_id}));
    assert_eq!(pruned, json!({"post_id": post_id, "visibility": "pruned"}));
    let state = sidecar.value("state", json!({}));
    let parent = find_post(&state, &post_id);
    assert_eq!(parent["visibility"], json!("pruned"));
    assert_eq!(parent["parent_post_id"], Value::Null);
    assert_eq!(parent["nodes"], nodes_json);
    let child = find_post(&state, &child_id);
    assert_eq!(child["parent_post_id"], json!(post_id));
    assert_eq!(child["visibility"], json!("canon"));

    let shutdown = sidecar.request("shutdown", json!({}));
    assert_eq!(shutdown["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_ingest_pulse_derives_closed_bursts_with_live_anchor_and_latest_tx() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x22));

    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Pulse target."}),
    );
    let post_id = created["post_id"].as_str().expect("post_id").to_string();
    let tx_id = created["tx_id"].as_i64().expect("tx_id");
    let state = sidecar.value("state", json!({}));
    let node_id = find_post(&state, &post_id)["nodes"][0]["node_id"]
        .as_str()
        .expect("node_id")
        .to_string();

    let session = "session-a";
    let batch1 = pulse_batch(
        &post_id,
        session,
        1,
        7_100_000,
        vec![
            pulse_event(
                &post_id,
                session,
                Some(&node_id),
                1,
                1_000_000,
                "keydown",
                key_event_payload("keydown"),
            ),
            pulse_event(
                &post_id,
                session,
                Some(&node_id),
                2,
                1_050_000,
                "keyup",
                key_event_payload("keyup"),
            ),
            pulse_event(
                &post_id,
                session,
                Some(&node_id),
                3,
                10_000_000,
                "keydown",
                key_event_payload("keydown"),
            ),
        ],
    );
    let ingested = sidecar.value("ingestPulse", json!({"post_id": post_id, "batch": batch1}));
    assert_eq!(ingested["accepted"], json!(true));
    let burst_ids = ingested["burst_ids"].as_array().expect("burst_ids array");
    assert_eq!(burst_ids.len(), 1, "one burst closes at the > pause gap");

    let state = sidecar.value("state", json!({}));
    let bursts = state["bursts"].as_array().expect("bursts array");
    assert_eq!(bursts.len(), 1);
    let burst = &bursts[0];
    assert_eq!(burst["burst_id"], burst_ids[0]);
    assert_eq!(burst["post_id"], json!(post_id));
    assert_eq!(burst["node_id"], json!(node_id));
    assert_eq!(burst["tx_first"], json!(tx_id));
    assert_eq!(burst["tx_last"], json!(tx_id));
    assert_eq!(burst["close_reason"], json!("pause"));
    assert_eq!(burst["high_friction"], json!(false));
    assert_eq!(burst["t_start_hw_us"], json!(1_000_000));
    assert_eq!(burst["t_end_hw_us"], json!(1_050_000));
    let snapshot: Value =
        serde_json::from_str(burst["snapshot_json"].as_str().expect("snapshot_json"))
            .expect("snapshot_json parses");
    assert_eq!(snapshot["schema"], json!("stet.burst.v1"));
    assert_eq!(snapshot["burst_id"], burst_ids[0]);
    assert_eq!(snapshot["post_id"], json!(post_id));
    assert_eq!(snapshot["node_id"], json!(node_id));
    assert_eq!(snapshot["tx_first"], json!(tx_id));
    assert_eq!(snapshot["tx_last"], json!(tx_id));
    assert_eq!(snapshot["close_reason"], json!("pause"));
    assert_eq!(snapshot["dwell"]["n"], json!(1));
    assert_eq!(snapshot["dwell"]["p50_us"], json!(50_000));
    assert_eq!(snapshot["high_friction"], json!(false));
    assert_eq!(snapshot["thresholds"]["pause_us"], json!(8_000_000));

    // A stored batch cannot be replayed; the store fails closed and writes no partial burst.
    let duplicate = sidecar.request("ingestPulse", json!({"post_id": post_id, "batch": batch1}));
    assert_eq!(duplicate["ok"], json!(false));
    assert_eq!(duplicate["error"]["code"], json!("pulse_sequence"));
    assert_eq!(
        sidecar.value("state", json!({}))["bursts"]
            .as_array()
            .expect("bursts array")
            .len(),
        1
    );

    // Second batch: the trailing open burst closes structurally on a block paste. The already
    // persisted pause burst is not duplicated.
    let batch2 = pulse_batch(
        &post_id,
        session,
        2,
        11_000_000,
        vec![pulse_event(
            &post_id,
            session,
            Some(&node_id),
            4,
            10_100_000,
            "paste",
            json!({
                "clock_source": "event_timeStamp",
                "range": null,
                "byte_length": 12,
                "line_count": 3
            }),
        )],
    );
    let ingested2 = sidecar.value("ingestPulse", json!({"post_id": post_id, "batch": batch2}));
    assert_eq!(ingested2["accepted"], json!(true));
    let new_ids = ingested2["burst_ids"].as_array().expect("burst_ids array");
    assert_eq!(new_ids.len(), 1);
    assert_ne!(new_ids[0], burst_ids[0]);
    let state = sidecar.value("state", json!({}));
    let bursts = state["bursts"].as_array().expect("bursts array");
    assert_eq!(bursts.len(), 2);
    let paste = bursts
        .iter()
        .find(|burst| burst["burst_id"] == new_ids[0])
        .expect("paste burst present");
    assert_eq!(paste["close_reason"], json!("paste"));
    assert_eq!(paste["t_start_hw_us"], json!(10_000_000));
    assert_eq!(paste["t_end_hw_us"], json!(10_100_000));

    // A missing anchor is not fabricated: an empty post has no live node, so no burst is stored.
    let empty = sidecar.value("createPost", json!({"parent_post_id": null, "text": ""}));
    let empty_id = empty["post_id"].as_str().expect("empty post id");
    let empty_batch = pulse_batch(
        empty_id,
        "session-empty",
        1,
        1_000_000,
        vec![pulse_event(
            empty_id,
            "session-empty",
            None,
            1,
            1_000_000,
            "undo",
            json!({"clock_source": "event_timeStamp", "cause": "command", "range": null}),
        )],
    );
    let empty_ingested = sidecar.value(
        "ingestPulse",
        json!({"post_id": empty_id, "batch": empty_batch}),
    );
    assert_eq!(empty_ingested["accepted"], json!(true));
    assert_eq!(empty_ingested["burst_ids"], json!([]));

    assert!(sidecar.request("shutdown", json!({}))["ok"] == json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_rejects_bad_keys_bad_methods_and_malformed_lines() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");

    // Malformed key: fail before protocol, with a diagnostic on stderr and nothing on stdout.
    let bad = Command::new(env!("CARGO_BIN_EXE_stet-vault-host"))
        .env("STET_VAULT_DB", &db)
        .env("STET_VAULT_KEY_HEX", "zz".repeat(32))
        .stdin(Stdio::null())
        .output()
        .expect("run sidecar with malformed key");
    assert!(!bad.status.success());
    assert!(bad.stdout.is_empty(), "stdout must stay protocol-only");
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(
        stderr.contains("STET_VAULT_KEY_HEX"),
        "diagnostic should name the variable: {stderr}"
    );

    // Missing key: also fail closed.
    let missing = Command::new(env!("CARGO_BIN_EXE_stet-vault-host"))
        .env("STET_VAULT_DB", &db)
        .env_remove("STET_VAULT_KEY_HEX")
        .stdin(Stdio::null())
        .output()
        .expect("run sidecar without key");
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("STET_VAULT_KEY_HEX"));

    // Create a real vault, close it, then reopen it with a different valid 32-byte key.
    {
        let mut sidecar = Sidecar::spawn(&db, &key_hex(0x33));
        sidecar.value(
            "createPost",
            json!({"parent_post_id": null, "text": "secret body"}),
        );
        assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
        assert!(sidecar.exit_status().success());
    }
    let wrong = Command::new(env!("CARGO_BIN_EXE_stet-vault-host"))
        .env("STET_VAULT_DB", &db)
        .env("STET_VAULT_KEY_HEX", key_hex(0x44))
        .stdin(Stdio::null())
        .output()
        .expect("run sidecar with wrong key");
    assert!(!wrong.status.success());
    assert!(wrong.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        stderr.contains("cannot open vault") || stderr.contains("wrong vault key"),
        "diagnostic should explain the open failure: {stderr}"
    );

    let db = directory.path().join("protocol.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x55));
    let unknown = sidecar.request("notAMethod", json!({}));
    assert_eq!(unknown["ok"], json!(false));
    assert_eq!(unknown["error"]["code"], json!("unknown_method"));
    let missing_params = sidecar.request("createPost", json!({}));
    assert_eq!(missing_params["ok"], json!(false));
    assert_eq!(missing_params["error"]["code"], json!("invalid_params"));

    // Malformed JSON gets an error envelope with a null id and the server keeps running.
    writeln!(sidecar.stdin, "{{ this is not JSON").expect("write malformed line");
    sidecar.stdin.flush().expect("flush malformed line");
    let malformed = sidecar.read_response();
    assert_eq!(malformed["id"], Value::Null);
    assert_eq!(malformed["ok"], json!(false));
    assert_eq!(malformed["error"]["code"], json!("invalid_json"));

    let ping = sidecar.request("ping", json!({}));
    assert_eq!(ping["ok"], json!(true));

    // Pipelined requests keep their own ids even when answers arrive in order.
    let ids: Vec<u64> = (0..32)
        .map(|_| sidecar.send_next("ping", json!({})))
        .collect();
    let mut answered = Vec::new();
    for _ in 0..ids.len() {
        let response = sidecar.read_response();
        assert_eq!(response["ok"], json!(true));
        answered.push(response["id"].as_u64().expect("numeric id"));
    }
    assert_eq!(answered, ids);

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_keeps_the_dsh_board_out_of_default_taste_passes_but_in_state_and_agent_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("dsh_board.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x72));

    let imported = sidecar.value(
        "importDshTurn",
        json!({
            "session_id": "sess_taste",
            "turn": 0,
            "prompt_text": "Explain the lighthouse keepers.",
            "response_text": "They kept the light burning through the storm.",
            "started_at_ms": 1_700_000_000_000_i64,
            "ended_at_ms": 1_700_000_001_000_i64,
            "outcome": "completed",
            "extractor_version": "dsh-turn-v1",
        }),
    );
    assert_eq!(imported["already_imported"], json!(false));
    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "The author's own lighthouse sentence."}),
    );
    let post_id = created["post_id"].as_str().unwrap().to_string();

    // The default pass enumerates global, the one ordinary board, and the one ordinary document;
    // the dsh board and its two documents are never visited.
    let routine = sidecar.value("reanalyzeTaste", json!({}));
    assert_eq!(routine["checked"], json!(3));
    let scopes: Vec<Value> = routine["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|snapshot| json!([snapshot["scope"], snapshot["scope_ref"]]))
        .collect();
    assert_eq!(
        scopes,
        vec![
            json!(["global", ""]),
            json!(["project", "stet"]),
            json!(["document", post_id]),
        ]
    );

    // Explicit scopes are the opt-in for the import board.
    let explicit = sidecar.value(
        "reanalyzeTaste",
        json!({"scope": "project", "scope_ref": "dsh", "manual": true}),
    );
    assert_eq!(explicit["checked"], json!(1));
    assert_eq!(explicit["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(explicit["snapshots"][0]["scope_ref"], json!("dsh"));

    // Board isolation is not visibility: both the local view and the agent projection keep the
    // pair, so the UI hides the board client-side and later retrieval can still find it.
    let state = sidecar.value("state", json!({}));
    assert_eq!(state["posts"].as_array().unwrap().len(), 3);
    let agent_state = sidecar.value("agentState", json!({}));
    let exported = agent_state["posts"].as_array().unwrap();
    assert_eq!(exported.len(), 3);
    let prompt = find_post(&agent_state, imported["prompt_post_id"].as_str().unwrap());
    let response = find_post(&agent_state, imported["response_post_id"].as_str().unwrap());
    assert_eq!(prompt["board"], json!("dsh"));
    assert_eq!(response["board"], json!("dsh"));
    assert_eq!(agent_state["edges"].as_array().unwrap().len(), 2);

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_accept_modify_dismiss_margin_cards_and_records_taste_evidence() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x99));

    assert_eq!(sidecar.value("state", json!({}))["cards"], json!([]));
    let created_a = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Original A"}),
    );
    let created_b = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Original B"}),
    );
    let post_a = created_a["post_id"].as_str().unwrap().to_string();
    let post_b = created_b["post_id"].as_str().unwrap().to_string();
    let state = sidecar.value("state", json!({}));
    let author = state["author_pubkey"].as_str().unwrap().to_string();
    let node_a = find_post(&state, &post_a)["nodes"][0]["node_id"]
        .as_str()
        .unwrap()
        .to_string();
    let node_b = find_post(&state, &post_b)["nodes"][0]["node_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());

    // Seed real persisted cards with a stored bot actor, then restart the real host process.
    let human: [u8; 32] = hex::decode(&author).unwrap().try_into().unwrap();
    let bot = [0x99_u8; 32];
    let vault = Vault::open(&db, Key::from_bytes([0x99; 32])).unwrap();
    vault
        .create_actor(NewActor {
            pubkey: bot,
            kind: ActorKind::Bot,
            label: "card bot".into(),
            parent_pubkey: Some(human),
            created_at: 1,
        })
        .unwrap();
    let card =
        |id: &str, post: &str, node: &str, kind: &str, from: Option<&str>, to: Option<&str>| {
            NewMarginCard {
                card_id: id.into(),
                post_id: post.into(),
                target_node_id: node.into(),
                author_pubkey: bot,
                recipe: "undo_fork".into(),
                kind: kind.into(),
                body: "A reviewable proposal.".into(),
                diff_from: from.map(str::to_string),
                diff_to: to.map(str::to_string),
                rationale: "test rationale".into(),
                evidence_json: "{}".into(),
                created_at: 1_000,
            }
        };
    vault
        .add_margin_card(card(
            "mc_edit_a",
            &post_a,
            &node_a,
            "inline_edit",
            Some("Original A"),
            Some("Accepted A"),
        ))
        .unwrap();
    vault
        .add_margin_card(card("mc_comment", &post_a, &node_a, "comment", None, None))
        .unwrap();
    vault
        .add_margin_card(card(
            "mc_edit_b",
            &post_b,
            &node_b,
            "inline_edit",
            Some("Original B"),
            Some("Proposed B"),
        ))
        .unwrap();
    vault.close().unwrap();

    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x99));
    let state = sidecar.value("state", json!({}));
    assert_eq!(state["cards"].as_array().unwrap().len(), 3);
    let accepted = sidecar.value("acceptMarginCard", json!({"card_id": "mc_edit_a"}));
    assert_eq!(accepted["status"], json!("accepted"));
    let modified = sidecar.value(
        "acceptMarginCard",
        json!({"card_id": "mc_edit_b", "text": "Human edited B"}),
    );
    assert_eq!(modified["status"], json!("modified"));
    let dismissed = sidecar.value("dismissMarginCard", json!({"card_id": "mc_comment"}));
    assert_eq!(dismissed["status"], json!("dismissed"));

    let state = sidecar.value("state", json!({}));
    assert_eq!(
        find_post(&state, &post_a)["nodes"][0]["text"],
        json!("Accepted A")
    );
    assert_eq!(
        find_post(&state, &post_b)["nodes"][0]["text"],
        json!("Human edited B")
    );
    let cards = state["cards"].as_array().unwrap();
    let status_of = |id: &str| {
        cards
            .iter()
            .find(|card| card["card_id"] == json!(id))
            .map(|card| card["status"].as_str().unwrap())
    };
    assert_eq!(status_of("mc_edit_a"), Some("accepted"));
    assert_eq!(status_of("mc_edit_b"), Some("modified"));
    assert_eq!(status_of("mc_comment"), Some("dismissed"));

    // A second response is refused; an accepted card cannot be applied twice.
    let again = sidecar.request("acceptMarginCard", json!({"card_id": "mc_edit_a"}));
    assert_eq!(again["ok"], json!(false));
    assert_eq!(again["error"]["code"], json!("card_not_proposed"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());

    let vault = Vault::open(&db, Key::from_bytes([0x99; 32])).unwrap();
    let changes_a = vault.list_changes(&post_a, None).unwrap();
    let changes_b = vault.list_changes(&post_b, None).unwrap();
    assert!(changes_a.len() >= 2);
    assert!(changes_b.len() >= 2);
    assert!(changes_a.iter().all(|change| change.author_pubkey == human));
    assert!(changes_b.iter().all(|change| change.author_pubkey == human));
    let evidence = vault.list_taste_evidence().unwrap();
    assert_eq!(evidence.len(), 3);
    assert_eq!(
        evidence
            .iter()
            .filter(|row| row.kind == "acceptance" && row.polarity == "positive")
            .count(),
        2
    );
    assert_eq!(
        evidence
            .iter()
            .filter(|row| row.kind == "rejection" && row.polarity == "negative")
            .count(),
        1
    );
    vault.close().unwrap();
}

#[test]
fn sidecar_reanalyze_taste_respects_the_policy_and_manual_refresh_adds_a_changed_document_snapshot()
{
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("reanalysis.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0xAA));

    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "The first voice sentence."}),
    );
    let post_id = created["post_id"].as_str().unwrap().to_string();
    let first = sidecar.value("reanalyzeTaste", json!({}));
    assert_eq!(first["checked"], json!(3));
    assert_eq!(first["manual"], json!(false));
    let snapshots = first["snapshots"].as_array().unwrap();
    assert_eq!(snapshots.len(), 3);
    let scopes: Vec<&str> = snapshots
        .iter()
        .map(|snapshot| snapshot["scope"].as_str().unwrap())
        .collect();
    assert_eq!(scopes, vec!["global", "project", "document"]);
    assert_eq!(snapshots[2]["scope_ref"], json!(post_id));

    // Immediate non-manual pass: unchanged content inside the 5-minute debounce.
    let second = sidecar.value("reanalyzeTaste", json!({}));
    assert_eq!(second["snapshots"].as_array().unwrap().len(), 0);

    // Manual unchanged pass returns existing immutable snapshots; no duplicates are written.
    let manual = sidecar.value("reanalyzeTaste", json!({"manual": true}));
    assert_eq!(manual["manual"], json!(true));
    assert_eq!(manual["snapshots"].as_array().unwrap().len(), 3);

    let updated = sidecar.value(
        "updatePost",
        json!({
            "post_id": post_id,
            "base_tx_id": created["tx_id"],
            "text": "A clearer second voice sentence with new diction."
        }),
    );
    assert!(updated["tx_id"].is_i64());

    // Still inside the debounce, so an ordinary scheduled pass skips the edited document.
    let debounced = sidecar.value(
        "reanalyzeTaste",
        json!({"scope": "document", "scope_ref": post_id}),
    );
    assert_eq!(debounced["checked"], json!(1));
    assert_eq!(debounced["snapshots"].as_array().unwrap().len(), 0);

    let refreshed = sidecar.value(
        "reanalyzeTaste",
        json!({"scope": "document", "scope_ref": post_id, "manual": true}),
    );
    assert_eq!(refreshed["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(refreshed["snapshots"][0]["scope"], json!("document"));
    assert_eq!(refreshed["snapshots"][0]["scope_ref"], json!(post_id));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
    let vault = Vault::open(&db, Key::from_bytes([0xAA; 32])).unwrap();
    assert_eq!(vault.list_taste_snapshots().unwrap().len(), 4);
    vault.close().unwrap();
}

#[test]
fn sidecar_lineage_prepare_and_commit_store_one_strict_classification() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("lineage.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x77));
    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Old phrase about courage."}),
    );
    let post_id = created["post_id"].as_str().unwrap().to_string();
    let node_id = {
        let state = sidecar.value("state", json!({}));
        find_post(&state, &post_id)["nodes"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let updated = sidecar.value(
        "updatePost",
        json!({
            "post_id": post_id,
            "base_tx_id": created["tx_id"],
            "text": "New phrase about restraint.",
            "nodes": [{
                "node_id": node_id,
                "ordinal": 0,
                "kind": "paragraph",
                "text": "New phrase about restraint.",
                "attribution_json": "[]"
            }]
        }),
    );
    let tx_id = updated["tx_id"].as_i64().unwrap();
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());

    let vault = Vault::open(&db, Key::from_bytes([0x77; 32])).unwrap();
    let changes = vault.list_changes(&post_id, None).unwrap();
    let change: Value = serde_json::from_slice(&changes[1].change_bytes).unwrap();
    assert_eq!(change["lineage_edits"][0]["node_id"], json!(node_id));
    assert_eq!(
        change["lineage_edits"][0]["before_text"],
        json!("Old phrase about courage.")
    );
    assert_eq!(
        change["lineage_edits"][0]["after_text"],
        json!("New phrase about restraint.")
    );
    let snapshot: DiffSnapshot = serde_json::from_value(json!({
        "schema": "stet.burst.v1",
        "post_id": post_id,
        "node_id": node_id,
        "tx_first": tx_id,
        "tx_last": tx_id,
        "t_start_hw_us": 1_000_000,
        "t_end_hw_us": 2_000_000,
        "close_reason": "big_delete",
        "chars_inserted": 0,
        "chars_deleted": 21,
        "del_ins_ratio": null,
        "rewrite_count": 0,
        "undo_count": 0,
        "redo_count": 0,
        "undo_redo_oscillations": 0,
        "dwell": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "flight": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "rollover_count": 0,
        "rollover_rate": null,
        "rhythm_breaks": 0,
        "stall_gaps": 0,
        "max_gap_us": 0,
        "high_friction": true,
        "thresholds": {
            "pause_us": 4000000,
            "big_delete_chars": 20,
            "rewrite_window_us": 600000000,
            "stall_gap_us": 1500000,
            "rhythm_break_floor_us": 500000,
            "rhythm_break_factor": 2,
            "high_friction_min_chars_inserted": 40,
            "high_friction_del_ins_ratio": 0.5,
            "high_friction_rewrite_count": 3,
            "high_friction_oscillations": 2,
            "high_friction_rhythm_breaks": 3,
            "high_friction_stall_gaps": 2
        }
    }))
    .unwrap();
    vault
        .insert_burst(NewBurst {
            post_id: post_id.clone(),
            node_id: node_id.clone(),
            tx_first: tx_id,
            tx_last: tx_id,
            t_start_hw_us: snapshot.t_start_hw_us as i64,
            t_end_hw_us: snapshot.t_end_hw_us as i64,
            close_reason: StoreCloseReason::BigDelete,
            high_friction: true,
            snapshot_json: serde_json::to_string(&snapshot).unwrap(),
            created_at: 1_000,
        })
        .unwrap();
    let burst_id = vault.list_bursts(&post_id).unwrap()[0].burst_id;
    vault.close().unwrap();

    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x77));
    let prepared = sidecar.value(
        "lineagePrepare",
        json!({"post_id": post_id, "burst_id": burst_id}),
    );
    assert_eq!(
        prepared["eligible"],
        json!(true),
        "lineage prepare: {prepared}"
    );
    assert_eq!(prepared["request"]["node_id"], json!(node_id));
    assert_eq!(
        prepared["request"]["before_text"],
        json!("Old phrase about courage.")
    );
    assert_eq!(
        prepared["request"]["after_text"],
        json!("New phrase about restraint.")
    );
    let token = prepared["token"].as_str().unwrap().to_string();
    let reply = json!({
        "action": "lineage",
        "kind": "refinement",
        "summary": "The revision tightened the sentence.",
        "detail": {"test": true}
    })
    .to_string();
    let committed = sidecar.value("lineageCommit", json!({"token": token, "raw_reply": reply}));
    assert_eq!(
        committed["stored"],
        json!(true),
        "lineage commit: {committed}"
    );
    assert_eq!(committed["outcome"], json!("stored"));

    let again = sidecar.value(
        "lineagePrepare",
        json!({"post_id": post_id, "burst_id": burst_id}),
    );
    assert_eq!(again["eligible"], json!(false));
    assert_eq!(again["reason"], json!("already_classified"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
    let vault = Vault::open(&db, Key::from_bytes([0x77; 32])).unwrap();
    let rows = vault.list_lineage_nodes(&post_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].burst_id, burst_id);
    assert_eq!(rows[0].before_text, "Old phrase about courage.");
    assert_eq!(rows[0].after_text, "New phrase about restraint.");
    vault.close().unwrap();
}

#[test]
fn sidecar_active_prepare_uses_elapsed_time_for_stall_bridge_after_a_pause_burst() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("stall.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x66));
    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "First paragraph."}),
    );
    let post_id = created["post_id"].as_str().unwrap().to_string();
    let first_node = {
        let state = sidecar.value("state", json!({}));
        find_post(&state, &post_id)["nodes"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let updated = sidecar.value(
        "updatePost",
        json!({
            "post_id": post_id,
            "base_tx_id": created["tx_id"],
            "text": "First paragraph.\n\nSecond paragraph.",
            "nodes": [
                {
                    "node_id": first_node,
                    "ordinal": 0,
                    "kind": "paragraph",
                    "text": "First paragraph.",
                    "attribution_json": "[]"
                },
                {
                    "node_id": "n_second_stall",
                    "ordinal": 1,
                    "kind": "paragraph",
                    "text": "Second paragraph.",
                    "attribution_json": "[]"
                }
            ]
        }),
    );
    let tx_id = updated["tx_id"].as_i64().unwrap();
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());

    let vault = Vault::open(&db, Key::from_bytes([0x66; 32])).unwrap();
    let snapshot: DiffSnapshot = serde_json::from_value(json!({
        "schema": "stet.burst.v1",
        "post_id": post_id,
        "node_id": first_node,
        "tx_first": tx_id,
        "tx_last": tx_id,
        "t_start_hw_us": 1_000_000,
        "t_end_hw_us": 2_000_000,
        "close_reason": "pause",
        "chars_inserted": 0,
        "chars_deleted": 0,
        "del_ins_ratio": null,
        "rewrite_count": 0,
        "undo_count": 0,
        "redo_count": 0,
        "undo_redo_oscillations": 0,
        "dwell": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "flight": {"n": 0, "min_us": null, "p50_us": null, "p95_us": null, "max_us": null},
        "rollover_count": 0,
        "rollover_rate": null,
        "rhythm_breaks": 0,
        "stall_gaps": 0,
        "max_gap_us": 0,
        "high_friction": false,
        "thresholds": {
            "pause_us": 4000000,
            "big_delete_chars": 20,
            "rewrite_window_us": 600000000,
            "stall_gap_us": 1500000,
            "rhythm_break_floor_us": 500000,
            "rhythm_break_factor": 2,
            "high_friction_min_chars_inserted": 40,
            "high_friction_del_ins_ratio": 0.5,
            "high_friction_rewrite_count": 3,
            "high_friction_oscillations": 2,
            "high_friction_rhythm_breaks": 3,
            "high_friction_stall_gaps": 2
        }
    }))
    .unwrap();
    vault
        .insert_burst(NewBurst {
            post_id: post_id.clone(),
            node_id: first_node.clone(),
            tx_first: tx_id,
            tx_last: tx_id,
            t_start_hw_us: snapshot.t_start_hw_us as i64,
            t_end_hw_us: snapshot.t_end_hw_us as i64,
            close_reason: StoreCloseReason::Pause,
            high_friction: false,
            snapshot_json: serde_json::to_string(&snapshot).unwrap(),
            created_at: 1_000,
        })
        .unwrap();
    let burst_id = vault.list_bursts(&post_id).unwrap()[0].burst_id;
    vault.close().unwrap();

    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x66));
    sidecar.value("setActiveProfile", json!({"profile": "revising"}));
    let prepared = sidecar.value(
        "activePrepare",
        json!({"post_id": post_id, "burst_id": burst_id}),
    );
    assert_eq!(
        prepared["claimed"],
        json!(true),
        "stall prepare: {prepared}"
    );
    assert_eq!(prepared["claim"]["recipe"], json!("stall_bridge"));
    let token = prepared["claim_token"].as_str().unwrap();
    let aborted = sidecar.value(
        "activeAbort",
        json!({"claim_token": token, "post_id": post_id}),
    );
    assert_eq!(aborted["aborted"], json!(true));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_active_mode_phases_persist_one_card_and_refuse_a_replayed_burst() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("active.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x55));
    assert_eq!(
        sidecar.value("state", json!({}))["active_profile"],
        json!("summoned")
    );
    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Initial line with a useful contrast."}),
    );
    let post_id = created["post_id"].as_str().unwrap().to_string();
    let tx_id = created["tx_id"].as_i64().unwrap();
    let node_id = {
        let state = sidecar.value("state", json!({}));
        find_post(&state, &post_id)["nodes"][0]["node_id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());

    // Seed the deterministic L2 trigger; this is the same big-delete shape as wp4_gate.
    let vault = Vault::open(&db, Key::from_bytes([0x55; 32])).unwrap();
    let event = BurstEvent {
        post_id: post_id.clone(),
        node_id: Some(node_id.clone()),
        tx_id: Some(tx_id),
        hw_ts_us: 100,
        pulse: None,
        edit: Some(L1Edit {
            inserted: String::new(),
            deleted: "x".repeat(21),
        }),
        signals: StructuralSignals::default(),
    };
    let snapshots = analyze(&[event], &BurstThresholds::default(), 100);
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];
    let close_reason = StoreCloseReason::parse(
        serde_json::to_value(snapshot.close_reason)
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    vault
        .insert_burst(NewBurst {
            post_id: post_id.clone(),
            node_id: node_id.clone(),
            tx_first: snapshot.tx_first.unwrap(),
            tx_last: snapshot.tx_last.unwrap(),
            t_start_hw_us: snapshot.t_start_hw_us as i64,
            t_end_hw_us: snapshot.t_end_hw_us as i64,
            close_reason,
            high_friction: snapshot.high_friction,
            snapshot_json: serde_json::to_string(snapshot).unwrap(),
            created_at: 1_000,
        })
        .unwrap();
    let burst_id = vault.list_bursts(&post_id).unwrap()[0].burst_id;
    vault.close().unwrap();

    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x55));
    assert_eq!(
        sidecar.value("setActiveProfile", json!({"profile": "revising"}))["active_profile"],
        json!("revising")
    );
    assert_eq!(
        sidecar.value("state", json!({}))["active_profile"],
        json!("revising")
    );
    let prepared = sidecar.value(
        "activePrepare",
        json!({"post_id": post_id, "burst_id": burst_id}),
    );
    assert_eq!(prepared["claimed"], json!(true), "prepare: {prepared}");
    assert_eq!(prepared["claim"]["recipe"], json!("cut_check"));
    assert_eq!(
        prepared["claim"]["target_text"],
        json!("Initial line with a useful contrast.")
    );
    assert_eq!(prepared["claim"]["allowed_burst_ids"], json!([burst_id]));
    let token = prepared["claim_token"].as_str().unwrap().to_string();
    let card = json!({
        "action": "CARD",
        "card": {
            "kind": "comment",
            "target_node_id": node_id,
            "body": "This cut removed a useful contrast.",
            "rationale": "The removed contrast may carry into the next paragraph.",
            "evidence": {"lineage_ids": [], "burst_ids": [burst_id]}
        }
    });

    let gate = sidecar.value(
        "activeAdvanceGate",
        json!({"claim_token": token, "post_id": post_id, "raw_reply": card.to_string()}),
    );
    assert_eq!(gate["proceed"], json!(true), "gate: {gate}");
    let committed = sidecar.value(
        "activeCommitDraft",
        json!({"claim_token": token, "post_id": post_id, "raw_reply": card.to_string()}),
    );
    assert_eq!(committed["committed"], json!(true), "draft: {committed}");
    assert_eq!(committed["card"]["status"], json!("proposed"));
    assert_eq!(committed["card"]["recipe"], json!("cut_check"));
    assert_eq!(committed["card"]["target_node_id"], json!(node_id));

    let state = sidecar.value("state", json!({}));
    assert_eq!(state["cards"].as_array().unwrap().len(), 1);
    assert_eq!(
        find_post(&state, &post_id)["nodes"][0]["text"],
        json!("Initial line with a useful contrast."),
        "a proposed card never writes the post body"
    );
    let again = sidecar.value(
        "activePrepare",
        json!({"post_id": post_id, "burst_id": burst_id}),
    );
    assert_eq!(again["claimed"], json!(false));
    assert_eq!(again["outcome"]["outcome"], json!("already_claimed"));
    let missing = sidecar.value(
        "activeCommitDraft",
        json!({"claim_token": "ac_missing", "post_id": post_id, "raw_reply": card.to_string()}),
    );
    assert_eq!(missing["committed"], json!(false));
    assert_eq!(missing["outcome"]["outcome"], json!("unknown_claim"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_ingest_pulse_closes_a_trailing_burst_at_the_idle_batch_flush() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x77));

    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Idle flush target."}),
    );
    let post_id = created["post_id"].as_str().expect("post_id").to_string();
    let state = sidecar.value("state", json!({}));
    let node_id = find_post(&state, &post_id)["nodes"][0]["node_id"]
        .as_str()
        .expect("node_id")
        .to_string();

    let session = "session-idle";
    let batch = pulse_batch(
        &post_id,
        session,
        1,
        9_000_001,
        vec![pulse_event(
            &post_id,
            session,
            Some(&node_id),
            1,
            1_000_000,
            "keydown",
            key_event_payload("keydown"),
        )],
    );
    let ingested = sidecar.value("ingestPulse", json!({"post_id": post_id, "batch": batch}));
    assert_eq!(ingested["accepted"], json!(true));
    let ids = ingested["burst_ids"].as_array().expect("burst_ids array");
    assert_eq!(ids.len(), 1, "the idle flush closes the trailing burst");

    let state = sidecar.value("state", json!({}));
    let bursts = state["bursts"].as_array().expect("bursts array");
    assert_eq!(bursts.len(), 1);
    assert_eq!(bursts[0]["close_reason"], json!("pause"));
    assert_eq!(bursts[0]["t_start_hw_us"], json!(1_000_000));
    assert_eq!(bursts[0]["t_end_hw_us"], json!(1_000_000));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn set_post_visibility_is_human_only_and_leaves_parent_children_and_edges_untouched() {
    let directory = tempfile::tempdir().expect("tempdir");
    let vault = Vault::open(
        directory.path().join("visibility.sqlite"),
        Key::from_bytes([0x66; 32]),
    )
    .expect("open vault");

    let human = [0x01; 32];
    let bot = [0x02; 32];
    vault
        .create_actor(NewActor {
            pubkey: human,
            kind: ActorKind::Human,
            label: "human author".into(),
            parent_pubkey: None,
            created_at: 1,
        })
        .expect("create human");
    vault
        .create_actor(NewActor {
            pubkey: bot,
            kind: ActorKind::Bot,
            label: "bot".into(),
            parent_pubkey: Some(human),
            created_at: 2,
        })
        .expect("create bot");

    for (post_id, parent) in [
        ("p_root", None),
        ("p_child", Some("p_root")),
        ("p_grandchild", Some("p_child")),
        ("p_other", None),
    ] {
        vault
            .create_post(NewPost {
                post_id: post_id.into(),
                parent_post_id: parent.map(str::to_string),
                author_pubkey: human,
                board: "board".into(),
                visibility: Visibility::Open,
                vault_only: false,
                created_at: 10,
            })
            .expect("create post");
    }
    vault
        .create_edge(NewEdge {
            edge_id: "e_child_other".into(),
            source_post_id: "p_child".into(),
            target_post_id: "p_other".into(),
            edge_type: "supports".into(),
            author_pubkey: human,
            rationale: "kept".into(),
            status: None,
            anchor_node_id: None,
            data_json: "{}".into(),
            created_at: 20,
        })
        .expect("create edge");

    let before_posts = vault.list_posts().expect("list posts");
    let before_edges = vault.list_edges().expect("list edges");

    let refused = vault.set_post_visibility("p_child", &bot, Visibility::Pruned);
    assert!(matches!(refused, Err(StoreError::VisibilityRequiresHuman)));
    let missing_actor = vault.set_post_visibility("p_child", &[0x99; 32], Visibility::Pruned);
    assert!(matches!(missing_actor, Err(StoreError::ActorNotFound(_))));
    let missing_post = vault.set_post_visibility("p_nope", &human, Visibility::Pruned);
    assert!(matches!(missing_post, Err(StoreError::PostNotFound(_))));

    vault
        .set_post_visibility("p_child", &human, Visibility::Pruned)
        .expect("human can change visibility");

    let child = vault
        .get_post("p_child")
        .expect("read child")
        .expect("child exists");
    assert_eq!(child.visibility, Visibility::Pruned);
    assert_eq!(child.parent_post_id.as_deref(), Some("p_root"));

    // Every other post column and row is unchanged, including children, parents, and edges.
    let after_posts = vault.list_posts().expect("list posts");
    assert_eq!(after_posts.len(), before_posts.len());
    for (before, after) in before_posts.iter().zip(after_posts.iter()) {
        let mut expected = before.clone();
        if before.post_id == "p_child" {
            expected.visibility = Visibility::Pruned;
        }
        assert_eq!(
            &expected, after,
            "unexpected post change for {}",
            before.post_id
        );
    }
    assert_eq!(vault.list_edges().expect("list edges"), before_edges);

    let grandchild = vault
        .get_post("p_grandchild")
        .expect("read grandchild")
        .expect("grandchild exists");
    assert_eq!(grandchild.parent_post_id.as_deref(), Some("p_child"));
}

#[test]
fn sidecar_update_post_saves_nodes_and_rejects_a_stale_base() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x77));

    let created = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "First version."}),
    );
    let post_id = created["post_id"].as_str().expect("post id").to_string();
    let first_tx = created["tx_id"].as_i64().expect("first tx");
    let state = sidecar.value("state", json!({}));
    let first_node = find_post(&state, &post_id)["nodes"][0]["node_id"]
        .as_str()
        .expect("first node id")
        .to_string();

    let updated = sidecar.value(
        "updatePost",
        json!({
            "post_id": post_id,
            "base_tx_id": first_tx,
            "text": "Heading\n\nSecond paragraph.",
            "nodes": [
                {
                    "node_id": first_node,
                    "ordinal": 0,
                    "kind": "heading",
                    "text": "Heading",
                    "attribution_json": "[]"
                },
                {
                    "node_id": "n_injected_second",
                    "ordinal": 1,
                    "kind": "paragraph",
                    "text": "Second paragraph.",
                    "attribution_json": "[]"
                }
            ]
        }),
    );
    assert_eq!(updated["post_id"], json!(post_id));
    let second_tx = updated["tx_id"].as_i64().expect("second tx");
    assert!(second_tx > first_tx);

    let state = sidecar.value("state", json!({}));
    let post = find_post(&state, &post_id);
    assert_eq!(post["tx_id"], json!(second_tx));
    let nodes = post["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["node_id"], json!(first_node));
    assert_eq!(nodes[0]["kind"], json!("heading"));
    assert_eq!(nodes[0]["text"], json!("Heading"));
    assert_eq!(nodes[1]["node_id"], json!("n_injected_second"));
    assert_eq!(nodes[1]["text"], json!("Second paragraph."));
    assert_eq!(nodes[1]["tx_id"], json!(second_tx));

    // A stale tab tries to save from the first revision: the store rejects it and leaves the
    // second revision's text projection untouched.
    let stale = sidecar.request(
        "updatePost",
        json!({"post_id": post_id, "base_tx_id": first_tx, "text": "stale overwrite"}),
    );
    assert_eq!(stale["ok"], json!(false), "stale save must fail: {stale}");
    assert_eq!(stale["error"]["code"], json!("stale_base"));
    let state = sidecar.value("state", json!({}));
    assert_eq!(
        find_post(&state, &post_id)["nodes"][0]["text"],
        json!("Heading")
    );
    assert_eq!(find_post(&state, &post_id)["tx_id"], json!(second_tx));

    // An empty projection is allowed: an edited post can be cleared.
    let cleared = sidecar.value(
        "updatePost",
        json!({"post_id": post_id, "base_tx_id": second_tx, "text": "", "nodes": []}),
    );
    let third_tx = cleared["tx_id"].as_i64().expect("third tx");
    assert!(third_tx > second_tx);
    let state = sidecar.value("state", json!({}));
    assert_eq!(find_post(&state, &post_id)["nodes"], json!([]));

    let missing = sidecar.request(
        "updatePost",
        json!({"post_id": "p_missing", "base_tx_id": null, "text": "x"}),
    );
    assert_eq!(missing["error"]["code"], json!("post_not_found"));

    let invalid = sidecar.request(
        "updatePost",
        json!({
            "post_id": post_id,
            "base_tx_id": third_tx,
            "text": "duplicate",
            "nodes": [
                {"node_id": "n_dup", "ordinal": 0, "kind": "paragraph", "text": "a"},
                {"node_id": "n_dup", "ordinal": 1, "kind": "paragraph", "text": "b"}
            ]
        }),
    );
    assert_eq!(invalid["ok"], json!(false));
    assert_eq!(invalid["error"]["code"], json!("invalid_params"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_create_edge_is_first_class_and_enforces_thread_shape() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x31));

    let a = sidecar.value("createPost", json!({"parent_post_id": null, "text": "A"}));
    let b = sidecar.value("createPost", json!({"parent_post_id": null, "text": "B"}));
    let c = sidecar.value("createPost", json!({"parent_post_id": null, "text": "C"}));
    let thread = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Thread"}),
    );
    let tag = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "grace"}),
    );
    let a_id = a["post_id"].as_str().expect("a id");
    let b_id = b["post_id"].as_str().expect("b id");
    let c_id = c["post_id"].as_str().expect("c id");
    let thread_id = thread["post_id"].as_str().expect("thread id");
    let tag_id = tag["post_id"].as_str().expect("tag id");

    let starts = sidecar.value(
        "createEdge",
        json!({"source_post_id": thread_id, "target_post_id": a_id, "edge_type": "starts"}),
    );
    assert!(starts["edge_id"]
        .as_str()
        .expect("edge id")
        .starts_with("e_"));
    assert_eq!(starts["source_post_id"], json!(thread_id));
    assert_eq!(starts["target_post_id"], json!(a_id));
    assert_eq!(starts["edge_type"], json!("starts"));
    assert_eq!(starts["status"], json!("canon"));

    let ab = sidecar.value(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "next", "rationale": "read first"}),
    );
    assert_eq!(ab["rationale"], json!("read first"));
    let bc = sidecar.value(
        "createEdge",
        json!({"source_post_id": b_id, "target_post_id": c_id, "edge_type": "next"}),
    );
    assert_eq!(bc["status"], json!("canon"));

    // One outgoing next per source: a -> b is already canonical.
    let second_out = sidecar.request(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": c_id, "edge_type": "next"}),
    );
    assert_eq!(second_out["ok"], json!(false));
    assert_eq!(second_out["error"]["code"], json!("edge_conflict"));

    // a -> b -> c exists; c -> a would close a thread cycle.
    let cycle = sidecar.request(
        "createEdge",
        json!({"source_post_id": c_id, "target_post_id": a_id, "edge_type": "next"}),
    );
    assert_eq!(cycle["ok"], json!(false));
    assert_eq!(cycle["error"]["code"], json!("edge_conflict"));

    // One starts arrow per thread source.
    let second_starts = sidecar.request(
        "createEdge",
        json!({"source_post_id": thread_id, "target_post_id": b_id, "edge_type": "starts"}),
    );
    assert_eq!(second_starts["ok"], json!(false));
    assert_eq!(second_starts["error"]["code"], json!("edge_conflict"));

    // `tag` was dissolved into `subtag_of` in v6: the store refuses it for every status.
    let retired = sidecar.request(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": tag_id, "edge_type": "tag"}),
    );
    assert_eq!(retired["ok"], json!(false));
    assert_eq!(retired["error"]["code"], json!("invalid_input"));
    assert!(retired["error"]["message"]
        .as_str()
        .expect("message")
        .contains("subtag_of"));

    // The concept itself is a trivial post; a filing arrow points into it and may repeat from
    // other posts (several parents are fine, only cycles are not).
    let tagged = sidecar.value(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": tag_id, "edge_type": "subtag_of", "rationale": "topic"}),
    );
    assert_eq!(tagged["edge_type"], json!("subtag_of"));
    let tagged_again = sidecar.value(
        "createEdge",
        json!({"source_post_id": b_id, "target_post_id": tag_id, "edge_type": "subtag_of"}),
    );
    assert_ne!(tagged["edge_id"], tagged_again["edge_id"]);
    let filed_back = sidecar.request(
        "createEdge",
        json!({"source_post_id": tag_id, "target_post_id": b_id, "edge_type": "subtag_of"}),
    );
    assert_eq!(filed_back["ok"], json!(false));
    assert_eq!(filed_back["error"]["code"], json!("edge_conflict"));

    let missing = sidecar.request(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": "p_missing", "edge_type": "subtag_of"}),
    );
    assert_eq!(missing["error"]["code"], json!("post_not_found"));
    let self_edge = sidecar.request(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": a_id, "edge_type": "subtag_of"}),
    );
    assert_eq!(self_edge["error"]["code"], json!("invalid_params"));

    let state = sidecar.value("state", json!({}));
    let edges = state["edges"].as_array().expect("edges array");
    assert_eq!(edges.len(), 5);
    let rendered = edges
        .iter()
        .find(|edge| edge["edge_id"] == tagged["edge_id"])
        .expect("tag edge in state");
    assert_eq!(rendered["source_post_id"], json!(a_id));
    assert_eq!(rendered["target_post_id"], json!(tag_id));
    assert_eq!(rendered["rationale"], json!("topic"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_propose_edge_is_proposed_and_human_sets_standing() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x41));

    let initial = sidecar.value("state", json!({}));
    let human = initial["author_pubkey"]
        .as_str()
        .expect("human pubkey")
        .to_string();
    let a = sidecar.value("createPost", json!({"parent_post_id": null, "text": "A"}));
    let b = sidecar.value("createPost", json!({"parent_post_id": null, "text": "B"}));
    let c = sidecar.value("createPost", json!({"parent_post_id": null, "text": "C"}));
    let tag = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "grace"}),
    );
    let a_id = a["post_id"].as_str().expect("a id");
    let b_id = b["post_id"].as_str().expect("b id");
    let c_id = c["post_id"].as_str().expect("c id");
    let tag_id = tag["post_id"].as_str().expect("tag id");

    let filed_arrow = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": tag_id, "edge_type": "subtag_of", "rationale": "agent's reading"}),
    );
    assert_eq!(filed_arrow["status"], json!("proposed"));
    assert_eq!(filed_arrow["rationale"], json!("agent's reading"));
    assert_ne!(
        filed_arrow["author_pubkey"],
        json!(human),
        "a proposal is bot-authored"
    );
    let bot = filed_arrow["author_pubkey"]
        .as_str()
        .expect("bot pubkey")
        .to_string();

    let canon = sidecar.value(
        "setEdgeStatus",
        json!({"edge_id": filed_arrow["edge_id"], "status": "canon"}),
    );
    assert_eq!(canon["status"], json!("canon"));

    // A proposal is active and holds the source's one `next` slot until a human prunes it.
    let next_b = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "next"}),
    );
    let early_next_c = sidecar.request(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": c_id, "edge_type": "next"}),
    );
    assert_eq!(next_b["status"], json!("proposed"));
    assert_eq!(early_next_c["ok"], json!(false));
    assert_eq!(early_next_c["error"]["code"], json!("edge_conflict"));
    assert_eq!(
        next_b["author_pubkey"],
        json!(bot),
        "the local bot actor is stable"
    );

    let first = sidecar.value(
        "setEdgeStatus",
        json!({"edge_id": next_b["edge_id"], "status": "canon"}),
    );
    assert_eq!(first["status"], json!("canon"));
    sidecar.value(
        "setEdgeStatus",
        json!({"edge_id": next_b["edge_id"], "status": "pruned"}),
    );
    let next_c = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": c_id, "edge_type": "next"}),
    );
    assert_eq!(
        next_c["status"],
        json!("proposed"),
        "pruning frees the next slot"
    );
    let second = sidecar.value(
        "setEdgeStatus",
        json!({"edge_id": next_c["edge_id"], "status": "canon"}),
    );
    assert_eq!(second["status"], json!("canon"));
    // Re-lighting the pruned Arrow now collides with the live one; it stays pruned.
    let relit = sidecar.request(
        "setEdgeStatus",
        json!({"edge_id": next_b["edge_id"], "status": "canon"}),
    );
    assert_eq!(relit["ok"], json!(false));
    assert_eq!(relit["error"]["code"], json!("edge_conflict"));
    let state = sidecar.value("state", json!({}));
    let status_of = |edge_id: &Value| -> Value {
        state["edges"]
            .as_array()
            .expect("edges array")
            .iter()
            .find(|edge| edge["edge_id"] == *edge_id)
            .expect("edge in state")["status"]
            .clone()
    };
    assert_eq!(status_of(&next_b["edge_id"]), json!("pruned"));
    assert_eq!(status_of(&next_c["edge_id"]), json!("canon"));

    let invalid = sidecar.request(
        "setEdgeStatus",
        json!({"edge_id": next_c["edge_id"], "status": "approved"}),
    );
    assert_eq!(invalid["ok"], json!(false));
    assert_eq!(invalid["error"]["code"], json!("invalid_params"));
    let missing = sidecar.request(
        "setEdgeStatus",
        json!({"edge_id": "e_missing", "status": "canon"}),
    );
    assert_eq!(missing["error"]["code"], json!("edge_not_found"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_edge_votes_and_walks_are_aggregated_in_state() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x51));

    let a = sidecar.value("createPost", json!({"parent_post_id": null, "text": "A"}));
    let b = sidecar.value("createPost", json!({"parent_post_id": null, "text": "B"}));
    let a_id = a["post_id"].as_str().expect("a id");
    let b_id = b["post_id"].as_str().expect("b id");
    let created = sidecar.value(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "subtag_of"}),
    );
    let edge_id = created["edge_id"].as_str().expect("edge id");
    assert_eq!(created["votes"]["score"], json!(0));
    assert_eq!(created["walks"]["total"], json!(0));

    let up = sidecar.value("voteEdge", json!({"edge_id": edge_id, "value": 1}));
    assert_eq!(
        up["votes"],
        json!({"up": 1, "down": 0, "score": 1, "mine": 1})
    );
    let down = sidecar.value("voteEdge", json!({"edge_id": edge_id, "value": -1}));
    assert_eq!(
        down["votes"],
        json!({"up": 0, "down": 1, "score": -1, "mine": -1})
    );
    let cleared = sidecar.value("voteEdge", json!({"edge_id": edge_id, "value": 0}));
    assert_eq!(
        cleared["votes"],
        json!({"up": 0, "down": 0, "score": 0, "mine": 0})
    );

    sidecar.value(
        "recordEdgeWalk",
        json!({"edge_id": edge_id, "direction": "out"}),
    );
    sidecar.value(
        "recordEdgeWalk",
        json!({"edge_id": edge_id, "direction": "out"}),
    );
    let walked = sidecar.value(
        "recordEdgeWalk",
        json!({"edge_id": edge_id, "direction": "in"}),
    );
    assert_eq!(walked["walks"], json!({"out": 2, "in": 1, "total": 3}));

    let state = sidecar.value("state", json!({}));
    let edge = state["edges"]
        .as_array()
        .expect("edges array")
        .iter()
        .find(|edge| edge["edge_id"] == json!(edge_id))
        .expect("edge in state");
    assert_eq!(edge["votes"]["score"], json!(0));
    assert_eq!(edge["walks"]["total"], json!(3));

    let bad_value = sidecar.request("voteEdge", json!({"edge_id": edge_id, "value": 2}));
    assert_eq!(bad_value["error"]["code"], json!("invalid_params"));
    let bad_direction = sidecar.request(
        "recordEdgeWalk",
        json!({"edge_id": edge_id, "direction": "sideways"}),
    );
    assert_eq!(bad_direction["error"]["code"], json!("invalid_params"));
    let missing = sidecar.request("voteEdge", json!({"edge_id": "e_missing", "value": 1}));
    assert_eq!(missing["error"]["code"], json!("edge_not_found"));

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_agent_state_hides_private_and_pruned_rows_and_refuses_bot_arrows_into_private_posts() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    // Seed a private subtree before the sidecar owns the file: `p_secret` is vault_only and
    // `p_secret_child` inherits the closure through its parent.
    let seed_human = [0x11; 32];
    {
        let vault = Vault::open(&db, Key::from_bytes([0x71; 32])).expect("open vault");
        vault
            .create_actor(NewActor {
                pubkey: seed_human,
                kind: ActorKind::Human,
                label: "seeded human".into(),
                parent_pubkey: None,
                created_at: 1,
            })
            .expect("seed actor");
        for (post_id, parent, vault_only) in [
            ("p_secret", None, true),
            ("p_secret_child", Some("p_secret"), false),
        ] {
            vault
                .create_post(NewPost {
                    post_id: post_id.into(),
                    parent_post_id: parent.map(str::to_string),
                    author_pubkey: seed_human,
                    board: "stet".into(),
                    visibility: Visibility::Canon,
                    vault_only,
                    created_at: 10,
                })
                .expect("seed post");
        }
        vault.close().expect("close seed vault");
    }

    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x71));
    let a = sidecar.value("createPost", json!({"parent_post_id": null, "text": "A"}));
    let b = sidecar.value("createPost", json!({"parent_post_id": null, "text": "B"}));
    let c = sidecar.value("createPost", json!({"parent_post_id": null, "text": "C"}));
    let a_id = a["post_id"].as_str().expect("a id").to_string();
    let b_id = b["post_id"].as_str().expect("b id").to_string();
    let c_id = c["post_id"].as_str().expect("c id").to_string();

    // The human's local UI may still draw an Arrow into a private post ...
    let human_edge = sidecar.value(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": "p_secret", "edge_type": "subtag_of"}),
    );
    assert_eq!(human_edge["status"], json!("canon"));
    // ... but the agent's bot may not touch either end of a vault_only closure.
    for (source, target) in [
        (b_id.as_str(), "p_secret"),
        (b_id.as_str(), "p_secret_child"),
        ("p_secret_child", c_id.as_str()),
    ] {
        let refused = sidecar.request(
            "proposeEdge",
            json!({"source_post_id": source, "target_post_id": target, "edge_type": "subtag_of"}),
        );
        assert_eq!(refused["ok"], json!(false), "{source} -> {target}");
        assert_eq!(
            refused["error"]["code"],
            json!("vault_only"),
            "{source} -> {target}"
        );
    }
    // Pruned is not private: a bot Arrow into a pruned post is stored, and a public Arrow
    // between two visible posts survives the agent view.
    sidecar.value("prunePost", json!({"post_id": b_id}));
    let into_pruned = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "supports"}),
    );
    assert_eq!(into_pruned["status"], json!("proposed"));
    let public = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": a_id, "target_post_id": c_id, "edge_type": "next", "rationale": "read a then c"}),
    );
    assert_eq!(public["status"], json!("proposed"));

    // `state` is the local UI's view and shows everything.
    let state = sidecar.value("state", json!({}));
    let post_ids = |value: &Value| -> Vec<String> {
        value["posts"]
            .as_array()
            .expect("posts array")
            .iter()
            .filter_map(|post| post["post_id"].as_str().map(str::to_string))
            .collect()
    };
    let mut local_ids = post_ids(&state);
    local_ids.sort();
    let mut expected_local = vec![
        a_id.clone(),
        b_id.clone(),
        c_id.clone(),
        "p_secret".into(),
        "p_secret_child".into(),
    ];
    expected_local.sort();
    assert_eq!(local_ids, expected_local);
    assert_eq!(state["edges"].as_array().expect("edges").len(), 3);
    assert_eq!(state["bursts"].as_array().expect("bursts").len(), 0);

    // `agentState` is what the DSH read tools see: only exportable posts, and only Arrows whose
    // both endpoints are exportable. The private subtree, the pruned post, and every Arrow that
    // touches either are gone; bursts and cards are not part of the agent surface.
    let agent = sidecar.value("agentState", json!({}));
    let mut agent_ids = post_ids(&agent);
    agent_ids.sort();
    let mut expected_agent = vec![a_id.clone(), c_id.clone()];
    expected_agent.sort();
    assert_eq!(agent_ids, expected_agent);
    let agent_edges = agent["edges"].as_array().expect("agent edges").clone();
    assert_eq!(agent_edges.len(), 1);
    assert_eq!(agent_edges[0]["edge_id"], public["edge_id"]);
    assert_eq!(agent["author_pubkey"], state["author_pubkey"]);
    assert!(agent.get("bursts").is_none());
    assert!(agent.get("cards").is_none());
    let serialized = agent.to_string();
    assert!(
        !serialized.contains("p_secret"),
        "no private id leaks: {serialized}"
    );
    assert!(
        !serialized.contains(&b_id),
        "no pruned id leaks: {serialized}"
    );

    // The local UI keeps full access to its own state; nothing above changed stored rows.
    let again = sidecar.value("state", json!({}));
    assert_eq!(post_ids(&again).len(), 5);

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_edges_carry_anchor_and_data_json_and_posts_carry_v6_facets() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x61));

    let a = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Grace is unearned."}),
    );
    let b = sidecar.value(
        "createPost",
        json!({"parent_post_id": null, "text": "Virtue."}),
    );
    let a_id = a["post_id"].as_str().expect("a id").to_string();
    let b_id = b["post_id"].as_str().expect("b id").to_string();

    // createPost is untouched; the state read reports the v6 facet columns with their defaults.
    let state = sidecar.value("state", json!({}));
    let post_a = state["posts"]
        .as_array()
        .expect("posts array")
        .iter()
        .find(|post| post["post_id"] == json!(a_id))
        .expect("post a in state")
        .clone();
    assert_eq!(post_a["role"], json!("post"));
    assert_eq!(post_a["canonical_key"], json!(null));
    assert_eq!(post_a["data_json"], json!("{}"));
    assert_eq!(post_a["source_ref"], json!(null));
    assert_eq!(post_a["source_meta_json"], json!("{}"));
    let node_id = post_a["nodes"][0]["node_id"]
        .as_str()
        .expect("a first node")
        .to_string();

    // Defaults: no anchor, empty evidence object.
    let plain = sidecar.value(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "subtag_of"}),
    );
    assert_eq!(plain["anchor_node_id"], json!(null));
    assert_eq!(plain["data_json"], json!("{}"));

    // An anchored proposal with a JSON-object payload round-trips through the sidecar and state.
    let data = json!({"quote": "Grace is unearned.", "confidence": 0.82, "anchor": "source"});
    let anchored = sidecar.value(
        "proposeEdge",
        json!({
            "source_post_id": a_id,
            "target_post_id": b_id,
            "edge_type": "subtag_of",
            "rationale": "filed under virtue",
            "anchor_node_id": node_id,
            "data_json": data,
        }),
    );
    assert_eq!(anchored["status"], json!("proposed"));
    assert_eq!(anchored["anchor_node_id"], json!(node_id));
    assert_eq!(anchored["data_json"], json!(data.to_string()));
    assert_eq!(anchored["rationale"], json!("filed under virtue"));
    // Explicit nulls mean the same as omitting the fields.
    let nulled = sidecar.value(
        "createEdge",
        json!({"source_post_id": b_id, "target_post_id": a_id, "edge_type": "echoes",
               "anchor_node_id": null, "data_json": null}),
    );
    assert_eq!(nulled["anchor_node_id"], json!(null));
    assert_eq!(nulled["data_json"], json!("{}"));

    let state = sidecar.value("state", json!({}));
    let edges = state["edges"].as_array().expect("edges array");
    let stored = edges
        .iter()
        .find(|edge| edge["edge_id"] == anchored["edge_id"])
        .expect("anchored edge in state");
    assert_eq!(stored["anchor_node_id"], json!(node_id));
    assert_eq!(stored["data_json"], json!(data.to_string()));
    let posts = state["posts"].as_array().expect("posts array");
    let post = posts
        .iter()
        .find(|post| post["post_id"] == json!(a_id))
        .expect("post a in state");
    assert_eq!(post["role"], json!("post"));
    assert_eq!(post["source_ref"], json!(null));
    assert_eq!(post["source_meta_json"], json!("{}"));

    // Malformed params are rejected before anything is written.
    for (params, why) in [
        (
            json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "echoes", "data_json": [1, 2]}),
            "array data_json",
        ),
        (
            json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "echoes", "data_json": "text"}),
            "string data_json",
        ),
        (
            json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "echoes", "anchor_node_id": "   "}),
            "blank anchor",
        ),
        (
            json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "echoes", "anchor_node_id": 7}),
            "numeric anchor",
        ),
    ] {
        let refused = sidecar.request("createEdge", params);
        assert_eq!(refused["ok"], json!(false), "{why}");
        assert_eq!(refused["error"]["code"], json!("invalid_params"), "{why}");
    }
    // The same slot may not hold a second active Arrow: the store answers `edge_conflict` and
    // names the occupant (the unique index is only the backstop).
    let duplicate = sidecar.request(
        "createEdge",
        json!({"source_post_id": a_id, "target_post_id": b_id, "edge_type": "subtag_of", "anchor_node_id": node_id}),
    );
    assert_eq!(duplicate["ok"], json!(false));
    assert_eq!(duplicate["error"]["code"], json!("edge_conflict"));
    assert!(duplicate["error"]["message"]
        .as_str()
        .expect("message")
        .contains(
            &anchored["edge_id"]
                .as_str()
                .expect("anchored id")
                .to_string()
        ));
    let after = sidecar.value("state", json!({}));
    assert_eq!(after["edges"].as_array().unwrap().len(), 3);

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_import_dsh_turn_is_host_only_atomic_idempotent_and_validated() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x71));

    let author = sidecar.value("state", json!({}))["author_pubkey"]
        .as_str()
        .expect("author_pubkey")
        .to_string();
    let params = json!({
        "session_id": "sess_1",
        "turn": 0,
        "prompt_text": "What is grace?",
        "response_text": "Grace is unearned.\n\nIt precedes merit.",
        "started_at_ms": 1_700_000_000_000_i64,
        "ended_at_ms": 1_700_000_001_500_i64,
        "outcome": "completed",
        "prompt_event_seqs": [1],
        "response_event_seqs": [2, 4],
        "prompt_message_ids": ["m1"],
        "response_message_ids": ["m2", "m3"],
        "provider": "deepseek",
        "model": "glm-5.4",
        "extractor_version": "stet-dsh/0.1",
    });
    let first = sidecar.value("importDshTurn", params.clone());
    assert_eq!(first["already_imported"], json!(false));
    let prompt_id = first["prompt_post_id"]
        .as_str()
        .expect("prompt id")
        .to_string();
    let response_id = first["response_post_id"]
        .as_str()
        .expect("response id")
        .to_string();
    let answer_id = first["answer_edge_id"]
        .as_str()
        .expect("answer id")
        .to_string();
    assert!(prompt_id.starts_with("p_") && response_id.starts_with("p_"));
    assert!(answer_id.starts_with("e_"));
    assert_ne!(prompt_id, response_id);
    assert_eq!(
        first["next_edge_ids"].as_array().expect("next ids").len(),
        1
    );
    assert!(first["prompt_tx_id"].as_i64().unwrap() > 0);
    assert!(first["response_tx_id"].as_i64().unwrap() > 0);

    // The pair: board dsh, canon roots, the stable source refs, the prompt by the human actor,
    // the response by a different (bot) actor, and canon structural arrows authored by that bot.
    let state = sidecar.value("state", json!({}));
    assert_eq!(state["posts"].as_array().expect("posts").len(), 2);
    let prompt = find_post(&state, &prompt_id);
    let response = find_post(&state, &response_id);
    for post in [prompt, response] {
        assert_eq!(post["board"], json!("dsh"));
        assert_eq!(post["parent_post_id"], Value::Null);
        assert_eq!(post["visibility"], json!("canon"));
        assert_eq!(post["vault_only"], json!(false));
    }
    assert_eq!(prompt["role"], json!("dsh_prompt"));
    assert_eq!(prompt["author_pubkey"], json!(author));
    assert_eq!(prompt["source_ref"], json!("dsh:v1:sess_1:t0:prompt"));
    assert_eq!(prompt["nodes"].as_array().unwrap().len(), 1);
    assert_eq!(response["role"], json!("dsh_response"));
    let bot = response["author_pubkey"]
        .as_str()
        .expect("bot pubkey")
        .to_string();
    assert_ne!(
        bot, author,
        "the model's text is never attributed to the human"
    );
    assert_eq!(response["source_ref"], json!("dsh:v1:sess_1:t0:response"));
    assert_eq!(response["nodes"].as_array().unwrap().len(), 2);
    let prompt_meta: Value =
        serde_json::from_str(prompt["source_meta_json"].as_str().unwrap()).unwrap();
    assert_eq!(prompt_meta["session_id"], json!("sess_1"));
    assert_eq!(prompt_meta["turn"], json!(0));
    assert_eq!(prompt_meta["outcome"], json!("completed"));
    assert_eq!(prompt_meta["provider"], json!("deepseek"));
    assert_eq!(prompt_meta["model"], json!("glm-5.4"));
    assert_eq!(prompt_meta["extractor_version"], json!("stet-dsh/0.1"));
    assert_eq!(prompt_meta["event_seqs"], json!([1]));
    assert_eq!(prompt_meta["content_hash"].as_str().unwrap().len(), 64);

    let edges = state["edges"].as_array().expect("edges");
    assert_eq!(edges.len(), 2);
    for edge in edges {
        assert_eq!(edge["status"], json!("canon"));
        assert_eq!(edge["author_pubkey"], json!(bot));
        assert_eq!(
            serde_json::from_str::<Value>(edge["data_json"].as_str().unwrap()).unwrap()["origin"],
            json!("dsh_import")
        );
    }
    let answers = edges
        .iter()
        .find(|edge| edge["edge_id"] == json!(answer_id))
        .expect("answers arrow");
    assert_eq!(answers["edge_type"], json!("answers"));
    assert_eq!(answers["source_post_id"], json!(response_id));
    assert_eq!(answers["target_post_id"], json!(prompt_id));
    let pair = edges
        .iter()
        .find(|edge| edge["edge_type"] == json!("next"))
        .expect("pair next arrow");
    assert_eq!(pair["source_post_id"], json!(prompt_id));
    assert_eq!(pair["target_post_id"], json!(response_id));

    // The same call is a no-op returning the same ids.
    let again = sidecar.value("importDshTurn", params.clone());
    assert_eq!(
        again,
        json!({
            "prompt_post_id": prompt_id,
            "response_post_id": response_id,
            "prompt_tx_id": first["prompt_tx_id"],
            "response_tx_id": first["response_tx_id"],
            "answer_edge_id": answer_id,
            "next_edge_ids": first["next_edge_ids"],
            "already_imported": true,
        })
    );
    assert_eq!(
        sidecar.value("state", json!({}))["posts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Different text for an imported turn is a conflict; nothing is written.
    let mut changed = params.clone();
    changed["response_text"] = json!("Different.");
    let conflict = sidecar.request("importDshTurn", changed);
    assert_eq!(conflict["ok"], json!(false));
    assert_eq!(conflict["error"]["code"], json!("import_conflict"));
    assert!(conflict["error"]["message"]
        .as_str()
        .unwrap()
        .contains("dsh:v1:sess_1:t0:response"));

    // Malformed params are refused before anything is written.
    let valid = json!({
        "session_id": "s", "turn": 0, "prompt_text": "q", "response_text": "a",
        "started_at_ms": 1, "outcome": "completed",
    });
    let mut bad: Vec<(Value, &str)> = Vec::new();
    let mut without_session = valid.clone();
    without_session
        .as_object_mut()
        .unwrap()
        .remove("session_id");
    bad.push((without_session, "missing session_id"));
    let mut blank_session = valid.clone();
    blank_session["session_id"] = json!("  ");
    bad.push((blank_session, "blank session_id"));
    let mut negative_turn = valid.clone();
    negative_turn["turn"] = json!(-1);
    bad.push((negative_turn, "negative turn"));
    let mut blank_prompt = valid.clone();
    blank_prompt["prompt_text"] = json!("\n");
    bad.push((blank_prompt, "blank prompt"));
    let mut unknown_outcome = valid.clone();
    unknown_outcome["outcome"] = json!("finished");
    bad.push((unknown_outcome, "unknown outcome"));
    let mut negative_start = valid.clone();
    negative_start["started_at_ms"] = json!(-1);
    bad.push((negative_start, "negative started_at_ms"));
    let mut bad_seq = valid.clone();
    bad_seq["prompt_event_seqs"] = json!([1, "x"]);
    bad.push((bad_seq, "non-integer event seq"));
    let mut bad_provider = valid.clone();
    bad_provider["provider"] = json!(7);
    bad.push((bad_provider, "non-string provider"));
    let mut bad_end = valid.clone();
    bad_end["ended_at_ms"] = json!("1500");
    bad.push((bad_end, "non-integer ended_at_ms"));
    bad.push((json!({"turn": 0}), "nearly empty params"));
    for (params, why) in bad {
        let refused = sidecar.request("importDshTurn", params);
        assert_eq!(refused["ok"], json!(false), "{why}");
        assert_eq!(refused["error"]["code"], json!("invalid_params"), "{why}");
    }
    assert_eq!(
        sidecar.value("state", json!({}))["posts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A later turn chains `next` from the previous response; `ended_at_ms` defaults to
    // `started_at_ms`, blank optional strings are stored as absent, a missing extractor version
    // is recorded as "unknown", and every DSH `turn/end` reason is accepted.
    let second = sidecar.value(
        "importDshTurn",
        json!({
            "session_id": "sess_1",
            "turn": 1,
            "prompt_text": "And virtue?",
            "response_text": "Virtue.",
            "started_at_ms": 1_700_000_002_000_i64,
            "outcome": "max-tokens",
            "provider": "",
            "parent_session_id": null,
        }),
    );
    assert_eq!(second["already_imported"], json!(false));
    let next_ids = second["next_edge_ids"].as_array().expect("next ids");
    assert_eq!(next_ids.len(), 2);
    let state = sidecar.value("state", json!({}));
    let chain = state["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| edge["edge_id"] == next_ids[1])
        .expect("chain arrow");
    assert_eq!(chain["edge_type"], json!("next"));
    assert_eq!(chain["source_post_id"], json!(response_id));
    assert_eq!(chain["target_post_id"], second["prompt_post_id"]);
    assert_eq!(chain["status"], json!("canon"));
    let second_prompt = find_post(&state, second["prompt_post_id"].as_str().unwrap());
    assert_eq!(second_prompt["created_at"], json!(1_700_000_002_000_i64));
    let second_meta: Value =
        serde_json::from_str(second_prompt["source_meta_json"].as_str().unwrap()).unwrap();
    assert_eq!(second_meta["provider"], Value::Null);
    assert_eq!(second_meta["parent_session_id"], Value::Null);
    assert_eq!(second_meta["extractor_version"], json!("unknown"));
    assert_eq!(second_meta["outcome"], json!("max-tokens"));
    assert_eq!(second_meta["event_seqs"], json!([]));
    assert_eq!(state["posts"].as_array().unwrap().len(), 4);
    assert_eq!(state["edges"].as_array().unwrap().len(), 5);

    // A human may prune an import arrow; a retry reports the same ids and leaves the decision.
    sidecar.value(
        "setEdgeStatus",
        json!({"edge_id": next_ids[1], "status": "pruned"}),
    );
    let retry = sidecar.value(
        "importDshTurn",
        json!({
            "session_id": "sess_1", "turn": 1, "prompt_text": "And virtue?",
            "response_text": "Virtue.", "started_at_ms": 1_700_000_002_000_i64,
            "outcome": "max-tokens",
        }),
    );
    assert_eq!(retry["already_imported"], json!(true));
    assert_eq!(retry["next_edge_ids"], json!(next_ids));
    assert_eq!(
        sidecar.value("state", json!({}))["edges"]
            .as_array()
            .unwrap()
            .len(),
        5
    );

    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

// ---- retrieval RPCs: search / walk / buildContext / rebuildSearchIndex (schema v7) ---------------

fn create_text(sidecar: &mut Sidecar, text: &str) -> String {
    sidecar.value("createPost", json!({"parent_post_id": null, "text": text}))["post_id"]
        .as_str()
        .expect("post id")
        .to_string()
}

#[test]
fn sidecar_search_walk_build_context_and_rebuild_search_index_are_dispatched_end_to_end() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x91));

    let grace = create_text(&mut sidecar, "Grace is unearned favour.");
    let claim = create_text(&mut sidecar, "It cannot be earned; it is given.");
    let far = create_text(&mut sidecar, "Zebra stripes are unique.");
    let claim_edge = sidecar.value(
        "createEdge",
        json!({"source_post_id": claim, "target_post_id": grace, "edge_type": "subtag_of"}),
    );
    let claim_edge_id = claim_edge["edge_id"].as_str().expect("edge id").to_string();
    let far_edge = sidecar.value(
        "proposeEdge",
        json!({"source_post_id": far, "target_post_id": claim, "edge_type": "echoes"}),
    );
    assert_eq!(far_edge["status"], json!("proposed"));
    let far_edge_id = far_edge["edge_id"].as_str().expect("edge id").to_string();
    let turn = sidecar.value(
        "importDshTurn",
        json!({
            "session_id": "sess_retrieval", "turn": 0,
            "prompt_text": "What is grace?",
            "response_text": "Grace means unearned favour.",
            "started_at_ms": 1_700_000_000_000_i64, "outcome": "completed",
        }),
    );
    let prompt_id = turn["prompt_post_id"]
        .as_str()
        .expect("prompt id")
        .to_string();
    let response_id = turn["response_post_id"]
        .as_str()
        .expect("response id")
        .to_string();

    // search: FTS over every exportable node, DSH board included, best first.
    let search = sidecar.value("search", json!({"query": "grace"}));
    assert_eq!(search["limit"], json!(10));
    assert_eq!(search["terms"], json!(["grace"]));
    assert_eq!(search["total"], json!(3));
    let hits = search["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 3);
    for hit in hits {
        for key in [
            "post_id", "node_id", "kind", "rank", "score", "bm25", "excerpt", "role", "board",
        ] {
            assert!(hit.get(key).is_some(), "hit lacks {key}: {hit}");
        }
        assert!((0.0..1.0).contains(&hit["score"].as_f64().expect("score")));
        assert!(hit["excerpt"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("grace"));
    }
    let hit_posts: Vec<&str> = hits
        .iter()
        .map(|hit| hit["post_id"].as_str().unwrap())
        .collect();
    assert!(hit_posts.contains(&grace.as_str()));
    assert!(hit_posts.contains(&prompt_id.as_str()));
    assert!(hit_posts.contains(&response_id.as_str()));
    let response_hit = hits
        .iter()
        .find(|hit| hit["post_id"] == json!(response_id))
        .unwrap();
    assert_eq!(response_hit["role"], json!("dsh_response"));
    assert_eq!(response_hit["board"], json!("dsh"));
    assert_eq!(hits[0]["rank"], json!(1));
    // Punctuation is harmless; limits are clamped and echoed; bad types are refused.
    let quoted = sidecar.value(
        "search",
        json!({"query": "\"grace\" -zebra (NEAR)", "limit": 500}),
    );
    assert_eq!(quoted["limit"], json!(100));
    assert_eq!(quoted["terms"], json!(["grace", "zebra", "near"]));
    let punctuation_only = sidecar.value("search", json!({"query": "\" --- () *\""}));
    assert_eq!(punctuation_only["hits"], json!([]));
    for (params, code) in [
        (json!({"query": "   "}), "invalid_params"),
        (json!({"query": 42}), "invalid_params"),
        (json!({}), "invalid_params"),
        (json!({"query": "grace", "limit": "ten"}), "invalid_params"),
        (json!({"query": "grace", "limit": 1.5}), "invalid_params"),
    ] {
        let response = sidecar.request("search", params.clone());
        assert_eq!(response["ok"], json!(false), "{params}");
        assert_eq!(response["error"]["code"], json!(code), "{params}");
    }

    // walk: nodes, full edges, paths, stats, and the effective parameters.
    let walk = sidecar.value("walk", json!({"seed_ids": [grace]}));
    let node_ids: Vec<&str> = walk["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["post_id"].as_str().unwrap())
        .collect();
    assert_eq!(node_ids, vec![grace.as_str(), claim.as_str(), far.as_str()]);
    let seed_node = &walk["nodes"][0];
    assert_eq!(seed_node["depth"], json!(0));
    assert_eq!(seed_node["role"], json!("post"));
    assert_eq!(seed_node["board"], json!("stet"));
    assert_eq!(seed_node["visibility"], json!("canon"));
    assert_eq!(seed_node["title"], json!("Grace is unearned favour."));
    assert_eq!(seed_node["via_edge_id"], Value::Null);
    assert_eq!(walk["nodes"][1]["via_edge_id"], json!(claim_edge_id));
    assert_eq!(
        walk["nodes"][1]["title"],
        json!("It cannot be earned; it is given.")
    );
    let edges = walk["edges"].as_array().unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0]["edge_id"], json!(claim_edge_id));
    assert_eq!(edges[0]["edge_type"], json!("subtag_of"));
    assert_eq!(edges[0]["status"], json!("canon"));
    assert_eq!(
        edges[0]["direction"],
        json!("in"),
        "travelled target -> source"
    );
    assert_eq!(edges[1]["edge_id"], json!(far_edge_id));
    assert_eq!(edges[1]["status"], json!("proposed"));
    assert_eq!(edges[1]["direction"], json!("in"));
    for key in [
        "source_post_id",
        "target_post_id",
        "author_pubkey",
        "rationale",
        "created_at",
        "anchor_node_id",
        "data_json",
        "votes",
        "walks",
    ] {
        assert!(
            edges[0].get(key).is_some(),
            "edge lacks {key}: {}",
            edges[0]
        );
    }
    let far_path = &walk["paths"][2];
    assert_eq!(far_path["post_id"], json!(far));
    assert_eq!(far_path["depth"], json!(2));
    assert_eq!(
        far_path["hops"],
        json!([
            {"from": grace, "to": claim, "edge_type": "subtag_of", "edge_id": claim_edge_id, "status": "canon"},
            {"from": claim, "to": far, "edge_type": "echoes", "edge_id": far_edge_id, "status": "proposed"},
        ])
    );
    assert_eq!(
        walk["stats"],
        json!({
            // candidates: subtag_of + echoes above, plus the imported turn's answers and next.
            "seeds": 1, "dropped_seeds": 0, "nodes": 3, "edges": 2, "candidates": 4,
            "max_depth_reached": 2, "truncated_by_nodes": false, "skipped_by_degree": 0,
        })
    );
    assert_eq!(
        walk["applied"],
        json!({
            "direction": "both",
            "edge_types": [
                "subtag_of", "alias_of", "answers", "next", "supports", "contradicts",
                "depends_on", "synthesizes", "echoes",
            ],
            "max_depth": 2, "max_nodes": 30, "max_degree": 12, "include_proposed": true,
        })
    );
    // Direction, vocabulary, standing and bounds.
    let out = sidecar.value("walk", json!({"seed_ids": [grace], "direction": "out"}));
    assert_eq!(
        out["nodes"].as_array().unwrap().len(),
        1,
        "nothing leaves the grace post"
    );
    let canon_only = sidecar.value(
        "walk",
        json!({"seed_ids": [grace], "include_proposed": false}),
    );
    assert_eq!(canon_only["nodes"].as_array().unwrap().len(), 2);
    let narrow = sidecar.value(
        "walk",
        json!({"seed_ids": [response_id], "edge_types": ["answers"]}),
    );
    assert_eq!(
        narrow["nodes"].as_array().unwrap().len(),
        2,
        "response -> prompt through answers"
    );
    assert_eq!(narrow["edges"][0]["direction"], json!("out"));
    assert_eq!(narrow["applied"]["edge_types"], json!(["answers"]));
    let clamped = sidecar.value(
        "walk",
        json!({"seed_ids": [grace], "max_depth": 99, "max_nodes": -7, "max_degree": 0}),
    );
    assert_eq!(clamped["applied"]["max_depth"], json!(5));
    assert_eq!(clamped["applied"]["max_nodes"], json!(1));
    assert_eq!(clamped["applied"]["max_degree"], json!(1));
    assert_eq!(clamped["nodes"].as_array().unwrap().len(), 1);
    for (params, code) in [
        (json!({"seed_ids": []}), "invalid_params"),
        (json!({"seed_ids": "p_x"}), "invalid_params"),
        (json!({"seed_ids": [42]}), "invalid_params"),
        (
            json!({"seed_ids": [grace], "direction": "sideways"}),
            "invalid_params",
        ),
        (
            json!({"seed_ids": [grace], "edge_types": "all"}),
            "invalid_params",
        ),
        (
            json!({"seed_ids": [grace], "include_proposed": "yes"}),
            "invalid_params",
        ),
        (json!({"seed_ids": ["p_nope"]}), "post_not_found"),
    ] {
        let response = sidecar.request("walk", params.clone());
        assert_eq!(response["ok"], json!(false), "{params}");
        assert_eq!(response["error"]["code"], json!(code), "{params}");
    }

    // buildContext: plain-text packet with structured items and stats.
    let context = sidecar.value(
        "buildContext",
        json!({"query": "grace", "now_ms": 1_700_000_002_000_i64}),
    );
    let packet = context["packet"].as_str().expect("packet");
    assert!(packet.starts_with("<stet-context items=\""), "{packet}");
    assert!(packet.ends_with("</stet-context>\n"));
    assert!(packet.contains(&format!("id=\"{grace}#")));
    assert!(packet.contains(&format!("<item id=\"{response_id}#")));
    assert!(packet.contains("why=\"seed (query match)\""));
    assert!(packet.contains(&format!(
        "why=\"hop 1 via {claim_edge_id} subtag_of (canon) from {grace}\""
    )));
    assert!(packet.contains("standing=\"proposed\""));
    let items = context["items"].as_array().unwrap();
    assert_eq!(
        items.len(),
        context["stats"]["items"].as_u64().unwrap() as usize
    );
    for item in items {
        assert!(item["id"]
            .as_str()
            .unwrap()
            .contains(&format!("{}#", item["post_id"].as_str().unwrap())));
        for key in [
            "node_id", "role", "board", "excerpt", "score", "hop", "why", "standing", "tokens",
        ] {
            assert!(item.get(key).is_some(), "item lacks {key}: {item}");
        }
        assert!(!item["excerpt"].as_str().unwrap().contains('\n'));
    }
    let stats = &context["stats"];
    assert!(stats["tokens"].as_u64().unwrap() <= stats["budget"].as_u64().unwrap());
    assert_eq!(stats["budget"], json!(1200));
    assert_eq!(stats["seeds"], json!(3));
    assert_eq!(stats["candidates"], json!(3));
    assert!(stats["items"].as_u64().unwrap() >= 4);
    for key in [
        "tokens",
        "budget",
        "candidates",
        "seeds",
        "dropped_seeds",
        "nodes",
        "max_hop",
        "items",
        "dropped_budget",
        "dropped_proposed_chain",
        "dropped_no_text",
    ] {
        assert!(stats.get(key).is_some(), "stats lack {key}: {stats}");
    }
    // Seeds only, budget clamped, no hit -> empty packet, missing seed -> post_not_found.
    let seeded = sidecar.value(
        "buildContext",
        json!({"seed_ids": [claim], "token_budget": 10, "now_ms": 1_700_000_002_000_i64}),
    );
    assert_eq!(seeded["stats"]["budget"], json!(200));
    assert_eq!(seeded["items"][0]["post_id"], json!(claim));
    assert_eq!(seeded["items"][0]["why"], json!("seed (requested)"));
    assert!(seeded["stats"]["tokens"].as_u64().unwrap() <= 200);
    let none = sidecar.value("buildContext", json!({"query": "kumquat"}));
    assert_eq!(none["packet"], json!(""));
    assert_eq!(none["items"], json!([]));
    assert_eq!(
        sidecar.value("buildContext", json!({}))["packet"],
        json!("")
    );
    // The expansion depth is a bounded knob: clamped into 1..=3, never an error above the cap.
    let deep = sidecar.value(
        "buildContext",
        json!({"query": "grace", "expansion_depth": 99, "now_ms": 1_700_000_002_000_i64}),
    );
    assert_eq!(
        deep["stats"]["max_hop"],
        json!(2),
        "nothing sits three hops out here"
    );
    for (params, code) in [
        (json!({"token_budget": "x"}), "invalid_params"),
        (json!({"expansion_depth": "two"}), "invalid_params"),
        (json!({"seed_ids": "p_x"}), "invalid_params"),
        (json!({"seed_ids": ["p_nope"]}), "post_not_found"),
    ] {
        let response = sidecar.request("buildContext", params.clone());
        assert_eq!(response["ok"], json!(false), "{params}");
        assert_eq!(response["error"]["code"], json!(code), "{params}");
    }

    // rebuildSearchIndex: one transaction, every projection row indexed, results unchanged.
    let rebuilt = sidecar.value("rebuildSearchIndex", json!({}));
    assert_eq!(rebuilt["indexed_rows"], json!(5));
    assert_eq!(
        sidecar.value("search", json!({"query": "zebra"}))["total"],
        json!(1)
    );

    // Pruning hides a post from every retrieval surface at once.
    sidecar.value("prunePost", json!({"post_id": far}));
    assert_eq!(
        sidecar.value("search", json!({"query": "zebra"}))["total"],
        json!(0)
    );
    let after = sidecar.value("walk", json!({"seed_ids": [grace]}));
    assert_eq!(after["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        after["stats"]["candidates"],
        json!(3),
        "the Arrow touching the pruned post is no longer a candidate"
    );
    assert_eq!(
        sidecar.value("buildContext", json!({"query": "zebra"}))["packet"],
        json!("")
    );

    // The new reads are agent surfaces: a private post never shows up through them either.
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}

#[test]
fn sidecar_retrieval_reads_hide_vault_only_posts_and_their_descendants() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db = directory.path().join("vault.sqlite");
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x92));

    let open = create_text(&mut sidecar, "Grace in the open.");
    let state = sidecar.value("state", json!({}));
    assert_eq!(state["posts"].as_array().unwrap().len(), 1);
    // The host has no RPC that sets vault_only; seed the private half through the store on the
    // same file after shutting the sidecar down, then reopen it.
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
    {
        use stet_vault::store::{Key, NewChange, NewPost, NodeInput, NodeKind, Vault};
        let key = Key::from_hex(&key_hex(0x92)).unwrap();
        let vault = Vault::open(&db, key).unwrap();
        let author = vault
            .list_actors()
            .unwrap()
            .into_iter()
            .find(|actor| actor.kind == ActorKind::Human)
            .unwrap()
            .pubkey;
        for (post_id, parent, private) in [
            ("p_private", None, true),
            ("p_private_child", Some("p_private"), false),
        ] {
            vault
                .create_post(NewPost {
                    post_id: post_id.into(),
                    parent_post_id: parent.map(str::to_string),
                    author_pubkey: author,
                    board: "stet".into(),
                    visibility: Visibility::Canon,
                    vault_only: private,
                    created_at: 5,
                })
                .unwrap();
            vault
                .append_change(NewChange {
                    post_id: post_id.into(),
                    author_pubkey: author,
                    change_hash: [post_id.len() as u8; 32],
                    heads: vec!["h".into()],
                    change_bytes: post_id.as_bytes().to_vec(),
                    created_at: 6,
                    base_tx_id: None,
                    nodes: Some(vec![NodeInput {
                        node_id: "n_0".into(),
                        ordinal: 0,
                        kind: NodeKind::Paragraph,
                        text: "Grace kept in the vault.".into(),
                        attribution_json: "[]".into(),
                    }]),
                })
                .unwrap();
        }
        vault.close().unwrap();
    }
    let mut sidecar = Sidecar::spawn(&db, &key_hex(0x92));
    let hits = sidecar.value("search", json!({"query": "grace"}));
    assert_eq!(hits["total"], json!(1));
    assert_eq!(hits["hits"][0]["post_id"], json!(open));
    let walk = sidecar.value("walk", json!({"seed_ids": ["p_private_child"]}));
    assert_eq!(walk["nodes"], json!([]));
    assert_eq!(walk["stats"]["dropped_seeds"], json!(1));
    // "kept" appears only in the private posts, so nothing exportable matches.
    let packet = sidecar.value("buildContext", json!({"query": "kept"}));
    assert_eq!(packet["packet"], json!(""));
    assert_eq!(
        sidecar.value("buildContext", json!({"seed_ids": ["p_private"]}))["packet"],
        json!("")
    );
    // The private rows are indexed (so un-privatising would work at once) but never returned.
    assert_eq!(
        sidecar.value("rebuildSearchIndex", json!({}))["indexed_rows"],
        json!(3)
    );
    assert_eq!(
        sidecar.value("agentState", json!({}))["posts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(sidecar.request("shutdown", json!({}))["ok"], json!(true));
    assert!(sidecar.exit_status().success());
}
