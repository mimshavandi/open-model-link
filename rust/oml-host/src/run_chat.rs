//! Running an accepted chat request: its turn in the queue, the model server, and the
//! answer as the app gets it, whole or streamed (spec 04 §4.4, §4.5; 05 §5.1).
//!
//! The model server is behind [`Backend`], which the embedding program implements. Nothing
//! a backend says reaches the app as it is: answers are rebuilt from the fields the API
//! defines, and a backend's error text stays on the host.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Response, StatusCode, header};
use oml_proto::error::{ApiError, ErrorType};
use oml_transport::{Body, BodySender};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::chat::{Chunks, completion};
use crate::host::{ChatTicket, Host, Turn};

/// Why a backend gave no answer. The text is for the person who runs the host; apps never
/// see it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    /// The model server can't be reached or can't run the model now.
    #[error("the model server is not available: {0}")]
    Unavailable(String),
    /// The model server answered with something that is not an answer.
    #[error("the model server failed: {0}")]
    Failed(String),
}

/// A streamed answer: the model server's `chat.completion.chunk` objects in order. The
/// stream ends when the sender is dropped. Dropping the receiver cancels the request.
pub type ChunkStream = mpsc::Receiver<Result<Value, BackendError>>;

pub enum ChatAnswer {
    /// A `chat.completion` object.
    Whole(Value),
    Stream(ChunkStream),
}

pub type BackendFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ChatAnswer, BackendError>> + Send + 'a>>;

/// The model server. `request` is an OpenAI-shaped chat request the host has checked, with
/// `model` a model id of the host; `stream: true` in it asks for [`ChatAnswer::Stream`].
/// When the returned future or the stream is dropped, the work is cancelled and the backend
/// must stop it.
pub trait Backend: Send + Sync + 'static {
    fn chat(&self, request: Value) -> BackendFuture<'_>;
}

/// Time limits for one chat request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatLimits {
    /// The longest a request waits for its turn.
    pub queue_wait: Duration,
    /// How long the model server has to begin a streamed answer, and for its first chunk.
    pub start: Duration,
    /// The longest silence between two chunks.
    pub idle: Duration,
    /// How long the model server has for an answer that is not streamed.
    pub whole: Duration,
    /// How long the app has to take a chunk. An app that stops reading is cancelled.
    pub write: Duration,
    /// How often queue feedback is sent while a request waits (04 §4.4).
    pub queue_events_every: Duration,
}

impl Default for ChatLimits {
    /// An hour in the queue, 10 minutes for an answer to begin, 2 minutes between chunks,
    /// 30 minutes for an answer that is not streamed, 30 seconds for the app to take a
    /// chunk, queue feedback every 2 seconds.
    fn default() -> Self {
        Self {
            queue_wait: Duration::from_secs(60 * 60),
            start: Duration::from_secs(10 * 60),
            idle: Duration::from_secs(2 * 60),
            whole: Duration::from_secs(30 * 60),
            write: Duration::from_secs(30),
            queue_events_every: Duration::from_secs(2),
        }
    }
}

/// The request's place in the queue. Given back when this is dropped: answered, failed, or
/// cancelled because the app went away.
struct Place {
    host: Arc<Host>,
    id: String,
}

impl Drop for Place {
    fn drop(&mut self) {
        self.host.finish(&self.id);
    }
}

