//! The model server behind the host: a local server with an OpenAI-compatible
//! `/v1/chat/completions` and `/v1/embeddings`, such as llama.cpp's server or Ollama, on a loopback address.
//!
//! The host speaks plain HTTP to it, and only on this computer: a request to another
//! computer would leave unencrypted. The model ids of `models.json` are the names the
//! server knows its models by.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use oml_host::{Backend, BackendError, BackendFuture, ChatAnswer, EmbeddingsFuture};
use oml_proto::display::{clean, shorten};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How long the server has to accept a connection.
const CONNECT: Duration = Duration::from_secs(5);
/// The longest answer that is not streamed, and the longest line of a streamed one.
const MAX_ANSWER_BYTES: usize = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Upstream {
    addr: SocketAddr,
    /// Whether the text of the server's errors is shown to the person who runs the host.
    /// Off unless asked for: a server's error can repeat words of the request it refused.
    show_errors: bool,
}

/// What the host says about an answer that is an error: the status, and what the server
/// said about it only if that was asked for.
fn refusal(status: StatusCode, said: &[u8], show: bool) -> String {
    if show {
        let said = shorten(&clean(&String::from_utf8_lossy(said)), 300);
        format!("answered {status}: {said}")
    } else {
        format!("answered {status}")
    }
}

/// The same for an error object inside a streamed answer.
fn stream_error(error: &Value, show: bool) -> String {
    if show {
        let said = shorten(&clean(&error.to_string()), 300);
        format!("sent an error in the stream: {said}")
    } else {
        "sent an error in the stream".to_owned()
    }
}

/// Stops the task that moves bytes to and from the server. Dropping it closes the
/// connection, which is how these servers learn that a request was cancelled.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Upstream {
    /// From `http://127.0.0.1:8080` or `http://[::1]:11434`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let wrong = || {
            format!(
                "{text} is not a model server address: expected http://127.0.0.1:<port> or \
                 http://[::1]:<port>"
            )
        };
        let rest = text.strip_prefix("http://").ok_or_else(wrong)?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let addr: SocketAddr = rest.parse().map_err(|_| wrong())?;
        // A literal loopback address only: a name can resolve to another computer.
        if !addr.ip().is_loopback() {
            return Err(format!(
                "{text} is not on this computer: the host sends requests to a model server \
                 on a loopback address only"
            ));
        }
        Ok(Self {
            addr,
            show_errors: false,
        })
    }

    /// Also shows what the server says in its errors, which can hold words of a request.
    #[must_use]
    pub fn showing_errors(mut self, show: bool) -> Self {
        self.show_errors = show;
        self
    }

    async fn open(
        &self,
        path: &'static str,
        request: &Value,
    ) -> Result<(Incoming, AbortOnDrop), BackendError> {
        let unavailable = |what: String| BackendError::Unavailable(what);
        let stream = tokio::time::timeout(CONNECT, TcpStream::connect(self.addr))
            .await
            .map_err(|_| unavailable(format!("{} did not accept a connection", self.addr)))?
            .map_err(|e| unavailable(format!("{}: {e}", self.addr)))?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let request = Request::post(path)
            .header(header::HOST, self.addr.to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(request.to_string())))
            .map_err(|e| BackendError::Failed(e.to_string()))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|e| BackendError::Failed(e.to_string()))?;
        let status = response.status();
        let mut body = response.into_body();
        if status.is_success() {
            return Ok((body, driver));
        }
        let said = if self.show_errors {
            read(&mut body, 2048).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let problem = refusal(status, &said, self.show_errors);
        // A model the server doesn't have, or one it is still loading.
        Err(
            if status == StatusCode::NOT_FOUND || status == StatusCode::SERVICE_UNAVAILABLE {
                unavailable(problem)
            } else {
                BackendError::Failed(problem)
            },
        )
    }
}

/// Reads a body to its end, up to `most` bytes. `None` if it is longer or breaks off.
async fn read(body: &mut Incoming, most: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Some(data) = frame.ok()?.data_ref() {
            if bytes.len() + data.len() > most {
                return None;
            }
            bytes.extend_from_slice(data);
        }
    }
    Some(bytes)
}

/// A whole answer, as JSON.
async fn whole(mut body: Incoming) -> Result<Value, BackendError> {
    let bytes = read(&mut body, MAX_ANSWER_BYTES)
        .await
        .ok_or_else(|| BackendError::Failed("sent an answer that can't be read".into()))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| BackendError::Failed("sent an answer that is not JSON".into()))
}

