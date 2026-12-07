//! Background workers (`PROPOSAL.md` §1).
//!
//! - `l2`: deterministic Layer 2 burst chunker over a `query_only` SQLite reader; zero LLM/network surface.

//! - `l3`: the Layer 3 lineage worker. It is the one worker that may call a model, and it does so only through
//!   `crate::net::complete`; it is a verified no-op until the author enables the Background model.

pub mod agent;
pub mod l2;
pub mod l3;
pub mod propose;
