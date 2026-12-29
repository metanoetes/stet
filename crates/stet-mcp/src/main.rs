//! `stet-mcp` — thin binary entrypoint around [`stet_mcp::run_mcp_stdio_with_options`].

use std::env;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let mut opts = stet_mcp::McpRunOptions::from_env();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--surface" => {
                if let Some(val) = args.get(i + 1) {
                    if let Some(surf) = stet_mcp::McpSurface::parse(val) {
                        opts.surface = surf;
                    } else {
                        eprintln!(
                            "stet-mcp: unknown --surface `{val}` (expected thought|code|all)"
                        );
                        std::process::exit(1);
                    }
                    i += 2;
                    continue;
                }
                eprintln!("stet-mcp: --surface requires thought|code|all");
                std::process::exit(1);
            }
            "--advertise" => {
                if let Some(val) = args.get(i + 1) {
                    if let Some(mode) = stet_mcp::McpAdvertiseMode::parse(val) {
                        opts.advertise = mode;
                    } else {
                        eprintln!("stet-mcp: unknown --advertise `{val}` (expected core|full)");
                        std::process::exit(1);
                    }
                    i += 2;
                    continue;
                }
                eprintln!("stet-mcp: --advertise requires core|full");
                std::process::exit(1);
            }
            "--code-socket" => {
                if let Some(val) = args.get(i + 1) {
                    opts.code_socket = Some(PathBuf::from(val));
                    i += 2;
                    continue;
                }
                eprintln!("stet-mcp: --code-socket requires a path");
                std::process::exit(1);
            }
            "--remote" => {
                if let Some(val) = args.get(i + 1) {
                    opts.remote_url = Some(val.clone());
                    i += 2;
                    continue;
                }
                eprintln!("stet-mcp: --remote requires a URL");
                std::process::exit(1);
            }
            "--token-env" => {
                if let Some(val) = args.get(i + 1) {
                    opts.remote_token_env = Some(val.clone());
                    i += 2;
                    continue;
                }
                eprintln!("stet-mcp: --token-env requires an env var name");
                std::process::exit(1);
            }
            other => {
                eprintln!("stet-mcp: unknown argument `{other}`");
                std::process::exit(1);
            }
        }
    }
    std::process::exit(stet_mcp::run_mcp_stdio_with_options(opts));
}
