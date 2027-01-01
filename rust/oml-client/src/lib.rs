//! The app side of Open Model Link: connect to a host on the same network, pair, and call its
//! API (spec 01 §1.3, 02, 04).
//!
//! A [`Client`] holds one app key, which pairs with one host (§1.1). Storing that key so that
//! it never leaves the device is the caller's job; this crate only holds it in memory.
//!
//! Every exchange reports [`Timings`], taken at the same points each time.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use oml_proto::EndpointId;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::{MAX_PAIR_BODY_BYTES, Manifest};
use oml_proto::offer::{Offer, OfferTimeError};
use oml_proto::pairing::{CheckPhrase, parse_nonce, proof};
use oml_transport::{Endpoint, ExchangeError, ResponseBody, Role, TransportError, Waits};
use serde_json::Value;

pub mod sse;

pub use oml_transport::generate_key;

/// The largest JSON answer this client reads, in bytes.
pub const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The host answered with an error of spec 04 §4.9.
    #[error("{}: {}", .0.kind.status(), .0.message)]
    Api(ApiError),
    /// The offer's expiry has passed.
    #[error("the pairing offer has expired")]
    OfferExpired,
    /// The offer's expiry is further ahead than a host may set it: the offer is not a real one,
    /// or a clock is wrong.
    #[error("{}", OfferTimeError::TooFarAhead)]
    OfferTooFarAhead,
    /// The offer names a relay; this client works on the same network only.
    #[error("the pairing offer needs a relay, which this client doesn't use")]
    RelayNotSupported,
    /// The host could not be reached.
    #[error(transparent)]
    Unreachable(#[from] TransportError),
    /// The host closed the connection without an answer. It may no longer be paired with this
    /// app (§1.6); don't retry without end.
    #[error("the host closed the connection without an answer")]
    ClosedByHost,
    /// The connection ended and the host did not close it: nothing arrived for too long (the
    /// device slept, the network changed), or this side closed it. Connect again; the pairing
    /// is not in question.
    #[error("the connection to the host was lost")]
    ConnectionLost,
    /// A streamed answer ended before `data: [DONE]`.
    #[error("the answer was cut off")]
    CutOff,
    /// The host sent nothing for this long: no response head, or no next piece of a body.
    #[error("the host sent nothing for {0:?}")]
    TimedOut(Duration),
    /// The host answered with this status and no error body this draft defines.
    #[error("the host answered {0} without an error this client knows")]
    UnexpectedStatus(StatusCode),
    /// The manifest and its proof are larger than a host reads (64 KiB, 01 §1.3).
    #[error("the pairing request is larger than 64 KiB")]
    PairingRequestTooLarge,
    /// The host's answer doesn't follow the specification.
    #[error("the host's answer doesn't follow the specification: {0}")]
    Protocol(String),
}

impl From<OfferTimeError> for ClientError {
    fn from(e: OfferTimeError) -> Self {
        match e {
            OfferTimeError::Expired => Self::OfferExpired,
            OfferTimeError::TooFarAhead => Self::OfferTooFarAhead,
        }
    }
}

impl From<ExchangeError> for ClientError {
    fn from(e: ExchangeError) -> Self {
        match e {
            ExchangeError::Closed(_) => Self::ClosedByHost,
            ExchangeError::TimedOut(wait) => Self::TimedOut(wait),
            other => Self::Protocol(other.to_string()),
        }
    }
}

/// Where the time of one exchange went, measured in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// From dialling to the end of the handshake, for the connection this exchange used.
    pub connect: Duration,
    /// From opening the stream to the response's status line and headers. It includes any
    /// time the request waited in the host's queue.
    pub first_byte: Duration,
    /// From opening the stream to the end of the body. For a stream still being read, up to
    /// now.
    pub total: Duration,
    /// The host's last estimate of the wait while the request was queued, from queue events
    /// (04 §4.4). `None` when the host sent none. The specification has no figure for the
    /// wait after the fact.
    pub queue_estimate: Option<Duration>,
}

