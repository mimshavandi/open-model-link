//! The app side of Open Model Link for Swift and Kotlin: [`oml_client`] behind an interface
//! that UniFFI turns into those languages.
//!
//! What crosses the boundary is plain: text, numbers, JSON as text, and a few objects with
//! `async` methods. An app:
//!
//! 1. makes a key with [`generate_key`] and stores it where it never leaves the device (the
//!    Keychain or the Keystore, this device only, no backup). **This library never stores
//!    the key**; it holds it in memory while an [`OmlClient`] lives.
//! 2. shows what [`parse_offer`] says about a scanned or pasted offer, and asks the person
//!    to confirm the host's name, which is not verified (spec 01 §1.2).
//! 3. calls [`OmlClient::pair`], shows [`Pairing::phrase`] until [`Pairing::wait`] returns,
//!    and saves the host's id and addresses.
//! 4. later calls [`OmlClient::connect`], then [`HostLink::call`] and [`HostLink::chat`].
//!
//! Every answer carries [`Timings`], taken at the same points each time.
//!
//! The code UniFFI generates for the foreign interface uses `unsafe`; none is written by
//! hand in this crate, and `scripts/no-unsafe.sh` checks that.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oml_client::{ChatStream, Client, ClientError, HostConnection, PairingState, Pending};
use oml_proto::EndpointId;
use oml_proto::display::clean;
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use serde_json::Value;
use tokio::sync::watch;
use zeroize::Zeroize;

uniffi::setup_scaffolding!();

/// How often [`Pairing::wait`] asks the host whether the person has decided.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// Why a call failed. `Host` is an error the host answered with (spec 04 §4.9); the others
/// are the client's own.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum OmlError {
    /// The host's typed error. `kind` is its `type`, for example `grant_revoked` or
    /// `queue_busy`. `message` is a sentence an app can show. `details_json` is the error's
    /// `oml` object as JSON text (`{}` when the host sent none).
    #[error("{message}")]
    Host {
        kind: String,
        status: u16,
        message: String,
        param: Option<String>,
        details_json: String,
    },
    /// The offer text is not an offer this version reads, or its expiry is not believable.
    #[error("{message}")]
    OfferInvalid { message: String },
    #[error("the pairing offer has expired")]
    OfferExpired,
    /// The offer names only a relay; this client works on the same network.
    #[error("the pairing offer needs a relay, which this client doesn't use")]
    RelayNotSupported,
    /// The host could not be reached. On iOS this is also what a refused local-network
    /// permission looks like.
    #[error("{message}")]
    Unreachable { message: String },
    /// The host closed the connection without an answer: it may no longer be paired with
    /// this app. Don't retry without end; ask the person to pair again.
    #[error("the host closed the connection without an answer")]
    ClosedByHost,
    /// A streamed answer ended before its end mark.
    #[error("the answer was cut off")]
    CutOff,
    #[error("the host sent nothing for too long")]
    TimedOut,
    /// [`ChatAnswer::cancel`] was called.
    #[error("cancelled")]
    Cancelled,
    /// What the app passed in can't be used: a key that is not 32 bytes, text that is not
    /// JSON, a manifest the specification refuses, an address that is not `ip:port`.
    #[error("{message}")]
    InvalidInput { message: String },
    /// The host's answer doesn't follow the specification.
    #[error("{message}")]
    Protocol { message: String },
}