fn error_response(error: &ApiError) -> Response<Body> {
    let mut response = Response::new(Body::full(Bytes::from(error.to_json().to_string())));
    *response.status_mut() =
        StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

fn unavailable(reason: &str) -> ApiError {
    ApiError::new(
        ErrorType::ModelUnavailable,
        "The model can't run on this computer right now.",
    )
    .with_detail("reason", reason)
}

fn failed() -> ApiError {
    ApiError::new(ErrorType::Internal, "The host failed to run the model.")
}

fn backend_error(error: &BackendError) -> ApiError {
    match error {
        BackendError::Unavailable(_) => unavailable("model_server_unavailable"),
        BackendError::Failed(_) => failed(),
    }
}

/// Waits until the request may start. With `feedback`, the position and the estimate go
/// into that stream each time they are worth sending (04 §4.4). `Err(None)`: the app has
/// gone.
async fn wait_for_turn(
    host: &Host,
    id: &str,
    limits: &ChatLimits,
    feedback: Option<&BodySender>,
) -> Result<(), Option<ApiError>> {
    let give_up = Instant::now() + limits.queue_wait;
    let mut last_sent: Option<(Instant, u64, Option<u64>)> = None;
    loop {
        match host.turn(id) {
            Turn::Start => return Ok(()),
            Turn::Gone => {
                return Err(Some(ApiError::new(
                    ErrorType::GrantRevoked,
                    "This app is no longer paired with this computer.",
                )));
            }
            Turn::Wait {
                position,
                estimated_wait_ms,
            } => {
                if Instant::now() >= give_up {
                    return Err(Some(
                        ApiError::new(
                            ErrorType::QueueBusy,
                            "This computer was busy with other work for too long.",
                        )
                        .with_detail("position", position)
                        .with_detail("estimated_wait_ms", estimated_wait_ms),
                    ));
                }
                let due = last_sent.is_none_or(|(at, was, estimate)| {
                    was != position
                        || estimate != estimated_wait_ms
                        || at.elapsed() >= limits.queue_events_every
                });
                if let (true, Some(sender)) = (due, feedback) {
                    let fields =
                        json!({ "position": position, "estimated_wait_ms": estimated_wait_ms });
                    if !send(sender, limits, format!(": oml-queue {fields}\n\n")).await {
                        return Err(None);
                    }
                    last_sent = Some((Instant::now(), position, estimated_wait_ms));
                }
            }
        }
        // A change wakes this; the sleep bounds a wake-up that came between the question
        // and the wait.
        tokio::select! {
            () = host.queue_changed() => {}
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }
}

fn sse_head() -> (BodySender, Response<Body>) {
    let (sender, body) = Body::channel();
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    (sender, response)
}

/// Sends one piece, unless the app has gone or stopped reading.
async fn send(sender: &BodySender, limits: &ChatLimits, piece: String) -> bool {
    matches!(
        tokio::time::timeout(limits.write, sender.send(Bytes::from(piece))).await,
        Ok(true)
    )
}

async fn send_error(sender: &BodySender, limits: &ChatLimits, error: &ApiError) {
    // After the head is sent, an error can only come inside the stream. The stream then
    // ends without `data: [DONE]`.
    send(sender, limits, format!("data: {}\n\n", error.to_json())).await;
}

/// Passes the model server's chunks on until the answer ends, the app goes, or a limit is
/// missed. Dropping `chunks` at the end cancels what the model server still does.
async fn pump(
    sender: BodySender,
    mut chunks: ChunkStream,
    mut rebuild: Chunks,
    limits: ChatLimits,
    _place: Place,
) {
    let mut wait = limits.start;
    loop {
        let next = tokio::select! {
            () = sender.closed() => return,
            next = tokio::time::timeout(wait, chunks.recv()) => next,
        };
        match next {
            Err(_) => return send_error(&sender, &limits, &unavailable("no_answer_in_time")).await,
            Ok(None) => {
                send(&sender, &limits, "data: [DONE]\n\n".to_owned()).await;
                return;
            }
            Ok(Some(Err(error))) => {
                return send_error(&sender, &limits, &backend_error(&error)).await;
            }
            Ok(Some(Ok(chunk))) => {
                let line = format!("data: {}\n\n", rebuild.next(&chunk));
                if !send(&sender, &limits, line).await {
                    return;
                }
                wait = limits.idle;
            }
        }
    }
}

/// Asks the backend, within `within`.
async fn ask(
    backend: &dyn Backend,
    request: Value,
    within: Duration,
) -> Result<ChatAnswer, ApiError> {
    match tokio::time::timeout(within, backend.chat(request)).await {
        Err(_) => Err(unavailable("no_answer_in_time")),
        Ok(Err(error)) => Err(backend_error(&error)),
        Ok(Ok(answer)) => Ok(answer),
    }
}

/// Runs the chat request of `ticket` and gives the response to write. `now` reads the
/// clock, in Unix seconds.
///
/// A request that can start at once, or that didn't ask for queue feedback, gets its
/// response when the model server has begun to answer, so a failure before that is an
/// ordinary error response. A streamed request that waits and asked for feedback gets a
/// `200` at once, with the feedback in the stream.
pub async fn answer_chat(
    host: Arc<Host>,
    backend: Arc<dyn Backend>,
    ticket: ChatTicket,
    limits: ChatLimits,
    now: fn() -> u64,
) -> Response<Body> {
    let place = Place {
        host: host.clone(),
        id: ticket.id.clone(),
    };
    let plan = ticket.plan;
    let rebuild = Chunks::new(&plan.model, now());

    if plan.stream && ticket.queue_events && host.turn(&place.id) != Turn::Start {
        let (sender, response) = sse_head();
        tokio::spawn(async move {
            let waited = tokio::select! {
                () = sender.closed() => Err(None),
                waited = wait_for_turn(&host, &place.id, &limits, Some(&sender)) => waited,
            };
            match waited {
                Ok(()) => {}
                Err(None) => return,
                Err(Some(error)) => return send_error(&sender, &limits, &error).await,
            }
            let asked = tokio::select! {
                () = sender.closed() => return,
                asked = ask(backend.as_ref(), plan.request, limits.start) => asked,
            };
            match asked {
                Ok(ChatAnswer::Stream(chunks)) => {
                    pump(sender, chunks, rebuild, limits, place).await;
                }
                Ok(ChatAnswer::Whole(_)) => send_error(&sender, &limits, &failed()).await,
                Err(error) => send_error(&sender, &limits, &error).await,
            }
        });
        return response;
    }

    if let Err(error) = wait_for_turn(&host, &place.id, &limits, None).await {
        return error_response(&error.unwrap_or_else(failed));
    }
    let within = if plan.stream {
        limits.start
    } else {
        limits.whole
    };
    match (
        ask(backend.as_ref(), plan.request, within).await,
        plan.stream,
    ) {
        (Err(error), _) => error_response(&error),
        (Ok(ChatAnswer::Stream(chunks)), true) => {
            let (sender, response) = sse_head();
            tokio::spawn(pump(sender, chunks, rebuild, limits, place));
            response
        }
        (Ok(ChatAnswer::Whole(answer)), false) => match completion(&answer, &plan.model, now()) {
            Ok(answer) => {
                let mut response = Response::new(Body::full(Bytes::from(answer.to_string())));
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("application/json"),
                );
                response
            }
            Err(_) => error_response(&failed()),
        },
        // The backend answered in the other form than the one asked for.
        (Ok(_), _) => error_response(&failed()),
    }
}