/// How long the client waits for the host. Change them for a slow link or a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// For the connection's handshake.
    pub connect: Duration,
    /// For a response's status line and headers. A chat's `max_wait` is added to it.
    pub response: Duration,
    /// For each next piece of a response body. In a chat stream: for the next sign of
    /// progress (see [`HostConnection::chat_stream`]).
    pub idle: Duration,
    /// For a whole chat, from sending the request to the end of its stream. `None` (the
    /// default) sets no limit: a host that keeps sending real text is not stopped, and ending
    /// such an answer is the app's choice.
    pub chat_total: Option<Duration>,
}

impl Default for Timeouts {
    /// 10 seconds to connect, 30 for a response to start, 60 between pieces of a body, and no
    /// limit on a whole chat.
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            response: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            chat_total: None,
        }
    }
}

/// Whether a chunk of a chat stream moves the answer on: text or another filled field in a
/// choice's `delta` (the `role` alone doesn't count), a `finish_reason`, or `usage`.
fn carries_content(chunk: &Value) -> bool {
    let filled = |value: &Value| match value {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    };
    let in_choice = |choice: &Value| {
        filled(&choice["finish_reason"])
            || choice["delta"].as_object().is_some_and(|delta| {
                delta
                    .iter()
                    .any(|(name, value)| name != "role" && filled(value))
            })
    };
    filled(&chunk["usage"])
        || chunk["choices"]
            .as_array()
            .is_some_and(|choices| choices.iter().any(in_choice))
}

/// The longest `max_wait` this client sends and waits by; a longer one is cut to it. The
/// specification sets no cap; this one is this implementation's.
pub const MAX_WAIT: Duration = Duration::from_secs(60 * 60);

/// The longest value a [`Timeouts`] field is taken as; a longer one is cut to it.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// A pending request expires this long after its offer (01 §1.3 step 7).
const PENDING_AFTER_OFFER_SECS: u64 = 5 * 60;

/// One app install's endpoint.
pub struct Client {
    endpoint: Endpoint,
    timeouts: Timeouts,
}

impl Client {
    /// Starts the endpoint for the app key `secret_key` (32 bytes, Ed25519), with the default
    /// [`Timeouts`].
    pub async fn new(secret_key: &[u8; 32]) -> Result<Self, ClientError> {
        Self::with_timeouts(secret_key, Timeouts::default()).await
    }

    pub async fn with_timeouts(
        secret_key: &[u8; 32],
        timeouts: Timeouts,
    ) -> Result<Self, ClientError> {
        let timeouts = Timeouts {
            connect: timeouts.connect.min(MAX_TIMEOUT),
            response: timeouts.response.min(MAX_TIMEOUT),
            idle: timeouts.idle.min(MAX_TIMEOUT),
            chat_total: timeouts.chat_total.map(|total| total.min(MAX_TIMEOUT)),
        };
        Ok(Self {
            endpoint: oml_transport::bind(Role::App, secret_key, &[]).await?,
            timeouts,
        })
    }

    /// This install's endpoint id, the `app_id` of the pairing proof.
    pub fn id(&self) -> EndpointId {
        oml_transport::id_of(&self.endpoint)
    }

    /// Connects to a host at direct addresses.
    pub async fn connect(
        &self,
        host: &EndpointId,
        addrs: &[SocketAddr],
    ) -> Result<HostConnection, ClientError> {
        let started = Instant::now();
        let connection =
            oml_transport::connect(&self.endpoint, host, addrs, self.timeouts.connect).await?;
        Ok(HostConnection {
            connection,
            timeouts: self.timeouts,
            app_id: self.id(),
            host_id: *host,
            connect: started.elapsed(),
            used: AtomicBool::new(false),
        })
    }

    /// Connects to the host an offer names. Call it only after the user has confirmed the
    /// host's name (§1.2). `now` is the current Unix time in seconds.
    pub async fn connect_to_offer(
        &self,
        offer: &Offer,
        now: u64,
    ) -> Result<HostConnection, ClientError> {
        offer.usable_at(now)?;
        if offer.relay.is_some() && offer.addrs.is_empty() {
            return Err(ClientError::RelayNotSupported);
        }
        self.connect(&offer.host_id, &offer.addrs).await
    }

