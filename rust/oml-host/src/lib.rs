//! The host side of Open Model Link, without the network: pairing (spec 01), grants and
//! revocation, and the Core endpoints (04, 07 §7.1).
//!
//! [`Server`] serves a [`Host`] over the transport (spec 02 §2.6), with its limits.
//!
//! A [`Host`] is a state machine. The program that embeds it feeds it each request with the
//! endpoint id the transport authenticated, shows [`Host::pending`] on its approval screen,
//! and saves [`Host::saved`] when a call says the state changed. The state machine opens no
//! socket, reads no clock and writes no file; the server does the first two and hands what to
//! save to the program.

mod host;
pub mod models;
mod server;
pub mod time;

pub use host::{
    Approval, DecideError, ENDED_KEEP_SECS, Grant, GrantCapability, Handled, Host, HostConfig,
    Limits, Peer, PendingCapability, PendingView, Reply, Saved,
};
pub use models::Model;
pub use server::{ServeLimits, Server};
