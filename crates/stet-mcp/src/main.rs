//! `stet-mcp` — thin binary entrypoint around [`stet_mcp::run_mcp_stdio`].

fn main() {
    std::process::exit(stet_mcp::run_mcp_stdio());
}