    /// Closes the endpoint and its connections.
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

/// A connection to one host. Each call uses its own stream (02 §2.6).
pub struct HostConnection {
    connection: oml_transport::Connection,
    app_id: EndpointId,
    host_id: EndpointId,
    connect: Duration,
    timeouts: Timeouts,
    /// Set once a request has gone out on this connection: a chat after that watches for a
    /// host that is gone (see [`oml_transport::exchange`]).
    used: AtomicBool,
}

/// A pairing request the host accepted (§1.3 step 4): show [`Pending::phrase`] until the
/// exchange ends, and wait with [`HostConnection::wait_for_pairing`].
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub pending_id: String,
    /// The check phrase, computed from the host's nonce.
    pub phrase: CheckPhrase,
    /// When the request expires, RFC 3339, as the host wrote it.
    pub expires_at: String,
    /// When this client stops waiting: five minutes after the offer's expiry, by the app's own
    /// clock (§1.3 step 7). An offer is refused when its expiry is more than an hour ahead, so
    /// neither the host nor the offer's text can make an app wait longer than that.
    pub gives_up_at: Instant,
}

/// The state of a pairing request (§1.3 step 7).
#[derive(Debug, Clone, PartialEq)]
pub enum PairingState {
    Pending,
    /// With the grant (§1.5).
    Approved(Value),
    Refused,
    Expired,
}

/// An answer whose body has been read.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: StatusCode,
    /// The body as JSON; `Null` for an empty body.
    pub json: Value,
    pub timings: Timings,
}

impl HostConnection {
    pub fn host_id(&self) -> &EndpointId {
        &self.host_id
    }

