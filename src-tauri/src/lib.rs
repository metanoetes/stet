pub mod journal;
pub mod vaults;

pub use journal::{Journal, LoadResult, Selection, TraceEvent};

#[cfg(feature = "desktop")]
mod desktop;

#[cfg(feature = "desktop")]
pub use desktop::run;