impl From<ClientError> for OmlError {
    fn from(error: ClientError) -> Self {
        let message = error.to_string();
        match error {
            ClientError::Api(api) => Self::Host {
                kind: serde_json::to_value(api.kind)
                    .ok()
                    .and_then(|kind| kind.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                status: api.kind.status(),
                message: api.message,
                param: api.param,
                details_json: Value::Object(api.oml).to_string(),
            },
            ClientError::OfferExpired => Self::OfferExpired,
            ClientError::OfferTooFarAhead => Self::OfferInvalid { message },
            ClientError::RelayNotSupported => Self::RelayNotSupported,
            ClientError::Unreachable(_) => Self::Unreachable { message },
            ClientError::ClosedByHost => Self::ClosedByHost,
            ClientError::CutOff => Self::CutOff,
            ClientError::TimedOut(_) => Self::TimedOut,
            ClientError::PairingRequestTooLarge => Self::InvalidInput { message },
            ClientError::UnexpectedStatus(_) | ClientError::Protocol(_) => {
                Self::Protocol { message }
            }
        }
    }
}

fn invalid(message: impl Into<String>) -> OmlError {
    OmlError::InvalidInput {
        message: message.into(),
    }
}

/// True for the errors after which an app should stop and ask the person to pair again
/// (spec 01 §1.6), rather than retry.
#[uniffi::export]
#[must_use]
pub fn needs_pairing_again(error: OmlError) -> bool {
    match error {
        OmlError::ClosedByHost => true,
        OmlError::Host { kind, .. } => kind == "grant_revoked",
        _ => false,
    }
}

/// Where the time of one exchange went, measured in the app, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct Timings {
    /// From dialling to the end of the handshake, for the connection this exchange used.
    pub connect_ms: u64,
    /// From sending the request to the response's first line. It includes any time the
    /// request waited in the host's queue.
    pub first_byte_ms: u64,
    /// From sending the request to the end of the answer; for an answer still being read,
    /// up to the last event.
    pub total_ms: u64,
    /// The host's last estimate of the wait while the request was queued. `None` when the
    /// host sent none.
    pub queue_estimate_ms: Option<u64>,
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl From<oml_client::Timings> for Timings {
    fn from(timings: oml_client::Timings) -> Self {
        Self {
            connect_ms: millis(timings.connect),
            first_byte_ms: millis(timings.first_byte),
            total_ms: millis(timings.total),
            queue_estimate_ms: timings.queue_estimate.map(millis),
        }
    }
}

/// What a pairing offer says, for the screen that asks the person to confirm.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OfferInfo {
    /// The host's id, 64 lowercase hex digits. This, not the name, is who the host is.
    pub host_id: String,
    /// The name the offer gives the host, with control and direction-override characters
    /// removed. **Not verified**: anyone can write any name into an offer. Show it labelled
    /// so.
    pub host_name: Option<String>,
    /// Unix seconds.
    pub expires_at: u64,
    /// The host's addresses on the local network, as `ip:port`. Save them with the host's
    /// id after pairing, for [`OmlClient::connect`].
    pub addresses: Vec<String>,
    /// The offer has no local address, only a relay: this client can't use it.
    pub needs_relay: bool,
}

fn read_offer(text: &str) -> Result<Offer, OmlError> {
    Offer::parse(text.trim()).map_err(|error| OmlError::OfferInvalid {
        message: error.to_string(),
    })
}

/// Reads offer text, scanned or pasted, without connecting anywhere. It checks the format
/// only; whether the offer has expired is checked by [`OmlClient::pair`].
#[uniffi::export]
pub fn parse_offer(text: String) -> Result<OfferInfo, OmlError> {
    let offer = read_offer(&text)?;
    Ok(OfferInfo {
        host_id: offer.host_id.to_string(),
        host_name: offer.name.as_deref().map(clean),
        expires_at: offer.expires_at,
        addresses: offer.addrs.iter().map(ToString::to_string).collect(),
        needs_relay: offer.addrs.is_empty() && offer.relay.is_some(),
    })
}