    /// One request with an optional JSON body. An error answer of §4.9 comes back as
    /// [`ClientError::Api`].
    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Reply, ClientError> {
        let (response, started, first_byte) = self
            .send(method, path, body, &[], self.timeouts.response, false)
            .await?;
        let status = response.status();
        let bytes = read_body(response.into_body()).await?;
        if !status.is_success() {
            // Whatever the body is, the status is not lost.
            let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(api_error(status, &json));
        }
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|e| ClientError::Protocol(format!("not JSON: {e}")))?
        };
        let timings = Timings {
            connect: self.connect,
            first_byte,
            total: started.elapsed(),
            queue_estimate: None,
        };
        Ok(Reply {
            status,
            json,
            timings,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        headers: &[(&'static str, String)],
        head: Duration,
        probe: bool,
    ) -> Result<(http::Response<ResponseBody>, Instant, Duration), ClientError> {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let bytes = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Bytes::from(serde_json::to_vec(json).expect("a JSON value always serializes"))
            }
            None => Bytes::new(),
        };
        let request = request
            .body(bytes)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let started = Instant::now();
        // Only a chat on a connection that has carried a request before, which may have
        // outlived its host. Not pairing, and not a fresh connection.
        let reused = self.used.swap(true, Ordering::Relaxed);
        let waits = Waits {
            head,
            idle: self.timeouts.idle,
            probe: probe && reused,
        };
        let response = oml_transport::exchange(&self.connection, request, waits)
            .await
            .map_err(|e| match e {
                // Not the host hanging up (§1.6): the connection itself is gone.
                ExchangeError::Closed(_) if oml_transport::lost(&self.connection) => {
                    ClientError::ConnectionLost
                }
                other => other.into(),
            })?;
        Ok((response, started, started.elapsed()))
    }

    /// Sends the pairing request (§1.3 steps 2 to 5) and returns the check phrase to show.
    /// `now` is the current Unix time in seconds.
    pub async fn pair(
        &self,
        offer: &Offer,
        manifest: &Manifest,
        now: u64,
    ) -> Result<Pending, ClientError> {
        let proof = proof(
            &offer.secret,
            &self.host_id,
            &self.app_id,
            manifest.digest(),
        );
        let body = serde_json::json!({ "manifest": manifest.value(), "proof": proof });
        if serde_json::to_vec(&body).map_or(0, |b| b.len()) > MAX_PAIR_BODY_BYTES {
            return Err(ClientError::PairingRequestTooLarge);
        }
        // The offer is text from outside. After this check its expiry is at most an hour
        // ahead, so the wait below is bounded and the sums can't overflow.
        offer.usable_at(now)?;
        let left = offer.expires_at - now + PENDING_AFTER_OFFER_SECS;
        let gives_up_at = Instant::now() + Duration::from_secs(left);
        let reply = self.call(Method::POST, "/oml/v0/pair", Some(&body)).await?;
        let field = |name: &str| {
            reply.json[name]
                .as_str()
                .ok_or_else(|| ClientError::Protocol(format!("the pairing answer has no {name}")))
        };
        let nonce = parse_nonce(field("nonce_h")?)
            .ok_or_else(|| ClientError::Protocol("nonce_h is not 16 bytes of base64url".into()))?;
        Ok(Pending {
            pending_id: field("pending_id")?.to_owned(),
            phrase: CheckPhrase::new(&self.host_id, &self.app_id, &nonce),
            expires_at: field("expires_at")?.to_owned(),
            gives_up_at,
        })
    }

    /// Asks for the state every `poll_every` until the host decides, and gives up at
    /// [`Pending::gives_up_at`] with [`PairingState::Expired`]. It never returns
    /// [`PairingState::Pending`].
    pub async fn wait_for_pairing(
        &self,
        pending: &Pending,
        poll_every: Duration,
    ) -> Result<PairingState, ClientError> {
        loop {
            let state = self.pairing_state(&pending.pending_id).await?;
            if state != PairingState::Pending {
                return Ok(state);
            }
            let left = pending
                .gives_up_at
                .saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(PairingState::Expired);
            }
            tokio::time::sleep(poll_every.min(left)).await;
        }
    }

    /// Asks for the state of a pairing request (§1.3 step 7).
    pub async fn pairing_state(&self, pending_id: &str) -> Result<PairingState, ClientError> {
        let reply = self
            .call(Method::GET, &pair_path(pending_id)?, None)
            .await?;
        match reply.json["state"].as_str() {
            Some("pending") => Ok(PairingState::Pending),
            Some("approved") => match reply.json.get("grant") {
                Some(grant) if grant.is_object() => Ok(PairingState::Approved(grant.clone())),
                _ => Err(ClientError::Protocol(
                    "approved, but without a grant".into(),
                )),
            },
            Some("refused") => Ok(PairingState::Refused),
            Some("expired") => Ok(PairingState::Expired),
            other => Err(ClientError::Protocol(format!(
                "unknown pairing state {other:?}"
            ))),
        }
    }

    /// Gives up a pairing request; the host removes it from its approval screen.
    pub async fn abandon_pairing(&self, pending_id: &str) -> Result<(), ClientError> {
        self.call(Method::DELETE, &pair_path(pending_id)?, None)
            .await
            .map(|_| ())
    }

    /// Starts a streamed chat completion (04 §4.5). `body` is the request without `stream`;
    /// this sets `"stream": true`. `max_wait` becomes `OML-Max-Wait`. Queue events are always
    /// asked for.
    ///
    /// What is bounded, and what is not:
    ///
    /// - The response must start within the response time plus `max_wait` (at most
    ///   [`MAX_WAIT`]): waiting in the host's queue is not silence.
    /// - The first chunk with content must arrive within `max_wait`, the response time and
    ///   one idle time, counted together from sending the request, whatever else the host
    ///   sends. Without `max_wait`, [`MAX_WAIT`] stands in for it, so queue feedback can keep
    ///   a request alive for about an hour.
    /// - After that, the stream never goes longer than the idle time without progress.
    ///   Progress is a chunk with content (text or another filled field in a `delta`, a
    ///   `finish_reason`, or `usage`), or queue feedback while the request is still queued.
    ///   Empty chunks and other comment lines are not progress.
    /// - A host that keeps sending content is not stopped, unless [`Timeouts::chat_total`]
    ///   is set. Ending a long answer is the app's choice: drop the stream.
    ///
    /// A missed limit ends the stream as [`ClientError::TimedOut`].
    pub async fn chat_stream(
        &self,
        body: &Value,
        max_wait: Option<Duration>,
    ) -> Result<ChatStream, ClientError> {
        let mut body = body.clone();
        match body.as_object_mut() {
            Some(fields) => fields.insert("stream".into(), Value::Bool(true)),
            None => {
                return Err(ClientError::Protocol(
                    "a chat request is a JSON object".into(),
                ));
            }
        };
        let max_wait = max_wait.map(|wait| wait.min(MAX_WAIT));
        let mut headers = vec![("OML-Queue-Events", "1".to_owned())];
        if let Some(wait) = max_wait {
            headers.push(("OML-Max-Wait", wait.as_millis().to_string()));
        }
        // One budget, counted from sending the request, for the response to start and for the
        // first chunk with content: the wait in the queue the app accepted (the cap without
        // `max_wait`: queue feedback may then keep the request alive that long), the time for
        // a response to start, and one idle time.
        let queued = max_wait.unwrap_or_default();
        let answer_within =
            max_wait.unwrap_or(MAX_WAIT) + self.timeouts.response + self.timeouts.idle;
        let total = self.timeouts.chat_total;
        let head = (self.timeouts.response + queued).min(total.unwrap_or(Duration::MAX));
        let (response, started, first_byte) = self
            .send(
                Method::POST,
                "/v1/chat/completions",
                Some(&body),
                &headers,
                head,
                true,
            )
            .await?;
        let status = response.status();
        if !status.is_success() {
            let bytes = read_body(response.into_body()).await?;
            let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(api_error(status, &json));
        }
        Ok(ChatStream {
            body: response.into_body(),
            parser: sse::Parser::default(),
            idle: self.timeouts.idle,
            window: self.timeouts.idle + queued,
            quiet_until: Instant::now() + self.timeouts.idle + queued,
            answer_by: Some((started + answer_within, answer_within)),
            end_by: total.map(|total| (started + total, total)),
            ready: std::collections::VecDeque::new(),
            done: false,
            started,
            timings: Timings {
                connect: self.connect,
                first_byte,
                total: first_byte,
                queue_estimate: None,
            },
        })
    }
}

