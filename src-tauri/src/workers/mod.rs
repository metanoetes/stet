//! Background workers (`PROPOSAL.md` §1).
//!
//! - `l2`: deterministic Layer 2 burst chunker over a `query_only` SQLite reader; zero LLM/network surface.

pub mod l2;
