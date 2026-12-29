//! Pure field-scoring orchestration (RRF, PPR and context fencing).

pub mod context;
pub mod ppr;
pub mod rrf;

pub use ppr::{
    ppr, ppr_with_stance, ppr_with_stance_borrowed, EdgeStance, NodeStance, PprEdge, PprEntry,
    PprError, PprOptions, PprResult, SignedPprEdge, SignedPprEdgeRef, StancePprEntry,
    StancePprResult,
};
pub use rrf::{
    fuse, FuseOptions, FuseResult, FusedCandidate, Route, RouteCandidate, RouteList, RouteRank,
};

#[cfg(test)]
mod tests;