/// A new app key: 32 random bytes, an Ed25519 secret key. One key pairs with one host. The
/// app stores it; see the crate's first lines.
#[uniffi::export]
#[must_use]
pub fn generate_key() -> Vec<u8> {
    let mut key = oml_client::generate_key();
    let bytes = key.to_vec();
    key.zeroize();
    bytes
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn parse_json(text: &str, what: &str) -> Result<Value, OmlError> {
    serde_json::from_str(text).map_err(|_| invalid(format!("{what} is not JSON")))
}

/// One app install's endpoint, for one key.
#[derive(uniffi::Object)]
pub struct OmlClient {
    client: Client,
}

#[uniffi::export(async_runtime = "tokio")]
impl OmlClient {
    /// Starts the endpoint for the app key `secret_key` (32 bytes, from [`generate_key`]).
    /// The library's copy of the argument is wiped; wiping the app's own copy is the app's
    /// job.
    #[uniffi::constructor(name = "start")]
    pub async fn start(mut secret_key: Vec<u8>) -> Result<Arc<Self>, OmlError> {
        let key: Result<[u8; 32], _> = secret_key.as_slice().try_into();
        secret_key.zeroize();
        let mut key = key.map_err(|_| invalid("an app key is 32 bytes"))?;
        let client = Client::new(&key).await;
        key.zeroize();
        Ok(Arc::new(Self { client: client? }))
    }

    /// This install's id, 64 lowercase hex digits: what the host lists the app under.
    #[must_use]
    pub fn app_id(&self) -> String {
        self.client.id().to_string()
    }

    /// Connects to the host the offer names and sends the pairing request with the app's
    /// manifest (spec 03) as JSON text. Call it only after the person has confirmed the
    /// host's name. The result holds the check phrase to show.
    pub async fn pair(
        &self,
        offer_text: String,
        manifest_json: String,
    ) -> Result<Arc<Pairing>, OmlError> {
        let offer = read_offer(&offer_text)?;
        let manifest = manifest::parse(manifest_json.as_bytes(), V01_TYPES)
            .map_err(|error| invalid(format!("the manifest can't be used: {error}")))?;
        let connection = self.client.connect_to_offer(&offer, unix_now()).await?;
        let pending = connection.pair(&offer, &manifest, unix_now()).await?;
        Ok(Arc::new(Pairing {
            connection: Arc::new(connection),
            pending,
            addresses: offer.addrs.iter().map(ToString::to_string).collect(),
        }))
    }

    /// Connects to a host this key is paired with, at the addresses the app saved.
    pub async fn connect(
        &self,
        host_id: String,
        addresses: Vec<String>,
    ) -> Result<Arc<HostLink>, OmlError> {
        let host: EndpointId = host_id
            .parse()
            .map_err(|_| invalid("a host id is 64 hex digits"))?;
        let addrs = addresses
            .iter()
            .map(|text| {
                text.parse::<SocketAddr>()
                    .map_err(|_| invalid(format!("{} is not an address and a port", clean(text))))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let connection = self.client.connect(&host, &addrs).await?;
        Ok(Arc::new(HostLink {
            connection: Arc::new(connection),
        }))
    }

    /// Closes the endpoint and every connection made from it.
    pub async fn close(&self) {
        self.client.close().await;
    }
}

/// How a pairing request ended.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PairingOutcome {
    /// The person approved. `grant_json` is the grant (spec 01 §1.5): what was approved,
    /// which may be less than the manifest asked for.
    Approved {
        grant_json: String,
    },
    Refused,
    /// Nobody decided in time.
    Expired,
}

/// A pairing request the host accepted and a person has yet to decide on.
#[derive(uniffi::Object)]
pub struct Pairing {
    connection: Arc<HostConnection>,
    pending: Pending,
    addresses: Vec<String>,
}

#[uniffi::export(async_runtime = "tokio")]
impl Pairing {
    /// The check phrase, six digits in two groups, for example `048 213`. Show it until
    /// [`Pairing::wait`] returns: the host shows the same one, and the person compares them.
    #[must_use]
    pub fn phrase(&self) -> String {
        self.pending.phrase.to_string()
    }

    /// The host's id, to save with the key.
    #[must_use]
    pub fn host_id(&self) -> String {
        self.connection.host_id().to_string()
    }

    /// The offer's addresses, to save for [`OmlClient::connect`].
    #[must_use]
    pub fn addresses(&self) -> Vec<String> {
        self.addresses.clone()
    }

    /// When the host stops waiting for the person, as the host wrote it (RFC 3339).
    #[must_use]
    pub fn expires_at(&self) -> String {
        self.pending.expires_at.clone()
    }

    /// Waits until the person decides, or the request expires.
    pub async fn wait(&self) -> Result<PairingOutcome, OmlError> {
        let state = self
            .connection
            .wait_for_pairing(&self.pending, POLL_EVERY)
            .await?;
        Ok(match state {
            PairingState::Approved(grant) => PairingOutcome::Approved {
                grant_json: grant.to_string(),
            },
            PairingState::Refused => PairingOutcome::Refused,
            // `wait_for_pairing` never returns `Pending`: it gives up as expired.
            PairingState::Expired | PairingState::Pending => PairingOutcome::Expired,
        })
    }

    /// Gives the request up; the host takes it off its approval screen.
    pub async fn abandon(&self) -> Result<(), OmlError> {
        Ok(self
            .connection
            .abandon_pairing(&self.pending.pending_id)
            .await?)
    }

    /// The connection the request was made on, to go on with after approval.
    #[must_use]
    pub fn link(&self) -> Arc<HostLink> {
        Arc::new(HostLink {
            connection: self.connection.clone(),
        })
    }
}

/// An answer whose body has been read.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Reply {
    pub status: u16,
    /// The body as JSON text; `null` for an empty body.
    pub json: String,
    pub timings: Timings,
}

/// A connection to one host. Each call uses its own stream, so calls can run side by side.
#[derive(uniffi::Object)]
pub struct HostLink {
    connection: Arc<HostConnection>,
}

#[uniffi::export(async_runtime = "tokio")]
impl HostLink {
    #[must_use]
    pub fn host_id(&self) -> String {
        self.connection.host_id().to_string()
    }

    /// One request, for example `GET /oml/v0/capabilities` or `DELETE /oml/v0/grant`, with
    /// an optional JSON body as text. An error answer of the host comes back as
    /// [`OmlError::Host`].
    pub async fn call(
        &self,
        method: String,
        path: String,
        body_json: Option<String>,
    ) -> Result<Reply, OmlError> {
        let method = http::Method::from_bytes(method.as_bytes())
            .map_err(|_| invalid("that is not an HTTP method"))?;
        let body = body_json
            .as_deref()
            .map(|text| parse_json(text, "the body"))
            .transpose()?;
        let reply = self.connection.call(method, &path, body.as_ref()).await?;
        Ok(Reply {
            status: reply.status.as_u16(),
            json: reply.json.to_string(),
            timings: reply.timings.into(),
        })
    }

    /// Starts a streamed chat (spec 04 §4.5). `body_json` is the request without `stream`.
    /// With `max_wait_ms` the host answers `queue_busy` at once instead of making the
    /// request wait longer than that.
    pub async fn chat(
        &self,
        body_json: String,
        max_wait_ms: Option<u64>,
    ) -> Result<Arc<ChatAnswer>, OmlError> {
        let body = parse_json(&body_json, "the request")?;
        let max_wait = max_wait_ms.map(Duration::from_millis);
        let stream = self.connection.chat_stream(&body, max_wait).await?;
        let timings = stream.timings().into();
        let (cancel, _) = watch::channel(false);
        Ok(Arc::new(ChatAnswer {
            stream: tokio::sync::Mutex::new(State::Open(Box::new(stream))),
            cancel,
            timings: Mutex::new(timings),
        }))
    }
}

/// One thing from a chat answer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ChatEvent {
    /// A piece of the answer. `text` is the new text of the first choice, where the piece
    /// has any; `json` is the whole `chat.completion.chunk`, for anything else an app wants
    /// from it (a finish reason, usage, tool calls).
    Chunk { text: Option<String>, json: String },
    /// The request waits in the host's queue. Either number may be unknown.
    Waiting {
        position: Option<u64>,
        estimated_wait_ms: Option<u64>,
    },
}

