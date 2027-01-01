//! Open Model Link protocol rules that need no network (v0.1 draft).
//!
//! Section references (`§n`) point to the files in this repository's `spec/` folder, which
//! are the contract. Where this code and the text disagree, the text wins.
//!
//! - [`offer`]: the pairing offer URI (§1.2);
//! - [`pairing`]: the proof, the check phrase and the manifest digest (§1.3, §1.5);
//! - [`manifest`]: I-JSON parsing and the manifest checks (§3.1, §3.2);
//! - [`error`]: the API error types, their HTTP status, shape and order of checks (§4.9);
//! - [`display`]: cleaning text that the other side declared before it is shown (§1.4).

pub mod display;
pub mod error;
pub mod manifest;
pub mod offer;
pub mod pairing;

mod encoding;
mod id;

pub use id::{EndpointId, IdError};
