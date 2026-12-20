//! Attune's relay, without I/O.
//!
//! [`Relay`] holds every running session and delegates each decision
//! (sequencing, acceptance, participants, skipping unplayable songs) to
//! `attune_protocol::coordinator::SessionCoordinator`. The caller owns the
//! sockets and the clock: it passes in received text and the current time,
//! and the relay writes replies to the [`Connection`]s it was given.
//!
//! Two callers share it: `attune-server` (native, for local use and tests)
//! and `attune-worker` (the public relay, on Cloudflare).
//!
//! Sessions are lost on restart by design (v1 has no persistence). A session
//! ends when its last participant leaves or its reconnect grace period
//! expires.

mod config;
mod limiter;
mod relay;

pub use config::RelayConfig;
pub use relay::{Connection, Relay, Seat};