enum State {
    Open(Box<ChatStream>),
    /// The answer ended: completely, or with an error that [`ChatAnswer::next`] returned.
    Over,
    Cancelled,
}

/// A streamed chat answer. Read it with [`ChatAnswer::next`] until that returns nothing.
/// To stop early, call [`ChatAnswer::cancel`] or let go of the object: both cancel the
/// request on the host.
#[derive(uniffi::Object)]
pub struct ChatAnswer {
    stream: tokio::sync::Mutex<State>,
    cancel: watch::Sender<bool>,
    timings: Mutex<Timings>,
}

#[uniffi::export(async_runtime = "tokio")]
impl ChatAnswer {
    /// The next event, or nothing once the answer is complete. After an error the answer is
    /// over. One call at a time: a second caller waits for the first.
    pub async fn next(&self) -> Result<Option<ChatEvent>, OmlError> {
        let mut cancelled = self.cancel.subscribe();
        let mut state = self.stream.lock().await;
        let stream = match &mut *state {
            State::Open(stream) => stream,
            State::Over => return Ok(None),
            State::Cancelled => return Err(OmlError::Cancelled),
        };
        let next = tokio::select! {
            // Dropping the stream is what cancels the request on the host.
            _ = cancelled.wait_for(|cancelled| *cancelled) => {
                *state = State::Cancelled;
                return Err(OmlError::Cancelled);
            }
            next = stream.next() => next,
        };
        *self.timings.lock().unwrap_or_else(PoisonError::into_inner) = stream.timings().into();
        match next {
            Ok(Some(oml_client::ChatEvent::Chunk(chunk))) => Ok(Some(ChatEvent::Chunk {
                text: chunk["choices"][0]["delta"]["content"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
                json: chunk.to_string(),
            })),
            Ok(Some(oml_client::ChatEvent::Queue(fields))) => Ok(Some(ChatEvent::Waiting {
                position: fields["position"].as_u64(),
                estimated_wait_ms: fields["estimated_wait_ms"].as_u64(),
            })),
            Ok(None) => {
                *state = State::Over;
                Ok(None)
            }
            Err(error) => {
                *state = State::Over;
                Err(error.into())
            }
        }
    }

    /// Stops the answer: the host is told, and a [`ChatAnswer::next`] that waits returns
    /// [`OmlError::Cancelled`]. Calling it after the end does nothing.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
        // No `next` is waiting: let go of the stream now.
        if let Ok(mut state) = self.stream.try_lock()
            && matches!(*state, State::Open(_))
        {
            *state = State::Cancelled;
        }
    }

