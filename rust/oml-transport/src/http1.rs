//! One HTTP/1.1 exchange on one bidirectional QUIC stream (spec 02 §2.6).

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderValue, Request, Response, header};
use http_body_util::{BodyExt, Full};
use hyper::body::{Frame, Incoming};
use hyper_util::rt::TokioIo;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Duplex, remote_id};

/// The largest request or response head this crate reads, in bytes. The spec sets no limit.
pub const MAX_HEAD_BYTES: usize = 64 * 1024;

/// The body of a request as the host receives it.
pub type RequestBody = Incoming;

#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("the connection is closed: {0}")]
    Closed(String),
    #[error("the exchange failed: {0}")]
    Http(String),
    /// Nothing arrived for this long: the response head, or the next piece of the body.
    #[error("the other side sent nothing for {0:?}")]
    TimedOut(Duration),
    #[error("the body is longer than {0} bytes")]
    TooLarge(usize),
}

fn http_error(e: impl std::fmt::Display) -> ExchangeError {
    ExchangeError::Http(e.to_string())
}

/// An error from the app's side of an exchange: the stream or connection ending early is
/// [`ExchangeError::Closed`]; anything else is a message that isn't HTTP.
fn client_error(e: hyper::Error) -> ExchangeError {
    let io = std::error::Error::source(&e).is_some_and(|s| s.is::<std::io::Error>());
    if e.is_incomplete_message() || e.is_closed() || e.is_canceled() || io {
        ExchangeError::Closed(e.to_string())
    } else {
        ExchangeError::Http(e.to_string())
    }
}

/// How long the app's side of an exchange waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waits {
    /// For the response's status line and headers, from opening the stream.
    pub head: Duration,
    /// For each next piece of the body.
    pub idle: Duration,
    /// Whether to watch for a peer that is gone (see [`exchange`]). For a request on a kept
    /// connection that may have outlived its host; not for a fresh connection, where the
    /// handshake just proved the peer is there.
    pub probe: bool,
}

/// The app's side: opens a stream, writes `request` and returns the response once its head has
/// arrived. `Host` is set to the host's endpoint id.
///
/// Dropping the returned response before its body ends cancels the request (§2.6): both
/// halves of the stream are dropped, which tells the host to stop sending (QUIC
/// `STOP_SENDING`, error code 0) and ends the app's own half.
///
/// With [`Waits::probe`]: the peer's QUIC stack acknowledges packets on its own, without
/// waiting for the host's program, and retransmits are sent while nothing is acknowledged.
/// So when nothing at all comes back on the connection within [`probe_wait`] of sending,
/// the peer is taken to be gone (a host that restarted or a computer that slept, under a
/// kept connection): the connection is closed here and the exchange ends
/// [`ExchangeError::Closed`], with [`crate::lost`] true, instead of waiting for QUIC's idle
/// timeout. On a very lossy link this can fire although the host has the request; the
/// caller may then send it again, and the host stops the first one when the close reaches
/// it.
pub async fn exchange(
    connection: &Connection,
    request: Request<Bytes>,
    waits: Waits,
) -> Result<Response<ResponseBody>, ExchangeError> {
    let heard = connection.stats().udp_rx.datagrams;
    let within = probe_wait(connection);
    let sent = async {
        tokio::select! {
            response = send(connection, request) => response,
            () = silent(connection, heard, within), if waits.probe => {
                crate::close(connection);
                Err(ExchangeError::Closed(format!("nothing came back within {within:?}")))
            }
        }
    };
    let head = tokio::time::timeout(waits.head, sent).await;
    let response = head.map_err(|_| ExchangeError::TimedOut(waits.head))??;
    Ok(response.map(|(body, driver)| ResponseBody {
        body,
        idle: waits.idle,
        _driver: driver,
    }))
}

/// The shortest wait for anything at all to come back after sending, with [`Waits::probe`].
pub const PROBE: Duration = Duration::from_secs(3);

/// How long [`exchange`] waits for anything to come back: [`PROBE`], or six retransmit
/// timeouts if that is longer. A retransmit timeout is taken as three round trips, a
/// cautious stand-in for QUIC's own (RFC 9002 §6.2: the smoothed round trip, four times
/// its variation and the peer's ack delay). So on a slow link the peer has had several
/// retransmits to answer before it is given up. The round trip is the largest over the
/// connection's open paths, so a path that has closed (multipath) is not counted.
pub fn probe_wait(connection: &Connection) -> Duration {
    let paths = connection.paths();
    let rtt = paths
        .iter()
        .map(|path| path.rtt())
        .max()
        .unwrap_or_default();
    PROBE.max(rtt * 3 * 6)
}

/// Ends after `within` if the connection received nothing since it had received `heard`
/// datagrams; never ends once something arrived.
async fn silent(connection: &Connection, heard: u64, within: Duration) {
    let step = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < within {
        tokio::time::sleep(step).await;
        waited += step;
        if connection.stats().udp_rx.datagrams > heard {
            return std::future::pending().await;
        }
    }
}

