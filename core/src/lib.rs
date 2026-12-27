mod error;

pub mod bridge_controller;
pub mod cider;
pub mod cleanup;
pub mod controller;
pub mod detect;
pub mod limusic;
pub mod matcher;
pub mod network;
pub mod ports;
pub mod providers;
pub mod session;
pub mod structs;

/// Shared session protocol (re-exported so dependents need only `attune-core`).
pub use attune_protocol as protocol;

pub use error::{Error, Result};