/// Reads a JSON answer's body. A body that stops before its end was cut off.
async fn read_body(body: ResponseBody) -> Result<Bytes, ClientError> {
    body.collect(MAX_JSON_BYTES).await.map_err(|e| match e {
        ExchangeError::Closed(_) => ClientError::CutOff,
        other => other.into(),
    })
}

fn pair_path(pending_id: &str) -> Result<String, ClientError> {
    // The id is the host's, and goes into a path: refuse anything that could change the path.
    if pending_id.is_empty()
        || !pending_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(ClientError::Protocol(
            "the pending id has characters that can't go in a path".into(),
        ));
    }
    Ok(format!("/oml/v0/pair/{pending_id}"))
}

fn api_error(status: StatusCode, json: &Value) -> ClientError {
    match ApiError::from_json(json) {
        Some(error) if error.kind.status() == status.as_u16() => ClientError::Api(error),
        Some(error) => ClientError::Protocol(format!("{:?} with status {status}", error.kind)),
        None => ClientError::UnexpectedStatus(status),
    }
}

/// One thing from a chat stream.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// A `chat.completion.chunk`.
    Chunk(Value),
    /// Queue feedback while the request waits: the fields of a queue entry (05 §5.3), for
    /// example `position` and `estimated_wait_ms` (which may be null).
    Queue(Value),
}

/// A streamed chat answer. Dropping it before the end cancels the request on the host.
pub struct ChatStream {
    body: ResponseBody,
    parser: sse::Parser,
    idle: Duration,
    /// By when the next sign of progress must arrive, and how long that window was. Progress
    /// is a chunk of the answer, or queue feedback while the request is still queued. Any
    /// other comment line is not: a host can't hold a stream open with them.
    quiet_until: Instant,
    window: Duration,
    /// By when the first chunk with content must arrive, however much queue feedback comes,
    /// and how long that is from sending the request. `None` once it has arrived.
    answer_by: Option<(Instant, Duration)>,
    /// [`Timeouts::chat_total`], as a time.
    end_by: Option<(Instant, Duration)>,
    ready: std::collections::VecDeque<ChatEvent>,
    done: bool,
    started: Instant,
    timings: Timings,
}

