//! Pure field-scoring orchestration (RRF, PPR and context fencing).

pub mod context;
pub mod ppr;
pub mod rrf;

pub use ppr::{ppr, PprEdge, PprEntry, PprError, PprOptions, PprResult};
pub use rrf::{
    fuse, FuseOptions, FuseResult, FusedCandidate, Route, RouteCandidate, RouteList, RouteRank,
};

#[cfg(test)]
mod tests;