async fn send(
    connection: &Connection,
    mut request: Request<Bytes>,
) -> Result<Response<(Incoming, AbortOnDrop)>, ExchangeError> {
    let (send, recv) = connection
        .open_bi()
        .await
        .map_err(|e| ExchangeError::Closed(e.to_string()))?;
    let host =
        HeaderValue::from_str(&remote_id(connection).to_string()).expect("hex is a header value");
    request.headers_mut().insert(header::HOST, host);

    let io: TokioIo<Duplex> = TokioIo::new(tokio::io::join(recv, send));
    let (mut sender, driver) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(MAX_HEAD_BYTES)
        .handshake(io)
        .await
        .map_err(client_error)?;
    // The driver moves bytes between hyper and the stream. It ends when the exchange ends, and
    // it is stopped when the response is dropped, which drops both stream halves.
    let driver = AbortOnDrop(tokio::spawn(async move {
        let _ = driver.await;
    }));
    let response = sender
        .send_request(request.map(Full::new))
        .await
        .map_err(client_error)?;
    let (parts, body) = response.into_parts();
    Ok(Response::from_parts(parts, (body, driver)))
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A response body, read as it arrives.
pub struct ResponseBody {
    body: Incoming,
    idle: Duration,
    _driver: AbortOnDrop,
}

impl ResponseBody {
    /// The next piece of the body; `None` at its end. Waits for it as long as the exchange's
    /// idle time.
    pub async fn chunk(&mut self) -> Option<Result<Bytes, ExchangeError>> {
        self.chunk_within(self.idle).await
    }

    /// As [`ResponseBody::chunk`], with another wait for this piece only: for example longer
    /// while the request is still queued on the host.
    pub async fn chunk_within(&mut self, wait: Duration) -> Option<Result<Bytes, ExchangeError>> {
        loop {
            let Ok(frame) = tokio::time::timeout(wait, self.body.frame()).await else {
                return Some(Err(ExchangeError::TimedOut(wait)));
            };
            match frame? {
                Ok(frame) => {
                    if let Ok(data) = frame.into_data() {
                        return Some(Ok(data));
                    }
                }
                Err(e) => return Some(Err(client_error(e))),
            }
        }
    }

    /// The whole body, refused beyond `limit` bytes.
    pub async fn collect(mut self, limit: usize) -> Result<Bytes, ExchangeError> {
        let mut all = Vec::new();
        while let Some(piece) = self.chunk().await {
            let piece = piece?;
            if all.len() + piece.len() > limit {
                return Err(ExchangeError::TooLarge(limit));
            }
            all.extend_from_slice(&piece);
        }
        Ok(all.into())
    }
}

/// A response body the host writes: all at once ([`Body::full`]) or piece by piece
/// ([`Body::channel`], for server-sent events).
pub struct Body(Kind);

enum Kind {
    Full(Option<Bytes>),
    Channel(mpsc::Receiver<Bytes>),
}

/// The writing end of a streamed [`Body`].
pub struct BodySender(mpsc::Sender<Bytes>);

impl BodySender {
    /// Sends the next piece. `false` means the app is gone (it closed the stream, or the
    /// connection ended): stop the work for this request (§2.6).
    pub async fn send(&self, piece: impl Into<Bytes>) -> bool {
        self.0.send(piece.into()).await.is_ok()
    }

    /// Resolves when the app is gone.
    pub async fn closed(&self) {
        self.0.closed().await;
    }
}

impl Body {
    pub fn full(bytes: impl Into<Bytes>) -> Self {
        Self(Kind::Full(Some(bytes.into())))
    }

    pub fn empty() -> Self {
        Self(Kind::Full(None))
    }

    /// A body that ends when the sender is dropped. One piece waits at a time, so a slow
    /// reader slows the sender down.
    pub fn channel() -> (BodySender, Self) {
        let (tx, rx) = mpsc::channel(1);
        (BodySender(tx), Self(Kind::Channel(rx)))
    }
}

impl hyper::body::Body for Body {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        match &mut self.0 {
            Kind::Full(bytes) => Poll::Ready(
                bytes
                    .take()
                    .filter(|b| !b.is_empty())
                    .map(|b| Ok(Frame::data(b))),
            ),
            Kind::Channel(rx) => rx
                .poll_recv(cx)
                .map(|piece| piece.map(|b| Ok(Frame::data(b)))),
        }
    }

    fn is_end_stream(&self) -> bool {
        matches!(&self.0, Kind::Full(None))
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        match &self.0 {
            Kind::Full(bytes) => {
                hyper::body::SizeHint::with_exact(bytes.as_ref().map_or(0, |b| b.len() as u64))
            }
            Kind::Channel(_) => hyper::body::SizeHint::default(),
        }
    }
}

/// The host's side: reads one request from the stream, calls `handler`, writes its response
/// and closes the stream. A second request on the same stream is not read (§2.6: one stream,
/// one exchange).
pub async fn serve<H, F>(
    recv: RecvStream,
    send: SendStream,
    handler: H,
) -> Result<(), ExchangeError>
where
    H: FnOnce(Request<RequestBody>) -> F,
    F: Future<Output = Response<Body>>,
{
    let io: TokioIo<Duplex> = TokioIo::new(tokio::io::join(recv, send));
    // A mutex, not a cell, so that the future can run on a multi-threaded runtime.
    let handler = std::sync::Mutex::new(Some(handler));
    let service = hyper::service::service_fn(|request| {
        let handler = handler.lock().ok().and_then(|mut slot| slot.take());
        async move {
            let response = match handler {
                Some(handler) => handler(request).await,
                // Unreachable with keep-alive off; refuse rather than serve a second request.
                None => {
                    let mut refused = Response::new(Body::empty());
                    *refused.status_mut() = http::StatusCode::BAD_REQUEST;
                    refused
                }
            };
            Ok::<_, Infallible>(response)
        }
    });
    hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .max_buf_size(MAX_HEAD_BYTES)
        .serve_connection(io, service)
        .await
        .map_err(http_error)
}