impl ChatStream {
    /// The next event; `Ok(None)` after `data: [DONE]`. A stream that ends without it is
    /// [`ClientError::CutOff`]. An error the host sends inside the stream is
    /// [`ClientError::Api`].
    pub async fn next(&mut self) -> Result<Option<ChatEvent>, ClientError> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Ok(Some(event));
            }
            if self.done {
                return Ok(None);
            }
            let now = Instant::now();
            let (deadline, window) = [self.answer_by, self.end_by].into_iter().flatten().fold(
                (self.quiet_until, self.window),
                |first, other| {
                    if other.0 < first.0 { other } else { first }
                },
            );
            let left = deadline.saturating_duration_since(now);
            if left.is_zero() {
                return Err(ClientError::TimedOut(window));
            }
            let Some(piece) = self.body.chunk_within(left).await else {
                return Err(ClientError::CutOff);
            };
            let piece = piece.map_err(|e| match e {
                ExchangeError::TimedOut(_) => ClientError::TimedOut(window),
                _ => ClientError::CutOff,
            })?;
            let events = self
                .parser
                .push(&piece)
                .map_err(|e| ClientError::Protocol(e.to_string()))?;
            for event in events {
                match event {
                    sse::Event::Data(data) if data == "[DONE]" => {
                        self.done = true;
                        self.timings.total = self.started.elapsed();
                    }
                    sse::Event::Data(_) if self.done => {}
                    sse::Event::Data(data) => {
                        let json: Value = serde_json::from_str(&data).map_err(|e| {
                            ClientError::Protocol(format!("a chunk is not JSON: {e}"))
                        })?;
                        if let Some(error) = ApiError::from_json(&json) {
                            return Err(ClientError::Api(error));
                        }
                        // A chunk that carries nothing is passed on, but it is not
                        // progress: a host can't keep a stream open with empty ones.
                        if carries_content(&json) {
                            self.answer_by = None;
                            self.progress();
                        }
                        self.ready.push_back(ChatEvent::Chunk(json));
                    }
                    sse::Event::Comment(comment) => {
                        let Some(json) = comment.strip_prefix("oml-queue ") else {
                            continue;
                        };
                        let Ok(json) = serde_json::from_str::<Value>(json) else {
                            continue;
                        };
                        if let Some(ms) = json["estimated_wait_ms"].as_u64() {
                            self.timings.queue_estimate = Some(Duration::from_millis(ms));
                        }
                        // While queued, feedback keeps the stream alive for another idle
                        // time. It never shortens the wait the app already accepted.
                        let extended = Instant::now() + self.idle;
                        if self.answer_by.is_some() && extended > self.quiet_until {
                            self.window = self.idle;
                            self.quiet_until = extended;
                        }
                        self.ready.push_back(ChatEvent::Queue(json));
                    }
                }
            }
        }
    }

    fn progress(&mut self) {
        self.window = self.idle;
        self.quiet_until = Instant::now() + self.idle;
    }

    /// The timings so far; final once [`ChatStream::next`] has returned `Ok(None)`.
    pub fn timings(&self) -> Timings {
        let mut timings = self.timings;
        if !self.done {
            timings.total = self.started.elapsed();
        }
        timings
    }
}

/// True for the errors after which the app should stop and tell the user to pair again
/// (§1.6), rather than retry.
///
/// Never true for `ConnectionLost`: a connection that ended by itself says nothing about the
/// pairing. And `ClosedByHost` counts on a connection made for the request; one kept from
/// earlier may have been closed since, so connect again once before acting on it.
pub fn needs_pairing_again(error: &ClientError) -> bool {
    matches!(error, ClientError::ClosedByHost)
        || matches!(error, ClientError::Api(e) if e.kind == ErrorType::GrantRevoked)
}

#[cfg(test)]
mod tests {
    use super::carries_content;
    use serde_json::json;

    #[test]
    fn only_a_chunk_with_content_is_progress() {
        for empty in [
            json!({}),
            json!({"choices": []}),
            json!({"choices": [{"index": 0, "delta": {}}]}),
            json!({"choices": [{"delta": {"role": "assistant", "content": ""}, "finish_reason": null}]}),
            json!({"choices": [{"delta": {"content": null, "tool_calls": []}}], "usage": null}),
            json!({"id": "x", "object": "chat.completion.chunk", "model": "m"}),
        ] {
            assert!(!carries_content(&empty), "{empty}");
        }
        for filled in [
            json!({"choices": [{"delta": {"content": "Hi"}}]}),
            json!({"choices": [{"delta": {"reasoning_content": "Hm"}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{"}}]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            json!({"choices": [{"delta": {}}, {"delta": {"content": "second choice"}}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 5}}),
        ] {
            assert!(carries_content(&filled), "{filled}");
        }
    }
}
