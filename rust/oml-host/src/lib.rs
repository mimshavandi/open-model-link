//! The host side of Open Model Link, without the network: pairing (spec 01), grants and
//! revocation, the Core endpoints (04, 07 §7.1), and chat and embeddings (04 §4.5, §4.6)
//! with their queue (05 §5.1).
//!
//! [`Server`] serves a [`Host`] over the transport (spec 02 §2.6), with its limits.
//!
//! The host runs no model. A program that serves chat gives the server a [`Backend`], its
//! model server. The host checks each request against the grant, queues it, and passes the
//! answer on with [`answer_ticket`], which the server calls.
//!
//! A [`Host`] is a state machine. The program that embeds it feeds it each request with the
//! endpoint id the transport authenticated, shows [`Host::pending`] on its approval screen,
//! and saves [`Host::saved`] when a call says the state changed. The state machine opens no
//! socket, reads no clock and writes no file; the server does the first two and hands what to
//! save to the program.

pub mod chat;
mod host;
pub mod models;
mod run_chat;
mod server;
pub mod time;

pub use host::{
    Approval, DecideError, ENDED_KEEP_SECS, Grant, GrantCapability, Handled, Hold, Host,
    HostConfig, Limits, Peer, PendingCapability, PendingView, Planned, Reply, RequestOptions,
    Saved, Ticket, Turn,
};
pub use models::Model;
pub use run_chat::{
    Backend, BackendError, BackendFuture, ChatAnswer, ChatLimits, ChunkStream, EmbeddingsFuture,
    answer_ticket,
};
pub use server::{ServeLimits, Server};
