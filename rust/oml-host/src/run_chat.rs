//! Running an accepted chat or embeddings request: its turn in the queue, the model server,
//! and the answer as the app gets it, whole or streamed (spec 04 §4.4 to §4.6; 05 §5.1).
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

use crate::chat::{ChatPlan, Chunks, EmbeddingsPlan, completion, embeddings};
use crate::host::{Host, Planned, Ticket, Turn};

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

pub type EmbeddingsFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Value, BackendError>> + Send + 'a>>;

/// The model server. For chat, `request` is an OpenAI-shaped chat request the host has checked, with
/// `model` a model id of the host; `stream: true` in it asks for [`ChatAnswer::Stream`].
/// When the returned future or the stream is dropped, the work is cancelled and the backend
/// must stop it.
pub trait Backend: Send + Sync + 'static {
    fn chat(&self, request: Value) -> BackendFuture<'_>;

    /// `request` is an OpenAI-shaped embeddings request with `model` a model id of the
    /// host, `input` a text or an array of texts, and `encoding_format: "float"`. The
    /// answer is OpenAI's embedding list.
    fn embeddings(&self, request: Value) -> EmbeddingsFuture<'_>;

    /// Called with each problem of the model server that made the host answer an app with
    /// an error. The app is told only that the model is unavailable or that the host
    /// failed, so this is where the person who runs the host learns why.
    fn report(&self, _problem: &str) {}
}

/// Time limits for one request to the model server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatLimits {
    /// The longest a request waits for its turn.
    pub queue_wait: Duration,
    /// How long the model server has to begin a streamed answer, and for its first chunk.
    pub start: Duration,
    /// The longest silence between two chunks.
    pub idle: Duration,
    /// How long an answer may take in all: one that is not streamed, embeddings, and a
    /// streamed one from the moment it begins. A model that never stops can't keep the
    /// host from other requests.
    pub whole: Duration,
    /// How long the app has to take a chunk. An app that stops reading is cancelled.
    pub write: Duration,
    /// How often queue feedback is sent while a request waits (04 §4.4).
    pub queue_events_every: Duration,
}

impl ChatLimits {
    /// The longest an accepted request can take from start to end under these limits.
    #[must_use]
    pub fn total(&self) -> Duration {
        self.queue_wait + self.start + self.whole + self.write
    }
}

impl Default for ChatLimits {
    /// An hour in the queue, 10 minutes for an answer to begin, 2 minutes between chunks,
    /// 30 minutes for a whole answer, streamed or not, 30 seconds for the app to take a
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
    /// Reads the clock, in Unix seconds.
    now: fn() -> u64,
}

impl Place {
    fn turn(&self) -> Turn {
        self.host.turn(&self.id, (self.now)())
    }

