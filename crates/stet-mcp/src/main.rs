//! `stet-mcp` — thin binary entrypoint around [`stet_mcp::run_mcp_stdio_with_options`].

use std::env;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut opts = stet_mcp::McpRunOptions::from_env();
    if let Err(err) = opts.apply_cli_args("stet-mcp", &args) {
        eprintln!("{err}");
        std::process::exit(1);
    }
    std::process::exit(stet_mcp::run_mcp_stdio_with_options(opts));
}
