// Included into `crate::mcp` by `include!`. The protocol is a function, so nothing here needs a process or the app.

use super::*;

fn ok_call(tool: &str, args: &Value) -> std::io::Result<Value> {
    Ok(json!({ "ok": { "echo": tool, "args": args } }))
}

fn refused_call(_tool: &str, _args: &Value) -> std::io::Result<Value> {
    Ok(json!({ "error": { "code": "vault_only", "why": "this document is vault-only" } }))
}

fn parse(line: Option<String>) -> Value {
    serde_json::from_str(&line.expect("an answer")).unwrap()
}

#[test]
fn initialize_announces_the_tools_capability_and_the_version() {
    let out = parse(handle_with(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#, &ok_call));
    assert_eq!(out["result"]["protocolVersion"], PROTOCOL_VERSION);
    assert!(out["result"]["capabilities"]["tools"].is_object());
    assert_eq!(out["result"]["serverInfo"]["name"], "stet");
    assert_eq!(out["id"], 1);
}

#[test]
fn a_notification_is_answered_with_nothing_at_all() {
    // No id: JSON-RPC says do not answer, and a spurious answer would be a protocol error the client has to ignore.
    assert!(handle_with(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &ok_call).is_none());
}

#[test]
fn tools_list_names_the_five_and_every_one_has_an_input_schema() {
    let out = parse(handle_with(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &ok_call));
    let tools = out["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"propose_margin_card"));
    assert!(names.contains(&"get_document_with_attribution"));
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{} has no schema", t["name"]);
        assert!(t["description"].as_str().unwrap().len() > 20, "a tool with no description is a tool a model guesses at");
    }
}

#[test]
fn a_tool_call_is_forwarded_verbatim_and_answered_as_content() {
    let out = parse(handle_with(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_taste_profile","arguments":{"doc_id":"d1"}}}"#,
        &ok_call,
    ));
    let text = out["result"]["content"][0]["text"].as_str().unwrap();
    let inner: Value = serde_json::from_str(text).unwrap();
    assert_eq!(inner["echo"], "get_taste_profile");
    assert_eq!(inner["args"]["doc_id"], "d1");
    assert_eq!(out["result"]["isError"], false);
}

#[test]
fn a_daemon_refusal_is_content_with_isError_not_a_broken_transport() {
    let out = parse(handle_with(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_taste_profile","arguments":{"doc_id":"d1"}}}"#,
        &refused_call,
    ));
    assert_eq!(out["result"]["isError"], true);
    let text = out["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("vault_only"), "the model reads the refusal: {text}");
    assert!(out.get("error").is_none(), "a refusal is not a transport failure");
}

#[test]
fn an_unreachable_app_is_a_transport_error_the_caller_can_act_on() {
    let down = |_: &str, _: &Value| Err(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "no socket"));
    let out = parse(handle_with(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_taste_profile","arguments":{"doc_id":"d1"}}}"#,
        &down,
    ));
    assert_eq!(out["error"]["code"], -32000);
    assert!(out["error"]["message"].as_str().unwrap().contains("not answering"));
}

#[test]
fn an_unknown_tool_or_method_is_refused_by_name() {
    let unknown_tool = parse(handle_with(
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"drop_everything","arguments":{}}}"#,
        &ok_call,
    ));
    assert_eq!(unknown_tool["error"]["code"], -32602);
    let unknown_method = parse(handle_with(r#"{"jsonrpc":"2.0","id":7,"method":"resources/list"}"#, &ok_call));
    assert_eq!(unknown_method["error"]["code"], -32601);
    let garbage = parse(handle_with("not json", &ok_call));
    assert_eq!(garbage["error"]["code"], -32700);
    assert_eq!(garbage["id"], Value::Null);
}

#[test]
fn the_stdio_loop_writes_one_line_per_request_and_skips_notifications() {
    let input = concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
    );
    let mut out: Vec<u8> = Vec::new();
    // A client aimed at a socket that cannot exist: every call would fail, and neither request here calls a tool.
    let client = SocketClient { socket: PathBuf::from("/nonexistent/stet.sock"), token: "x".into() };
    serve_stdio(std::io::Cursor::new(input), &mut out, client).unwrap();
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "two requests, two answers: {text}");
    assert!(lines[0].contains("protocolVersion"));
    assert!(lines[1].contains("\"result\":{}"));
}

#[test]
fn the_client_speaks_one_line_to_a_socket_and_reports_a_missing_one() {
    // A minimal stand-in for the daemon: one line in, one line back.
    let dir = PathBuf::from(format!("/tmp/sm{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let socket = dir.join("s.sock");
    let _ = std::fs::remove_file(&socket);
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(stream.try_clone().unwrap()), &mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["token"], "the-token");
            let _ = writeln!(stream, "{}", json!({ "ok": { "tool": req["tool"] } }));
        }
    });
    let client = SocketClient { socket: socket.clone(), token: "the-token".into() };
    let answer = client.call("get_taste_profile", &json!({ "doc_id": "d1" })).unwrap();
    assert_eq!(answer["ok"]["tool"], "get_taste_profile");
    let _ = std::fs::remove_dir_all(&dir);

    let gone = SocketClient { socket: PathBuf::from("/nonexistent/stet.sock"), token: "x".into() };
    assert!(gone.call("ping", &json!({})).is_err(), "a missing socket is an error, not an empty answer");
}
