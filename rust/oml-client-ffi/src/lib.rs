//! The app side of Open Model Link for Swift and Kotlin: [`oml_client`] behind an interface
//! that UniFFI turns into those languages.
//!
//! What crosses the boundary is plain: text, numbers, JSON as text, and a few objects with
//! `async` methods. An app:
//!
//! 1. makes a key with [`generate_key`] and stores it where it never leaves the device (the
//!    Keychain or the Keystore, this device only, no backup). **This library never stores
//!    the key**; it holds it in memory while an [`OmlClient`] lives. It wipes the copies it
//!    makes itself. It can't wipe the copies made on the way across the language boundary,
//!    by UniFFI and by the app's own language: keep the key in as few places as you can.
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

use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oml_client::{ChatStream, Client, ClientError, HostConnection, PairingState, Pending};
use oml_proto::EndpointId;
use oml_proto::display::{clean, shorten};
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use serde_json::Value;
use tokio::sync::watch;
use zeroize::{Zeroize, Zeroizing};

uniffi::setup_scaffolding!();

/// How often [`Pairing::wait`] asks the host whether the person has decided.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// The longest one [`HostLink::call`] takes, however slowly the host sends its answer. Also
/// for [`Pairing::abandon`], and for [`HostLink::chat`] until the answer starts.
const CALL_TOTAL: Duration = Duration::from_secs(5 * 60);

/// The longest [`OmlClient::pair`] takes: connecting and sending the request.
const PAIR_TOTAL: Duration = Duration::from_secs(60);

/// The limits on a whole exchange. The client underneath limits each wait (to connect, for
/// an answer to start, between two pieces of it); these stop a host that keeps every single
/// wait short and still never finishes.
#[derive(Debug, Clone, Copy)]
struct Limits {
    pair: Duration,
    call: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pair: PAIR_TOTAL,
            call: CALL_TOTAL,
        }
    }
}

/// `work`, given up as [`OmlError::TimedOut`] after `limit`.
async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, ClientError>>,
) -> Result<T, OmlError> {
    match tokio::time::timeout(limit, work).await {
        Ok(done) => Ok(done?),
        Err(_) => Err(OmlError::TimedOut),
    }
}

/// The most characters of a message from outside that reach the app.
const MAX_MESSAGE_CHARS: usize = 500;
const MAX_PARAM_CHARS: usize = 200;

/// Text from a host or a network error, made fit to show: no control or direction-override
/// characters, and not longer than a message should be.
fn shown(text: &str, max_chars: usize) -> String {
    shorten(&clean(text), max_chars)
}

/// Why a call failed. `Host` is an error the host answered with (spec 04 §4.9); the others
/// are the client's own.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum OmlError {
    /// The host's typed error. `kind` is its `type`, for example `grant_revoked` or
    /// `queue_busy`. `message` is the host's sentence, cleaned and cut to a length an app
    /// can show; it is still the host's wording, so show it as what the host said.
    /// `details_json` is the error's `oml` object as JSON text (`{}` when the host sent
    /// none), as the host sent it: clean any text from it before showing it.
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
    /// The connection ended and the host did not close it: the device slept, the network
    /// changed, or the client was closed. Connect again; there is no need to pair again.
    #[error("the connection to the host was lost")]
    ConnectionLost,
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
        let message = shown(&error.to_string(), MAX_MESSAGE_CHARS);
        match error {
            ClientError::Api(api) => Self::Host {
                kind: serde_json::to_value(api.kind)
                    .ok()
                    .and_then(|kind| kind.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                status: api.kind.status(),
                message: shown(&api.message, MAX_MESSAGE_CHARS),
                param: api.param.map(|param| shown(&param, MAX_PARAM_CHARS)),
                details_json: Value::Object(api.oml).to_string(),
            },
            ClientError::OfferExpired => Self::OfferExpired,
            ClientError::OfferTooFarAhead => Self::OfferInvalid { message },
            ClientError::RelayNotSupported => Self::RelayNotSupported,
            ClientError::Unreachable(_) => Self::Unreachable { message },
            ClientError::ClosedByHost => Self::ClosedByHost,
            ClientError::ConnectionLost => Self::ConnectionLost,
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
///
/// Never true for `ConnectionLost`: a connection that ended by itself says nothing about the
/// pairing. And `ClosedByHost` counts on a connection made for the request; one kept from
/// earlier may have been closed since, so connect again once before acting on it.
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
        message: shown(&error.to_string(), MAX_MESSAGE_CHARS),
    })
}

