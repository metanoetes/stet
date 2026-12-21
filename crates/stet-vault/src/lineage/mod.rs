//! WP4 destination: async semantic lineage and the rolling Author Taste Profile.
//!
//! `taste` is the deterministic full-corpus foundation: positive diction and direct style
//! measurements plus explicit pinned rules and an evidence summary. The semantic lineage worker and
//! Active Mode support build on this module later.
pub mod node;
pub mod taste;

pub use node::{
    lineage_node_from_reply, parse_lineage_reply, LineageJudgement, LineageKind, LineageModel,
    LineageNode, LineageReplyError, LineageRequest, NewLineageNode,
};
