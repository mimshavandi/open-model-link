//! The `oml-ref-host` program with `--upstream`: an app chats through it with a model
//! server made up for the test, which speaks as the OpenAI-compatible servers do.

use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use oml_client::{ChatEvent, Client, ClientError};
use oml_host::{Grant, GrantCapability, Limits, Saved};
use oml_proto::error::ErrorType;
use oml_transport::Body;
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// What the made-up model server saw.
#[derive(Default)]
struct Seen {
    requests: Mutex<Vec<(String, Value)>>,
    /// Streams whose reader went away before the end.
    cancelled: AtomicUsize,
}

fn json_answer(status: StatusCode, body: &Value) -> Response<Body> {
    let mut response = Response::new(Body::full(Bytes::from(body.to_string())));
    *response.status_mut() = status;
    response
}

/// Answers as a model server does. What it does depends on the last message: `fail` is a
/// server error that names a file, `missing` a model it doesn't have, `slow` an answer that
/// stops after its first chunk.
async fn model_server(seen: Arc<Seen>, request: Request<Incoming>) -> Response<Body> {
    let path = request.uri().path().to_owned();
    let bytes = request.into_body().collect().await.unwrap().to_bytes();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    seen.requests
        .lock()
        .unwrap()
        .push((path.clone(), body.clone()));
    if path == "/v1/embeddings" {
        return json_answer(
            StatusCode::OK,
            &json!({ "object": "list", "model": "embed-file.gguf",
                "data": [{ "object": "embedding", "index": 0, "embedding": [0.5, 0.25] }],
                "usage": { "prompt_tokens": 1, "total_tokens": 1 } }),
        );
    }
    let last = body["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default()
        .to_owned();
    match last.as_str() {
        "fail" => {
            let error = json!({ "error": { "message": "can't read /home/someone/model.gguf" } });
            return json_answer(StatusCode::INTERNAL_SERVER_ERROR, &error);
        }
        "missing" => {
            let error = json!({ "error": { "message": "model 'small' not found" } });
            return json_answer(StatusCode::NOT_FOUND, &error);
        }
        _ => {}
    }
    let usage = json!({ "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5 });
    if body["stream"] != true {
        return json_answer(
            StatusCode::OK,
            &json!({ "id": "chatcmpl-1", "object": "chat.completion", "created": 1,
                "model": "file.gguf", "timings": { "prompt_ms": 1.5 },
                "choices": [{ "index": 0, "finish_reason": "stop",
                    "message": { "role": "assistant", "content": "Hello there." } }],
                "usage": usage }),
        );
    }
    let (sender, stream) = Body::channel();
    tokio::spawn(async move {
        let chunk = |delta: Value, finish: Value| {
            let chunk = json!({ "id": "chatcmpl-1", "object": "chat.completion.chunk",
                "created": 1, "model": "file.gguf", "timings": { "prompt_ms": 1.5 },
                "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] });
            format!("data: {chunk}\n\n")
        };
        let first = chunk(
            json!({ "role": "assistant", "content": "Hello" }),
            Value::Null,
        );
        if !sender.send(first).await {
            return;
        }
        if last == "slow" {
            sender.closed().await;
            seen.cancelled.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let rest = [
            chunk(json!({ "content": " there." }), Value::Null),
            chunk(json!({}), json!("stop")),
            format!(
                "data: {}\n\n",
                json!({ "id": "chatcmpl-1", "choices": [], "usage": usage })
            ),
            "data: [DONE]\n\n".to_owned(),
        ];
        for piece in rest {
            if !sender.send(piece).await {
                return;
            }
        }
    });
    let mut response = Response::new(stream);
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("text/event-stream"),
    );
    response
}

async fn start_model_server(seen: Arc<Seen>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(|request| {
                    let seen = seen.clone();
                    async move { Ok::<_, std::convert::Infallible>(model_server(seen, request).await) }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    addr
}

/// A state folder with the models and a grant for `app`, as if it had paired.
fn state_for(test: &str, app: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("oml-ref-host-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&folder).unwrap();
    let models =
        json!([{ "id": "small", "type": "chat" }, { "id": "embed", "type": "embeddings" }]);
    std::fs::write(folder.join("models.json"), models.to_string()).unwrap();
    let capability = |id: &str, kind: &str, model: &str| GrantCapability {
        id: id.into(),
        kind: kind.into(),
        models: vec![model.into()],
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let saved = Saved {
        grants: vec![Grant {
            grant_id: "g1".into(),
            app_id: app.to_owned(),
            manifest: json!({ "oml": "0.1", "app": { "name": "Test App" }, "purpose": "Tests.",
                "capabilities": [{ "id": "writer", "type": "chat", "purpose": "Writes." },
                    { "id": "search", "type": "embeddings", "purpose": "Searches." }] }),
            capabilities: vec![
                capability("writer", "chat", "small"),
                capability("search", "embeddings", "embed"),
            ],
            limits: Limits::default(),
            created_at: now,
            expires_at: None,
        }],
        ended: vec![],
    };
    std::fs::write(
        folder.join("grants.json"),
        serde_json::to_string(&saved).unwrap(),
    )
    .unwrap();
    folder
}

fn kind(error: &ClientError) -> Option<ErrorType> {
    match error {
        ClientError::Api(error) => Some(error.kind),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_chats_through_the_reference_host_with_a_model_server() {
    let seen = Arc::new(Seen::default());
    let upstream = start_model_server(seen.clone()).await;
    let client = Client::new(&oml_client::generate_key()).await.unwrap();
    let state = state_for("chat", &client.id().to_string());

    let mut child = Command::new(env!("CARGO_BIN_EXE_oml-ref-host"))
        .args(["run", "--listen", "127.0.0.1:0", "--upstream"])
        .arg(format!("http://{upstream}"))
        .arg("--state")
        .arg(&state)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut after = |start: &str| loop {
        let line = lines.next().expect("the host stopped").unwrap();
        if let Some(rest) = line.strip_prefix(start) {
            break rest.to_owned();
        }
    };
    let host_id = after("Host id: ").parse().unwrap();
    let addr: SocketAddr = after("Listening on ").parse().unwrap();
    let connection = client.connect(&host_id, &[addr]).await.unwrap();
    let ask = |content: &str| {
        json!({ "model": "writer", "user": "someone",
        "messages": [{ "role": "developer", "content": "Be brief." },
            { "role": "user", "content": content }] })
    };

    let info = connection
        .call(Method::GET, "/oml/v0/host", None)
        .await
        .unwrap();
    assert_eq!(info.json["profiles"], json!(["core", "chat"]));

    // Whole: the app sees the model id, and none of what the server added.
    let whole = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask("hi")))
        .await
        .unwrap()
        .json;
    assert_eq!(whole["model"], "small");
    assert_eq!(whole["choices"][0]["message"]["content"], "Hello there.");
    assert!(whole.get("timings").is_none(), "{whole}");
    // The server got the model id as its model's name, system for developer, and no `user`.
    let (path, sent) = seen.requests.lock().unwrap()[0].clone();
    assert_eq!(path, "/v1/chat/completions");
    assert_eq!(sent["model"], "small");
    assert_eq!(sent["messages"][0]["role"], "system");
    assert!(sent.get("user").is_none());

    // Streamed, with usage in the last chunk.
    let mut request = ask("hi");
    request["stream_options"] = json!({ "include_usage": true });
    let mut stream = connection.chat_stream(&request, None).await.unwrap();
    let (mut text, mut usage) = (String::new(), Value::Null);
    while let Some(event) = stream.next().await.unwrap() {
        let ChatEvent::Chunk(chunk) = event else {
            panic!("nothing was waiting")
        };
        assert_eq!(chunk["model"], "small");
        assert!(chunk.get("timings").is_none());
        text.push_str(
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .unwrap_or(""),
        );
        if !chunk["usage"].is_null() {
            usage = chunk["usage"].clone();
        }
    }
    assert_eq!(text, "Hello there.");
    assert_eq!(usage["total_tokens"], 5);

    // Embeddings go to the server's embeddings path.
    let embedded = connection
        .call(
            Method::POST,
            "/v1/embeddings",
            Some(&json!({ "model": "search", "input": "hello" })),
        )
        .await
        .unwrap()
        .json;
    assert_eq!(embedded["model"], "embed");
    assert_eq!(embedded["data"][0]["embedding"], json!([0.5, 0.25]));
    let (path, sent) = seen.requests.lock().unwrap().last().unwrap().clone();
    assert_eq!(path, "/v1/embeddings");
    assert_eq!(sent["model"], "embed");

    // The server's errors: the app learns the kind and nothing the server said.
    let error = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask("fail")))
        .await
        .unwrap_err();
    assert_eq!(kind(&error), Some(ErrorType::Internal), "{error:?}");
    assert!(!format!("{error:?}").contains("someone"), "{error:?}");
    let error = connection
        .chat_stream(&ask("missing"), None)
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), Some(ErrorType::ModelUnavailable), "{error:?}");

    // Dropping a stream cancels the work on the server.
    let mut stream = connection.chat_stream(&ask("slow"), None).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Some(ChatEvent::Chunk(_))
    ));
    drop(stream);
    let started = Instant::now();
    while seen.cancelled.load(Ordering::Relaxed) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the server was not told"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // And the host is free for the next request.
    let again = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask("hi")))
        .await
        .unwrap();
    assert_eq!(again.json["model"], "small");

    client.close().await;
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "quit").unwrap();
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    // The person who runs the host is told the status, and not what the server said: its
    // words can hold text of the request.
    let told = String::from_utf8_lossy(&out.stderr);
    assert!(told.contains("answered 500"), "{told}");
    assert!(!told.contains("model.gguf"), "{told}");
    assert!(told.contains("answered 404"), "{told}");
    let _ = std::fs::remove_dir_all(&state);
}