/// The `data:` values of the complete lines in `buffer`, which are taken out of it.
fn data_lines(buffer: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
        let line: Vec<u8> = buffer.drain(..=end).collect();
        if let Some(data) = line.trim_ascii().strip_prefix(b"data:") {
            found.push(data.trim_ascii().to_vec());
        }
    }
    found
}

/// Passes the chunks of a streamed answer on, until its end mark or until nobody listens.
async fn pass_on(
    mut body: Incoming,
    chunks: mpsc::Sender<Result<Value, BackendError>>,
    _driver: AbortOnDrop,
    show_errors: bool,
) {
    let failed = |what: &str| Err(BackendError::Failed(what.to_owned()));
    let mut buffer = Vec::new();
    loop {
        let frame = tokio::select! {
            // Cancelled: returning drops the body and the connection.
            () = chunks.closed() => return,
            frame = body.frame() => frame,
        };
        let data = match frame {
            None => {
                let _ = chunks
                    .send(failed("the stream ended before its end mark"))
                    .await;
                return;
            }
            Some(Err(e)) => {
                let _ = chunks.send(Err(BackendError::Failed(e.to_string()))).await;
                return;
            }
            Some(Ok(frame)) => frame.into_data().unwrap_or_default(),
        };
        buffer.extend_from_slice(&data);
        for line in data_lines(&mut buffer) {
            if line == b"[DONE]" {
                return;
            }
            let chunk = match serde_json::from_slice::<Value>(&line) {
                Ok(chunk) if chunk.get("error").is_none() && chunk.is_object() => Ok(chunk),
                Ok(error) => Err(BackendError::Failed(stream_error(&error, show_errors))),
                Err(_) => failed("sent a chunk that is not JSON"),
            };
            let stop = chunk.is_err();
            if chunks.send(chunk).await.is_err() || stop {
                return;
            }
        }
        if buffer.len() > MAX_LINE_BYTES {
            let _ = chunks.send(failed("sent a line that is too long")).await;
            return;
        }
    }
}

impl Backend for Upstream {
    fn chat(&self, request: Value) -> BackendFuture<'_> {
        Box::pin(async move {
            let (body, driver) = self.open("/v1/chat/completions", &request).await?;
            if request["stream"] == Value::Bool(true) {
                let (sender, receiver) = mpsc::channel(16);
                tokio::spawn(pass_on(body, sender, driver, self.show_errors));
                return Ok(ChatAnswer::Stream(receiver));
            }
            whole(body).await.map(ChatAnswer::Whole)
        })
    }

    fn embeddings(&self, request: Value) -> EmbeddingsFuture<'_> {
        Box::pin(async move {
            let (body, _driver) = self.open("/v1/embeddings", &request).await?;
            whole(body).await
        })
    }

    fn report(&self, problem: &str) {
        eprintln!("model server {}: {}", self.addr, clean(problem));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_loopback_address_is_a_model_server() {
        assert!(Upstream::parse("http://127.0.0.1:8080").is_ok());
        assert!(Upstream::parse("http://[::1]:11434/").is_ok());
        for other in [
            "http://192.168.1.5:8080",
            "http://0.0.0.0:8080",
            "http://localhost:8080",
            "https://127.0.0.1:8080",
            "http://127.0.0.1:8080/v1",
            "http://user@127.0.0.1:8080",
            "127.0.0.1:8080",
        ] {
            assert!(Upstream::parse(other).is_err(), "{other}");
        }
    }

    #[test]
    fn what_the_server_says_in_an_error_is_shown_only_when_asked_for() {
        let said = br#"{"error":{"message":"can't parse: my secret plan"}}"#;
        let quiet = refusal(StatusCode::BAD_REQUEST, said, false);
        assert_eq!(quiet, "answered 400 Bad Request");
        assert!(refusal(StatusCode::BAD_REQUEST, said, true).contains("my secret plan"));

        let error = serde_json::json!({ "error": { "message": "bad token near: my secret plan" } });
        assert_eq!(stream_error(&error, false), "sent an error in the stream");
        assert!(stream_error(&error, true).contains("my secret plan"));
        assert!(
            !Upstream::parse("http://127.0.0.1:8080")
                .unwrap()
                .show_errors
        );
    }

    #[test]
    fn data_lines_are_taken_whole_and_the_rest_waits() {
        let mut buffer = b": note\r\ndata: {\"a\":1}\r\n\r\ndata:[DONE]\n\ndata: {\"b\"".to_vec();
        let lines = data_lines(&mut buffer);
        assert_eq!(lines, vec![b"{\"a\":1}".to_vec(), b"[DONE]".to_vec()]);
        assert_eq!(buffer, b"data: {\"b\"");
    }
}
