pub mod bridge;
pub mod core;
pub mod mcp;
pub mod keychain;
pub mod net;
pub mod store;
pub mod workers;

#[cfg(feature = "desktop")]
mod commands;
#[cfg(feature = "desktop")]
mod desktop;

#[cfg(feature = "desktop")]
pub use desktop::run;
