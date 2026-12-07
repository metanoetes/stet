//! `stet-mcp`: the MCP stdio client Hermes talks to (`docs/HERMES_BRIDGE.md` §7). Everything with a decision in it is in
//! `stet_lib::mcp`; this file is the process around it, because a library that reads stdin is a library you cannot test.
//!
//! Discovery, for a development build:
//!   hermes mcp add stet --command <path>/target/debug/stet-mcp
//! with `STET_DATA_DIR` pointing at the app's data directory if the defaults do not fit.

use std::io::BufReader;

fn main() {
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("stet-mcp {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let client = stet_lib::mcp::SocketClient::from_env();
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    if let Err(e) = stet_lib::mcp::serve_stdio(BufReader::new(stdin.lock()), stdout.lock(), client) {
        eprintln!("stet-mcp: {e}");
        std::process::exit(1);
    }
}
