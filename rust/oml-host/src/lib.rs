//! The host side of Open Model Link, without the network: pairing (spec 01), grants and
//! revocation, and the Core endpoints (04, 07 §7.1).
//!
//! A [`Host`] is a state machine. The program that embeds it feeds it each request with the
//! endpoint id the transport authenticated, shows [`Host::pending`] on its approval screen,
//! and saves [`Host::saved`] when a call says the state changed. Nothing here opens a socket,
//! reads a clock or writes a file.

mod host;
pub mod models;
pub mod time;

pub use host::{
    Approval, DecideError, ENDED_KEEP_SECS, Grant, GrantCapability, Handled, Host, HostConfig,
    Limits, Peer, PendingCapability, PendingView, Reply, Saved,
};
pub use models::Model;
