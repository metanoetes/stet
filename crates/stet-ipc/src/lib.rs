//! `stet-ipc` — zero-SQLCipher shared transport, path discovery, and Unix-socket RPC primitives.
//!
//! Runtime dependencies are strictly `serde_json` + Rust stdlib so `stet-mcp`, `stet-code`,
//! `stet-vault`, and `stet-cli` share identical security guards (POSIX `api_key_env` validation,
//! zero-tempfile `curl --config -` HTTPS transport, loopback `http://` Bearer enforcement,
//! `.stet-project` discovery, and NDJSON Unix-socket RPC framing) without pulling SQLCipher or
//! crypto libraries into thin clients.

pub mod http;
pub mod paths;
pub mod socket;