    /// The timings so far; final once [`ChatAnswer::next`] has returned nothing.
    #[must_use]
    pub fn timings(&self) -> Timings {
        *self.timings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_is_read_for_the_confirmation_screen() {
        let host = "ab".repeat(32);
        let text = format!(
            "  oml:pair?v=0.1&h={host}&s=AAAAAAAAAAAAAAAAAAAAAA&e=1800000000\
             &a=192.168.1.20%3A4433&n=Desk%E2%80%AE%20PC\n"
        );
        let info = parse_offer(text).unwrap();
        assert_eq!(info.host_id, host);
        // The direction override is gone from the name.
        assert_eq!(info.host_name.as_deref(), Some("Desk PC"));
        assert_eq!(info.expires_at, 1_800_000_000);
        assert_eq!(info.addresses, ["192.168.1.20:4433"]);
        assert!(!info.needs_relay);

        assert!(matches!(
            parse_offer("https://example.com".into()),
            Err(OmlError::OfferInvalid { .. })
        ));
    }

    #[test]
    fn the_hosts_error_keeps_its_type_and_details() {
        use oml_proto::error::{ApiError, ErrorType};
        let api = ApiError::new(ErrorType::QueueBusy, "Busy.").with_detail("position", 2);
        let error = OmlError::from(ClientError::Api(api));
        assert_eq!(
            error,
            OmlError::Host {
                kind: "queue_busy".into(),
                status: 503,
                message: "Busy.".into(),
                param: None,
                details_json: r#"{"position":2}"#.into(),
            }
        );
        assert!(!needs_pairing_again(error));
        let revoked = ApiError::new(ErrorType::GrantRevoked, "No longer paired.");
        assert!(needs_pairing_again(ClientError::Api(revoked).into()));
        assert!(needs_pairing_again(OmlError::ClosedByHost));
    }

    #[test]
    fn a_key_is_32_bytes() {
        assert_eq!(generate_key().len(), 32);
        assert_ne!(generate_key(), generate_key());
    }
}