/// Reads offer text, scanned or pasted, without connecting anywhere. It checks the format
/// only; whether the offer has expired is checked by [`OmlClient::pair`].
#[uniffi::export]
pub fn parse_offer(text: String) -> Result<OfferInfo, OmlError> {
    // The offer holds the pairing secret.
    let text = Zeroizing::new(text);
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

/// One app install's endpoint, for one key. Call [`OmlClient::close`] when done with it.
/// An object that is let go without that closes its connections too, a moment later.
///
/// Closing it, or letting go of it, ends every [`HostLink`], [`Pairing`] and
/// [`ChatAnswer`] made from it: their calls then fail. Keep the client for as long as
/// anything made from it is in use.
#[derive(uniffi::Object)]
pub struct OmlClient {
    client: Arc<Client>,
    /// Where the endpoint runs, for closing it when the object is let go.
    runtime: tokio::runtime::Handle,
    limits: Limits,
}

impl OmlClient {
    async fn start_with(secret_key: Vec<u8>, limits: Limits) -> Result<Arc<Self>, OmlError> {
        let secret_key = Zeroizing::new(secret_key);
        let mut key = Zeroizing::new([0u8; 32]);
        if secret_key.len() != key.len() {
            return Err(invalid("an app key is 32 bytes"));
        }
        key.copy_from_slice(&secret_key);
        let client = Client::new(&key).await?;
        Ok(Arc::new(Self {
            client: Arc::new(client),
            runtime: tokio::runtime::Handle::current(),
            limits,
        }))
    }
}

impl Drop for OmlClient {
    /// Without this the host would only learn that the app has gone when the connection
    /// times out, and would work on its requests until then. The foreign side frees objects
    /// on a thread of its own, so the closing is handed to the runtime.
    fn drop(&mut self) {
        let client = self.client.clone();
        self.runtime.spawn(async move { client.close().await });
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl OmlClient {
    /// Starts the endpoint for the app key `secret_key` (32 bytes, from [`generate_key`]).
    /// The copies this function holds are wiped, also when the call is cancelled. The copy
    /// UniFFI made to hand the bytes over, and the app's own, are not this library's to wipe.
    #[uniffi::constructor(name = "start")]
    pub async fn start(secret_key: Vec<u8>) -> Result<Arc<Self>, OmlError> {
        Self::start_with(secret_key, Limits::default()).await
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
        // The offer holds the pairing secret.
        let offer_text = Zeroizing::new(offer_text);
        let offer = read_offer(&offer_text)?;
        let manifest = manifest::parse(manifest_json.as_bytes(), V01_TYPES)
            .map_err(|error| invalid(format!("the manifest can't be used: {error}")))?;
        let (connection, pending) = within(self.limits.pair, async {
            let connection = self.client.connect_to_offer(&offer, unix_now()).await?;
            let pending = connection.pair(&offer, &manifest, unix_now()).await?;
            Ok((connection, pending))
        })
        .await?;
        Ok(Arc::new(Pairing {
            connection: Arc::new(connection),
            pending,
            addresses: offer.addrs.iter().map(ToString::to_string).collect(),
            limits: self.limits,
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
            limits: self.limits,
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
    limits: Limits,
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

    /// When the host stops waiting for the person, as the host wrote it (RFC 3339), cleaned
    /// and cut to 64 characters.
    #[must_use]
    pub fn expires_at(&self) -> String {
        shown(&self.pending.expires_at, 64)
    }

    /// Waits until the person decides, or the request expires. It never waits past the
    /// time the request expires by this device's clock, however the host answers.
    pub async fn wait(&self) -> Result<PairingOutcome, OmlError> {
        let left = self
            .pending
            .gives_up_at
            .saturating_duration_since(std::time::Instant::now());
        let waiting = self.connection.wait_for_pairing(&self.pending, POLL_EVERY);
        let Ok(state) = tokio::time::timeout(left + POLL_EVERY, waiting).await else {
            return Ok(PairingOutcome::Expired);
        };
        let state = state?;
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
        within(
            self.limits.call,
            self.connection.abandon_pairing(&self.pending.pending_id),
        )
        .await
    }

    /// The connection the request was made on, to go on with after approval.
    #[must_use]
    pub fn link(&self) -> Arc<HostLink> {
        Arc::new(HostLink {
            connection: self.connection.clone(),
            limits: self.limits,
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
    limits: Limits,
}

#[uniffi::export(async_runtime = "tokio")]
impl HostLink {
    #[must_use]
    pub fn host_id(&self) -> String {
        self.connection.host_id().to_string()
    }

    /// One request, for example `GET /oml/v0/capabilities` or `DELETE /oml/v0/grant`, with
    /// an optional JSON body as text. An error answer of the host comes back as
    /// [`OmlError::Host`]. A call that takes longer than five minutes in all ends as
    /// [`OmlError::TimedOut`].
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
        if !path.starts_with('/') || path.parse::<http::uri::PathAndQuery>().is_err() {
            return Err(invalid("a path starts with / and is a valid URI path"));
        }
        let call = self.connection.call(method, &path, body.as_ref());
        let reply = within(self.limits.call, call).await?;
        Ok(Reply {
            status: reply.status.as_u16(),
            json: reply.json.to_string(),
            timings: reply.timings.into(),
        })
    }

    /// Starts a streamed chat (spec 04 §4.5). `body_json` is the request without `stream`.
    /// With `max_wait_ms` the host answers `queue_busy` at once instead of making the
    /// request wait longer than that.
    ///
    /// A host that goes quiet is given up on by the client's own limits, and one that has
    /// not started its answer after five minutes too. A host that keeps sending text is not
    /// stopped unless `max_total_ms` is set: the call or the answer then ends as
    /// [`OmlError::TimedOut`] that long after this call. An app that sets no limit should
    /// limit what it keeps of the answer itself.
    pub async fn chat(
        &self,
        body_json: String,
        max_wait_ms: Option<u64>,
        max_total_ms: Option<u64>,
    ) -> Result<Arc<ChatAnswer>, OmlError> {
        let end_by = max_total_ms
            .and_then(|ms| tokio::time::Instant::now().checked_add(Duration::from_millis(ms)));
        let body = parse_json(&body_json, "the request")?;
        let max_wait = max_wait_ms.map(Duration::from_millis);
        // Until the answer starts: the limit of a call, or the app's own if that is shorter.
        let starting = self.connection.chat_stream(&body, max_wait);
        let start_by = tokio::time::Instant::now() + self.limits.call;
        let start_by = end_by.map_or(start_by, |end_by| end_by.min(start_by));
        let stream = within(
            start_by.saturating_duration_since(tokio::time::Instant::now()),
            starting,
        )
        .await?;
        let timings = stream.timings().into();
        let (cancel, _) = watch::channel(false);
        Ok(Arc::new(ChatAnswer {
            turn: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::Open(Box::new(stream))),
            cancel,
            end_by,
            timings: Mutex::new(timings),
        }))
    }
}

/// One thing from a chat answer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ChatEvent {
    /// A piece of the answer. `text` is the new text of the first choice, where the piece
    /// has any; `json` is the whole `chat.completion.chunk`, for anything else an app wants
    /// from it (a finish reason, usage, tool calls). The text is the model's: an app shows
    /// it as it shows any text from outside.
    Chunk { text: Option<String>, json: String },
    /// The request waits in the host's queue. Either number may be unknown.
    Waiting {
        position: Option<u64>,
        estimated_wait_ms: Option<u64>,
    },
}

enum State {
    Open(Box<ChatStream>),
    /// A [`ChatAnswer::next`] has the stream. If that call is dropped before it ends, the
    /// stream goes with it and this stays: the answer is then cancelled.
    Taken,
    /// The answer ended: completely, or with an error that [`ChatAnswer::next`] returned.
    Over,
    Cancelled,
}

/// A streamed chat answer. Read it with [`ChatAnswer::next`] until that returns nothing.
/// To stop early, call [`ChatAnswer::cancel`], cancel a `next` that is waiting, or let go
/// of the object: each cancels the request on the host.
#[derive(uniffi::Object)]
pub struct ChatAnswer {
    /// One `next` at a time.
    turn: tokio::sync::Mutex<()>,
    /// Never held across an `await`. `cancel` and the end of a `next` both decide under it,
    /// so a cancel can't fall between a `next` reading the flag and giving the stream back.
    state: Mutex<State>,
    cancel: watch::Sender<bool>,
    end_by: Option<tokio::time::Instant>,
    timings: Mutex<Timings>,
}

#[uniffi::export(async_runtime = "tokio")]
impl ChatAnswer {
    /// The next event, or nothing once the answer is complete. After an error the answer is
    /// over. One call at a time: a second caller waits for the first.
    pub async fn next(&self) -> Result<Option<ChatEvent>, OmlError> {
        let _turn = self.turn.lock().await;
        let mut cancelled = self.cancel.subscribe();
        let mut stream = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match std::mem::replace(&mut *state, State::Taken) {
                State::Open(stream) => stream,
                State::Over => {
                    *state = State::Over;
                    return Ok(None);
                }
                // `Taken` with nobody in a `next`: that call was dropped, and the stream
                // with it.
                State::Taken | State::Cancelled => {
                    *state = State::Cancelled;
                    return Err(OmlError::Cancelled);
                }
            }
        };
        let too_long = async {
            match self.end_by {
                Some(end_by) => tokio::time::sleep_until(end_by).await,
                None => std::future::pending().await,
            }
        };
        let next = tokio::select! {
            biased;
            _ = cancelled.wait_for(|cancelled| *cancelled) => None,
            () = too_long => Some(Err(OmlError::TimedOut)),
            next = stream.next() => Some(next.map_err(OmlError::from)),
        };
        *self.timings.lock().unwrap_or_else(PoisonError::into_inner) = stream.timings().into();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // Dropping the stream is what cancels the request on the host.
        let Some(next) = next.filter(|_| !*self.cancel.borrow()) else {
            *state = State::Cancelled;
            return Err(OmlError::Cancelled);
        };
        match next {
            Ok(Some(event)) => {
                *state = State::Open(stream);
                Ok(Some(match event {
                    oml_client::ChatEvent::Chunk(chunk) => ChatEvent::Chunk {
                        text: chunk["choices"][0]["delta"]["content"]
                            .as_str()
                            .filter(|text| !text.is_empty())
                            .map(str::to_owned),
                        json: chunk.to_string(),
                    },
                    oml_client::ChatEvent::Queue(fields) => ChatEvent::Waiting {
                        position: fields["position"].as_u64(),
                        estimated_wait_ms: fields["estimated_wait_ms"].as_u64(),
                    },
                }))
            }
            Ok(None) => {
                *state = State::Over;
                Ok(None)
            }
            Err(error) => {
                *state = State::Over;
                Err(error)
            }
        }
    }

    /// Stops the answer: the host is told, and a [`ChatAnswer::next`] that waits returns
    /// [`OmlError::Cancelled`], as does every later one. Calling it after the end does
    /// nothing.
    pub fn cancel(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match *state {
            // No `next` has the stream: let go of it now.
            State::Open(_) => *state = State::Cancelled,
            // A `next` has it, and sees this before it gives the stream back.
            State::Taken => {
                self.cancel.send_replace(true);
            }
            State::Over | State::Cancelled => {}
        }
    }

    /// The timings so far; final once [`ChatAnswer::next`] has returned nothing.
    #[must_use]
    pub fn timings(&self) -> Timings {
        *self.timings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod slow_host;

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
        // The host's words are cleaned and cut before an app can show them.
        let mut loud = ApiError::new(ErrorType::Internal, "Up\u{202e}side\ndown. ".repeat(100));
        loud.param = Some("a\u{7}b".into());
        let OmlError::Host { message, param, .. } = OmlError::from(ClientError::Api(loud)) else {
            panic!("not a host error");
        };
        // The cut text ends with a note of how much was left out.
        assert!(
            message.chars().count() <= MAX_MESSAGE_CHARS + 40,
            "{message}"
        );
        assert!(!message.contains(['\u{202e}', '\n']), "{message}");
        assert_eq!(param.as_deref(), Some("ab"));

        let revoked = ApiError::new(ErrorType::GrantRevoked, "No longer paired.");
        assert!(needs_pairing_again(ClientError::Api(revoked).into()));
        assert!(needs_pairing_again(OmlError::ClosedByHost));
        assert!(!needs_pairing_again(OmlError::ConnectionLost));
    }

    #[test]
    fn a_key_is_32_bytes() {
        assert_eq!(generate_key().len(), 32);
        assert_ne!(generate_key(), generate_key());
    }
}
