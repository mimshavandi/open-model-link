//! The app side of Open Model Link: connect to a host on the same network, pair, and call its
//! API (spec 01 §1.3, 02, 04).
//!
//! A [`Client`] holds one app key, which pairs with one host (§1.1). Storing that key so that
//! it never leaves the device is the caller's job; this crate only holds it in memory.
//!
//! Every exchange reports [`Timings`], taken at the same points each time.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Method, Request, StatusCode, header};
use oml_proto::EndpointId;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::Manifest;
use oml_proto::offer::Offer;
use oml_proto::pairing::{CheckPhrase, parse_nonce, proof};
use oml_transport::{Endpoint, ExchangeError, ResponseBody, Role, TransportError};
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
    /// A streamed answer ended before `data: [DONE]`.
    #[error("the answer was cut off")]
    CutOff,
    /// The host's answer doesn't follow the specification.
    #[error("the host's answer doesn't follow the specification: {0}")]
    Protocol(String),
}

impl From<ExchangeError> for ClientError {
    fn from(e: ExchangeError) -> Self {
        match e {
            ExchangeError::Closed(_) => Self::ClosedByHost,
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

/// One app install's endpoint.
pub struct Client {
    endpoint: Endpoint,
}

impl Client {
    /// Starts the endpoint for the app key `secret_key` (32 bytes, Ed25519).
    pub async fn new(secret_key: &[u8; 32]) -> Result<Self, ClientError> {
        Ok(Self {
            endpoint: oml_transport::bind(Role::App, secret_key, &[]).await?,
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
        let connection = oml_transport::connect(&self.endpoint, host, addrs).await?;
        Ok(HostConnection {
            connection,
            app_id: self.id(),
            host_id: *host,
            connect: started.elapsed(),
        })
    }

    /// Connects to the host an offer names. Call it only after the user has confirmed the
    /// host's name (§1.2). `now` is the current Unix time in seconds.
    pub async fn connect_to_offer(
        &self,
        offer: &Offer,
        now: u64,
    ) -> Result<HostConnection, ClientError> {
        if offer.is_expired(now) {
            return Err(ClientError::OfferExpired);
        }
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
}

/// A pairing request the host accepted (§1.3 step 4): show [`Pending::phrase`] until the
/// exchange ends, and poll [`HostConnection::pairing_state`].
#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub pending_id: String,
    /// The check phrase, computed from the host's nonce.
    pub phrase: CheckPhrase,
    /// When the request expires, RFC 3339, as the host wrote it.
    pub expires_at: String,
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
        let (response, started, first_byte) = self.send(method, path, body, &[]).await?;
        let status = response.status();
        let bytes = response.into_body().collect(MAX_JSON_BYTES).await?;
        let json = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|e| ClientError::Protocol(format!("not JSON: {e}")))?
        };
        if !status.is_success() {
            return Err(api_error(status, &json));
        }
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
        let response = oml_transport::exchange(&self.connection, request).await?;
        Ok((response, started, started.elapsed()))
    }

    /// Sends the pairing request (§1.3 steps 2 to 5) and returns the check phrase to show.
    pub async fn pair(&self, offer: &Offer, manifest: &Manifest) -> Result<Pending, ClientError> {
        let proof = proof(
            &offer.secret,
            &self.host_id,
            &self.app_id,
            manifest.digest(),
        );
        let body = serde_json::json!({ "manifest": manifest.value(), "proof": proof });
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
        })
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
        let mut headers = vec![("OML-Queue-Events", "1".to_owned())];
        if let Some(wait) = max_wait {
            headers.push(("OML-Max-Wait", wait.as_millis().to_string()));
        }
        let (response, started, first_byte) = self
            .send(Method::POST, "/v1/chat/completions", Some(&body), &headers)
            .await?;
        let status = response.status();
        if !status.is_success() {
            let bytes = response.into_body().collect(MAX_JSON_BYTES).await?;
            let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            return Err(api_error(status, &json));
        }
        Ok(ChatStream {
            body: response.into_body(),
            parser: sse::Parser::default(),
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
        None => ClientError::Protocol(format!("status {status} without an error body")),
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
            let Some(piece) = self.body.chunk().await else {
                return Err(ClientError::CutOff);
            };
            let piece = piece.map_err(|_| ClientError::CutOff)?;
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
                        self.ready.push_back(ChatEvent::Queue(json));
                    }
                }
            }
        }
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
pub fn needs_pairing_again(error: &ClientError) -> bool {
    matches!(error, ClientError::ClosedByHost)
        || matches!(error, ClientError::Api(e) if e.kind == ErrorType::GrantRevoked)
}