    /// The id the app sees for this answer.
    fn answer_id(&self) -> String {
        format!("chatcmpl-{}", self.id.trim_start_matches("req_"))
    }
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

fn revoked() -> ApiError {
    ApiError::new(
        ErrorType::GrantRevoked,
        "This app is no longer paired with this computer.",
    )
}

/// How long one line of queue feedback may wait for the app to take it.
const FEEDBACK_WAIT: Duration = Duration::from_millis(100);

/// Resolves when the request is no longer the host's: its app's grant ended.
async fn gone(place: &Place) {
    loop {
        tokio::select! {
            () = place.host.queue_changed() => {}
            () = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
        if place.turn() == Turn::Gone {
            return;
        }
    }
}

fn backend_error(backend: &dyn Backend, error: &BackendError) -> ApiError {
    backend.report(&error.to_string());
    match error {
        BackendError::Unavailable(_) => unavailable("model_server_unavailable"),
        BackendError::Failed(_) => failed(),
    }
}

/// Waits until the request may start. With `feedback`, the position and the estimate go
/// into that stream each time they are worth sending (04 §4.4). `Err(None)`: the app has
/// gone.
async fn wait_for_turn(
    place: &Place,
    limits: &ChatLimits,
    feedback: Option<&BodySender>,
) -> Result<(), Option<ApiError>> {
    let give_up = Instant::now() + limits.queue_wait;
    let mut last_sent: Option<(Instant, u64, Option<u64>)> = None;
    loop {
        match place.turn() {
            Turn::Start => return Ok(()),
            Turn::Gone => return Err(Some(revoked())),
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
                    // An app that doesn't read must not keep this request, and those behind
                    // it, from their turn: the feedback gets a moment, not `limits.write`.
                    let line = Bytes::from(format!(": oml-queue {fields}\n\n"));
                    match tokio::time::timeout(FEEDBACK_WAIT, sender.send(line)).await {
                        Ok(true) => {}
                        Ok(false) => return Err(None),
                        // Not taken in time: this one is left out.
                        Err(_) => {}
                    }
                    last_sent = Some((Instant::now(), position, estimated_wait_ms));
                }
            }
        }
        // A change wakes this; the sleep bounds a wake-up that came between the question
        // and the wait.
        tokio::select! {
            () = place.host.queue_changed() => {}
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

/// Passes the model server's chunks on until the answer ends, the app goes, its grant ends,
/// or a limit is missed. Dropping `chunks` at the end cancels what the model server still
/// does.
async fn pump(
    sender: BodySender,
    mut chunks: ChunkStream,
    mut rebuild: Chunks,
    limits: ChatLimits,
    backend: Arc<dyn Backend>,
    place: Place,
) {
    let mut wait = limits.start;
    let end_by = tokio::time::Instant::now() + limits.whole;
    // One for the whole answer: started anew for each chunk, it would never get to look.
    let gone = gone(&place);
    tokio::pin!(gone);
    loop {
        let next = tokio::select! {
            () = sender.closed() => return,
            () = tokio::time::sleep_until(end_by) => {
                backend.report("the answer took longer than the host allows");
                return send_error(&sender, &limits, &unavailable("answer_too_long")).await;
            }
            () = &mut gone => {
                return send_error(&sender, &limits, &revoked()).await;
            }
            next = tokio::time::timeout(wait, chunks.recv()) => next,
        };
        match next {
            Err(_) => {
                backend.report("the model server sent nothing for too long");
                return send_error(&sender, &limits, &unavailable("no_answer_in_time")).await;
            }
            Ok(None) => {
                send(&sender, &limits, "data: [DONE]\n\n".to_owned()).await;
                return;
            }
            Ok(Some(Err(error))) => {
                let error = backend_error(backend.as_ref(), &error);
                return send_error(&sender, &limits, &error).await;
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

/// Waits for the backend's `answer`, within `within`, for as long as the request is the
/// host's.
async fn ask<T>(
    place: &Place,
    backend: &dyn Backend,
    answer: impl Future<Output = Result<T, BackendError>>,
    within: Duration,
) -> Result<T, ApiError> {
    let asked = tokio::select! {
        () = gone(place) => return Err(revoked()),
        asked = tokio::time::timeout(within, answer) => asked,
    };
    match asked {
        Err(_) => {
            backend.report("the model server did not answer in time");
            Err(unavailable("no_answer_in_time"))
        }
        Ok(Err(error)) => Err(backend_error(backend, &error)),
        Ok(Ok(answer)) => Ok(answer),
    }
}

fn json_response(body: &Value) -> Response<Body> {
    let mut response = Response::new(Body::full(Bytes::from(body.to_string())));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

/// Runs the request of `ticket` and gives the response to write. `now` reads the clock, in
/// Unix seconds.
///
/// A request that can start at once, or that didn't ask for queue feedback, gets its
/// response when the model server has begun to answer, so a failure before that is an
/// ordinary error response. A streamed request that waits and asked for feedback gets a
/// `200` at once, with the feedback in the stream.
pub async fn answer_ticket(
    host: Arc<Host>,
    backend: Arc<dyn Backend>,
    ticket: Ticket,
    limits: ChatLimits,
    now: fn() -> u64,
) -> Response<Body> {
    let place = Place {
        host,
        id: ticket.id.clone(),
        now,
    };
    match ticket.plan {
        Planned::Chat(plan) => {
            answer_chat(place, backend, plan, ticket.queue_events, limits, now).await
        }
        Planned::Embeddings(plan) => answer_embeddings(place, backend, plan, limits).await,
    }
}

async fn answer_embeddings(
    place: Place,
    backend: Arc<dyn Backend>,
    plan: EmbeddingsPlan,
    limits: ChatLimits,
) -> Response<Body> {
    if let Err(error) = wait_for_turn(&place, &limits, None).await {
        return error_response(&error.unwrap_or_else(failed));
    }
    let asking = backend.embeddings(plan.request.clone());
    match ask(&place, backend.as_ref(), asking, limits.whole).await {
        Err(error) => error_response(&error),
        Ok(answer) => match embeddings(&answer, &plan) {
            Ok(Ok(answer)) => json_response(&answer),
            Ok(Err(error)) => error_response(&error),
            Err(problem) => {
                backend.report(&problem.to_string());
                error_response(&failed())
            }
        },
    }
}

async fn answer_chat(
    place: Place,
    backend: Arc<dyn Backend>,
    plan: ChatPlan,
    queue_events: bool,
    limits: ChatLimits,
    now: fn() -> u64,
) -> Response<Body> {
    let rebuild = Chunks::new(&plan.model, &place.answer_id(), now());

    if plan.stream && queue_events && place.turn() != Turn::Start {
        let (sender, response) = sse_head();
        tokio::spawn(async move {
            let waited = tokio::select! {
                () = sender.closed() => Err(None),
                waited = wait_for_turn(&place, &limits, Some(&sender)) => waited,
            };
            match waited {
                Ok(()) => {}
                Err(None) => return,
                Err(Some(error)) => return send_error(&sender, &limits, &error).await,
            }
            let asked = tokio::select! {
                () = sender.closed() => return,
                asked = ask(&place, backend.as_ref(), backend.chat(plan.request), limits.start) => asked,
            };
            match asked {
                Ok(ChatAnswer::Stream(chunks)) => {
                    pump(sender, chunks, rebuild, limits, backend, place).await;
                }
                Ok(ChatAnswer::Whole(_)) => {
                    backend.report(WRONG_FORM);
                    send_error(&sender, &limits, &failed()).await;
                }
                Err(error) => send_error(&sender, &limits, &error).await,
            }
        });
        return response;
    }

    if let Err(error) = wait_for_turn(&place, &limits, None).await {
        return error_response(&error.unwrap_or_else(failed));
    }
    let within = if plan.stream {
        limits.start
    } else {
        limits.whole
    };
    let asked = ask(&place, backend.as_ref(), backend.chat(plan.request), within).await;
    match (asked, plan.stream) {
        (Err(error), _) => error_response(&error),
        (Ok(ChatAnswer::Stream(chunks)), true) => {
            let (sender, response) = sse_head();
            tokio::spawn(pump(sender, chunks, rebuild, limits, backend, place));
            response
        }
        (Ok(ChatAnswer::Whole(answer)), false) => {
            match completion(&answer, &plan.model, &place.answer_id(), now()) {
                Ok(answer) => json_response(&answer),
                Err(problem) => {
                    backend.report(&problem.to_string());
                    error_response(&failed())
                }
            }
        }
        (Ok(_), _) => {
            backend.report(WRONG_FORM);
            error_response(&failed())
        }
    }
}

const WRONG_FORM: &str =
    "the model server answered in the other form (whole or streamed) than the one asked for";
