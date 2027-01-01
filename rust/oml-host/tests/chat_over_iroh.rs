//! Chat over iroh on loopback, with the client crate as the app and a model server made up
//! for the test: whole and streamed answers, cancelling, the queue, the app's limits, and
//! what happens when the model server fails or goes quiet.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use http::Method;
use oml_client::{ChatEvent, Client, ClientError, HostConnection};
use oml_host::{
    Backend, BackendError, BackendFuture, ChatAnswer, ChatLimits, EmbeddingsFuture, Grant,
    GrantCapability, Host, HostConfig, Limits, Model, Saved, ServeLimits, Server,
};
use oml_proto::error::ErrorType;
use oml_transport::Role;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A model server for the test. It answers with the words of `SAYS`, one chunk each.
#[derive(Default)]
struct Fake {
    /// The requests it got.
    asked: Mutex<Vec<Value>>,
    /// While set, an answer waits here before it begins.
    gate: Mutex<Option<Arc<Notify>>>,
    /// A pause before each chunk after the first.
    between: Mutex<Duration>,
    fail: Mutex<Option<BackendError>>,
    /// Streams the app dropped before their end.
    cancelled: Arc<AtomicUsize>,
    /// Never sends a second chunk.
    stall: AtomicBool,
    /// Requests that were dropped while they waited at the gate.
    dropped: Arc<AtomicUsize>,
}

/// Counts a request that is dropped before it is answered.
struct Asked(Arc<AtomicUsize>, bool);

impl Drop for Asked {
    fn drop(&mut self) {
        if !self.1 {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Fake {
    async fn wait_at_the_gate(&self) {
        let gate = self.gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            let mut asked = Asked(self.dropped.clone(), false);
            gate.notified().await;
            asked.1 = true;
        }
    }
}

const SAYS: [&str; 3] = ["Hello", " there", "."];

impl Backend for Fake {
    fn embeddings(&self, request: Value) -> EmbeddingsFuture<'_> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(request);
            self.wait_at_the_gate().await;
            Ok(
                json!({ "data": [{ "index": 0, "embedding": [0.25, 0.5, 1.0] }],
                "model": "/home/someone/models/embed.gguf",
                "usage": { "prompt_tokens": 2, "total_tokens": 2 } }),
            )
        })
    }

    fn chat(&self, request: Value) -> BackendFuture<'_> {
        Box::pin(async move {
            self.asked.lock().unwrap().push(request.clone());
            self.wait_at_the_gate().await;
            if let Some(error) = self.fail.lock().unwrap().clone() {
                return Err(error);
            }
            let usage = json!({ "prompt_tokens": 4, "completion_tokens": 3, "total_tokens": 7 });
            if request["stream"] != true {
                return Ok(ChatAnswer::Whole(json!({
                    "id": "from-the-server", "object": "chat.completion", "created": 1,
                    "model": "/home/someone/models/file.gguf", "system_fingerprint": "secret",
                    "choices": [{ "index": 0, "finish_reason": "stop",
                        "message": { "role": "assistant", "content": SAYS.concat() } }],
                    "usage": usage,
                })));
            }
            let (tx, rx) = mpsc::channel(1);
            let between = *self.between.lock().unwrap();
            let stall = self.stall.load(Ordering::Relaxed);
            let with_usage = request["stream_options"]["include_usage"] == true;
            let cancelled = self.cancelled.clone();
            tokio::spawn(async move {
                let chunk = |delta: Value, finish: Value| {
                    json!({ "id": "from-the-server", "object": "chat.completion.chunk",
                        "created": 1, "model": "/home/someone/models/file.gguf",
                        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
                };
                for (index, word) in SAYS.iter().enumerate() {
                    if index > 0 {
                        if stall {
                            tx.closed().await;
                            cancelled.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                        tokio::select! {
                            () = tokio::time::sleep(between) => {}
                            () = tx.closed() => {
                                cancelled.fetch_add(1, Ordering::Relaxed);
                                return;
                            }
                        }
                    }
                    let delta = json!({ "role": "assistant", "content": word });
                    if tx.send(Ok(chunk(delta, Value::Null))).await.is_err() {
                        cancelled.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                }
                let _ = tx.send(Ok(chunk(json!({}), json!("stop")))).await;
                if with_usage {
                    let _ = tx
                        .send(Ok(
                            json!({ "id": "from-the-server", "choices": [], "usage": usage }),
                        ))
                        .await;
                }
            });
            Ok(ChatAnswer::Stream(rx))
        })
    }
}

struct Running {
    host: Arc<Host>,
    server: Server,
    addrs: Vec<SocketAddr>,
    fake: Arc<Fake>,
    host_id: oml_proto::EndpointId,
}

fn grant_for(client: &Client, limits: Limits) -> Grant {
    Grant {
        grant_id: "g".into(),
        app_id: client.id().to_string(),
        manifest: json!({ "oml": "0.1", "app": { "name": "Test App" }, "purpose": "Tests.",
            "capabilities": [{ "id": "writer", "type": "chat", "purpose": "Writes." },
                { "id": "search", "type": "embeddings", "purpose": "Searches." }] }),
        capabilities: vec![
            GrantCapability {
                id: "writer".into(),
                kind: "chat".into(),
                models: vec!["small".into()],
            },
            GrantCapability {
                id: "search".into(),
                kind: "embeddings".into(),
                models: vec!["embed".into()],
            },
        ],
        limits,
        created_at: now(),
        expires_at: None,
    }
}

/// A host that serves chat, with grants for `apps` already there.
async fn start(limits: ServeLimits, slots: usize, grants: Vec<Grant>) -> Running {
    let key = oml_transport::generate_key();
    let endpoint = oml_transport::bind(Role::Host, &key, &["127.0.0.1:0".parse().unwrap()])
        .await
        .unwrap();
    let addrs = endpoint.bound_sockets();
    let models: Vec<Model> = serde_json::from_value(json!([{ "id": "small", "type": "chat" },
            { "id": "embed", "type": "embeddings" }]))
    .unwrap();
    let host_id = oml_transport::id_of(&endpoint);
    let config = HostConfig {
        host_id,
        name: "Test Host".into(),
        implementation_name: "oml-host tests".into(),
        implementation_version: "0".into(),
        models,
        max_request_bytes: 64 * 1024,
        serves_chat: true,
        chat_slots: slots,
    };
    let saved = Saved {
        grants,
        ended: vec![],
    };
    let host = Arc::new(Host::new(config, saved).unwrap());
    let fake = Arc::new(Fake::default());
    let server = Server::start(host.clone(), endpoint, limits, Some(fake.clone()), || {});
    Running {
        host,
        server,
        addrs,
        fake,
        host_id,
    }
}

async fn new_client() -> Client {
    Client::new(&oml_client::generate_key()).await.unwrap()
}

fn ask() -> Value {
    json!({ "model": "writer", "messages": [{ "role": "user", "content": "Say hello." }] })
}

async fn connect(running: &Running, client: &Client) -> HostConnection {
    client
        .connect(&running.host_id, &running.addrs)
        .await
        .unwrap()
}

/// Reads a stream to its end: the text, the last usage, and how much queue feedback came.
async fn read(stream: &mut oml_client::ChatStream) -> Result<(String, Value, usize), ClientError> {
    let (mut text, mut usage, mut feedback) = (String::new(), Value::Null, 0);
    while let Some(event) = stream.next().await? {
        match event {
            ChatEvent::Queue(fields) => {
                assert!(fields["position"].is_u64(), "{fields}");
                assert!(fields.get("estimated_wait_ms").is_some(), "{fields}");
                feedback += 1;
            }
            ChatEvent::Chunk(chunk) => {
                assert_eq!(chunk["model"], "small");
                assert_eq!(chunk["object"], "chat.completion.chunk");
                assert!(chunk.get("system_fingerprint").is_none());
                if let Some(piece) = chunk["choices"][0]["delta"]["content"].as_str() {
                    text.push_str(piece);
                }
                if !chunk["usage"].is_null() {
                    usage = chunk["usage"].clone();
                }
            }
        }
    }
    Ok((text, usage, feedback))
}

fn kind(error: &ClientError) -> Option<ErrorType> {
    match error {
        ClientError::Api(error) => Some(error.kind),
        _ => None,
    }
}

async fn queue(connection: &HostConnection) -> Value {
    connection
        .call(Method::GET, "/oml/v0/queue", None)
        .await
        .unwrap()
        .json
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_chats_whole_and_streamed() {
    let client = new_client().await;
    let running = start(
        ServeLimits::default(),
        1,
        vec![grant_for(&client, Limits::default())],
    )
    .await;
    let connection = connect(&running, &client).await;
    let info = connection
        .call(Method::GET, "/oml/v0/host", None)
        .await
        .unwrap();
    assert_eq!(info.json["profiles"], json!(["core", "chat"]));

    // Whole: the model id that ran, and nothing the model server added.
    let mut request = ask();
    request["user"] = json!("someone");
    let whole = connection
        .call(Method::POST, "/v1/chat/completions", Some(&request))
        .await
        .unwrap()
        .json;
    assert_eq!(whole["model"], "small");
    // The id is the host's own, not the model server's.
    assert!(
        whole["id"].as_str().unwrap().starts_with("chatcmpl-"),
        "{whole}"
    );
    assert_ne!(whole["id"], "from-the-server");
    assert_eq!(whole["choices"][0]["message"]["content"], "Hello there.");
    assert_eq!(whole["usage"]["total_tokens"], 7);
    assert!(!whole.to_string().contains("someone"), "{whole}");
    assert!(whole.get("system_fingerprint").is_none());
    // The model server got the model id, and not the field the host ignores.
    let asked = running.fake.asked.lock().unwrap()[0].clone();
    assert_eq!(asked["model"], "small");
    assert!(asked.get("user").is_none());

    // Streamed, with usage.
    let mut request = ask();
    request["stream_options"] = json!({ "include_usage": true });
    let mut stream = connection.chat_stream(&request, None).await.unwrap();
    let (text, usage, feedback) = read(&mut stream).await.unwrap();
    assert_eq!(text, "Hello there.");
    assert_eq!(usage["total_tokens"], 7);
    assert_eq!(feedback, 0);

    // Embeddings, under the capability for them.
    let texts = json!({ "model": "search", "input": "hello", "dimensions": 3 });
    let embedded = connection
        .call(Method::POST, "/v1/embeddings", Some(&texts))
        .await
        .unwrap()
        .json;
    assert_eq!(embedded["model"], "embed");
    assert_eq!(embedded["data"][0]["embedding"], json!([0.25, 0.5, 1.0]));
    let sized = json!({ "model": "search", "input": "hello", "dimensions": 4 });
    let error = connection
        .call(Method::POST, "/v1/embeddings", Some(&sized))
        .await
        .unwrap_err();
    assert_eq!(
        kind(&error),
        Some(ErrorType::UnsupportedParameter),
        "{error:?}"
    );

    // A request the grant doesn't cover never reaches the model server.
    let asked_before = running.fake.asked.lock().unwrap().len();
    let mut outside = ask();
    outside["model"] = json!("another-model");
    let error = connection
        .call(Method::POST, "/v1/chat/completions", Some(&outside))
        .await
        .unwrap_err();
    assert_eq!(kind(&error), Some(ErrorType::OutsideGrant), "{error:?}");
    assert_eq!(running.fake.asked.lock().unwrap().len(), asked_before);
    assert_eq!(queue(&connection).await["items"], json!([]));

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_stream_cancels_the_work() {
    let client = new_client().await;
    let running = start(
        ServeLimits::default(),
        1,
        vec![grant_for(&client, Limits::default())],
    )
    .await;
    *running.fake.between.lock().unwrap() = Duration::from_secs(30);
    let connection = connect(&running, &client).await;
    let mut stream = connection.chat_stream(&ask(), None).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Some(ChatEvent::Chunk(_))
    ));
    assert_eq!(
        queue(&connection).await["items"].as_array().unwrap().len(),
        1
    );
    drop(stream);

    // The model server is told, and the place in the queue is free again.
    let started = Instant::now();
    while running.fake.cancelled.load(Ordering::Relaxed) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the work was not cancelled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while queue(&connection).await["items"] != json!([]) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the place was not given back"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(queue(&connection).await["host_state"], "idle");

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_request_waits_its_turn_with_feedback_or_is_told_the_queue_is_busy() {
    let client = new_client().await;
    let running = start(
        ServeLimits::default(),
        1,
        vec![grant_for(
            &client,
            Limits {
                max_concurrent_requests: 3,
                ..Limits::default()
            },
        )],
    )
    .await;
    let gate = Arc::new(Notify::new());
    *running.fake.gate.lock().unwrap() = Some(gate.clone());
    let connection = Arc::new(connect(&running, &client).await);

    // The first request runs, and the model server holds it.
    let first = {
        let connection = connection.clone();
        tokio::spawn(async move {
            connection
                .call(Method::POST, "/v1/chat/completions", Some(&ask()))
                .await
        })
    };
    let started = Instant::now();
    while running.fake.asked.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // With a longest wait, and no estimate on the host: refused at once (05 §5.1).
    let asked_at = Instant::now();
    let error = connection
        .chat_stream(&ask(), Some(Duration::from_secs(1)))
        .await
        .err()
        .expect("queue_busy");
    assert!(asked_at.elapsed() < Duration::from_secs(2));
    let ClientError::Api(busy) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(busy.kind, ErrorType::QueueBusy);
    assert_eq!(busy.oml["position"], 1);
    assert!(busy.oml["estimated_wait_ms"].is_null());

    // Without one it waits, and is told its place while it does.
    let mut waiting = connection.chat_stream(&ask(), None).await.unwrap();
    let event = waiting.next().await.unwrap();
    assert_eq!(
        event,
        Some(ChatEvent::Queue(
            json!({ "position": 1, "estimated_wait_ms": null })
        ))
    );
    let seen = queue(&connection).await;
    assert_eq!(seen["host_state"], "busy");
    let items = seen["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{seen}");
    assert_eq!(items[1]["position"], 1);
    assert!(items[1]["estimated_wait_ms"].is_null() && items[1]["basis"].is_null());
    let capabilities = connection
        .call(Method::GET, "/oml/v0/capabilities", None)
        .await
        .unwrap();
    assert_eq!(capabilities.json["capabilities"][0]["status"], "busy");
    // The model server has not seen the second request yet.
    assert_eq!(running.fake.asked.lock().unwrap().len(), 1);

    // The first one ends; the second runs.
    *running.fake.gate.lock().unwrap() = None;
    gate.notify_waiters();
    assert_eq!(first.await.unwrap().unwrap().json["model"], "small");
    let (text, _, _) = read(&mut waiting).await.unwrap();
    assert_eq!(text, "Hello there.");
    assert_eq!(queue(&connection).await["items"], json!([]));

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_apps_limits_are_enforced() {
    let client = new_client().await;
    let limits = Limits {
        requests_per_minute: 3,
        max_concurrent_requests: 1,
        ..Limits::default()
    };
    let running = start(ServeLimits::default(), 4, vec![grant_for(&client, limits)]).await;
    let connection = Arc::new(connect(&running, &client).await);

    // One at a time: a second request while the first runs is refused.
    let gate = Arc::new(Notify::new());
    *running.fake.gate.lock().unwrap() = Some(gate.clone());
    let first = {
        let connection = connection.clone();
        tokio::spawn(async move {
            connection
                .call(Method::POST, "/v1/chat/completions", Some(&ask()))
                .await
        })
    };
    let started = Instant::now();
    while running.fake.asked.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let error = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask()))
        .await
        .unwrap_err();
    let ClientError::Api(limited) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(limited.kind, ErrorType::RateLimited);
    assert_eq!(limited.oml["limit"], "max_concurrent_requests");
    *running.fake.gate.lock().unwrap() = None;
    gate.notify_waiters();
    first.await.unwrap().unwrap();

    // Three a minute: the refused one did not count, so two more pass and the next doesn't.
    for _ in 0..2 {
        connection
            .call(Method::POST, "/v1/chat/completions", Some(&ask()))
            .await
            .unwrap();
    }
    let error = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask()))
        .await
        .unwrap_err();
    let ClientError::Api(limited) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(limited.kind, ErrorType::RateLimited);
    assert_eq!(limited.oml["limit"], "requests_per_minute");
    let retry = limited.oml["retry_after_ms"].as_u64().unwrap();
    assert!((1000..=60_000).contains(&retry), "{retry}");

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_or_silent_model_server_is_an_error_that_says_nothing_of_it() {
    let client = new_client().await;
    let serve = ServeLimits {
        // A chat goes on past the limit on one request.
        request: Duration::from_millis(300),
        chat: ChatLimits {
            idle: Duration::from_millis(400),
            ..ChatLimits::default()
        },
        ..ServeLimits::default()
    };
    let running = start(serve, 1, vec![grant_for(&client, Limits::default())]).await;
    let connection = connect(&running, &client).await;

    // A slow answer, longer than the limit on one request, still arrives.
    *running.fake.between.lock().unwrap() = Duration::from_millis(250);
    let mut stream = connection.chat_stream(&ask(), None).await.unwrap();
    assert_eq!(read(&mut stream).await.unwrap().0, "Hello there.");
    *running.fake.between.lock().unwrap() = Duration::ZERO;

    // The model server can't be reached: `model_unavailable`, with a reason.
    let secret = "connection refused at /home/someone/.cache/model.sock";
    *running.fake.fail.lock().unwrap() = Some(BackendError::Unavailable(secret.into()));
    let error = connection
        .call(Method::POST, "/v1/chat/completions", Some(&ask()))
        .await
        .unwrap_err();
    let ClientError::Api(unavailable) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(unavailable.kind, ErrorType::ModelUnavailable);
    assert!(unavailable.oml["reason"].is_string());
    assert!(!format!("{unavailable:?}").contains("someone"));
    // It answers nonsense: `internal`.
    *running.fake.fail.lock().unwrap() = Some(BackendError::Failed(secret.into()));
    let error = connection.chat_stream(&ask(), None).await.err().unwrap();
    assert_eq!(kind(&error), Some(ErrorType::Internal), "{error:?}");
    assert!(!format!("{error:?}").contains("someone"));
    *running.fake.fail.lock().unwrap() = None;

    // It goes quiet in the middle of an answer: the stream ends with an error after the
    // idle time, the work is cancelled, and the place is free.
    running.fake.stall.store(true, Ordering::Relaxed);
    let mut stream = connection.chat_stream(&ask(), None).await.unwrap();
    let started = Instant::now();
    let error = read(&mut stream).await.unwrap_err();
    assert_eq!(kind(&error), Some(ErrorType::ModelUnavailable), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let started = Instant::now();
    while running.fake.cancelled.load(Ordering::Relaxed) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the work was not cancelled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(queue(&connection).await["items"], json!([]));

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_request_does_not_run_after_its_grant_ran_out() {
    let client = new_client().await;
    let mut grant = grant_for(
        &client,
        Limits {
            max_concurrent_requests: 2,
            ..Limits::default()
        },
    );
    grant.expires_at = Some(now() + 2);
    let running = start(ServeLimits::default(), 1, vec![grant]).await;
    let gate = Arc::new(Notify::new());
    *running.fake.gate.lock().unwrap() = Some(gate.clone());
    let connection = Arc::new(connect(&running, &client).await);
    let first = {
        let connection = connection.clone();
        tokio::spawn(async move {
            connection
                .call(Method::POST, "/v1/chat/completions", Some(&ask()))
                .await
        })
    };
    let started = Instant::now();
    while running.fake.asked.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut waiting = connection.chat_stream(&ask(), None).await.unwrap();

    // The grant runs out while one request runs and one waits: neither is answered, and
    // the one that waited never reaches the model server.
    let ended = read(&mut waiting).await;
    assert!(ended.is_err(), "{ended:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(first.await.unwrap().is_err());
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(running.fake.asked.lock().unwrap().len(), 1);

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_request_ends_when_its_grant_does() {
    let client = new_client().await;
    let running = start(
        ServeLimits::default(),
        1,
        vec![grant_for(
            &client,
            Limits {
                max_concurrent_requests: 2,
                ..Limits::default()
            },
        )],
    )
    .await;
    let gate = Arc::new(Notify::new());
    *running.fake.gate.lock().unwrap() = Some(gate.clone());
    let connection = Arc::new(connect(&running, &client).await);
    let _first = {
        let connection = connection.clone();
        tokio::spawn(async move {
            connection
                .call(Method::POST, "/v1/chat/completions", Some(&ask()))
                .await
        })
    };
    let started = Instant::now();
    while running.fake.asked.lock().unwrap().is_empty() {
        assert!(started.elapsed() < Duration::from_secs(5));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut waiting = connection.chat_stream(&ask(), None).await.unwrap();
    assert!(matches!(
        waiting.next().await.unwrap(),
        Some(ChatEvent::Queue(_))
    ));

    // The user revokes the app: its waiting request ends, and nothing new of it reaches
    // the model server.
    assert!(running.host.revoke(&client.id(), now()));
    running.server.close_app(&client.id());
    let ended = read(&mut waiting).await;
    assert!(ended.is_err(), "{ended:?}");
    gate.notify_waiters();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(running.fake.asked.lock().unwrap().len(), 1);

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_is_not_streamed_is_dropped_when_the_app_goes() {
    let watcher = new_client().await;
    let embed = json!({ "model": "search", "input": "hello" });
    // The app gives up one call, or goes away altogether.
    for (path, body, closes) in [
        ("/v1/chat/completions", ask(), false),
        ("/v1/embeddings", embed.clone(), false),
        ("/v1/chat/completions", ask(), true),
        ("/v1/embeddings", embed, true),
    ] {
        let client = new_client().await;
        let grants = vec![
            grant_for(&client, Limits::default()),
            grant_for(&watcher, Limits::default()),
        ];
        let running = start(ServeLimits::default(), 1, grants).await;
        *running.fake.gate.lock().unwrap() = Some(Arc::new(Notify::new()));
        let connection = Arc::new(connect(&running, &client).await);
        let call = {
            let connection = connection.clone();
            tokio::spawn(async move { connection.call(Method::POST, path, Some(&body)).await })
        };
        let started = Instant::now();
        while running.fake.asked.lock().unwrap().is_empty() {
            assert!(started.elapsed() < Duration::from_secs(5));
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let watching = connect(&running, &watcher).await;
        assert_eq!(queue(&watching).await["host_state"], "busy");
        if closes {
            client.close().await;
        } else {
            call.abort();
        }

        // The model server is told, and the place is free for the next app.
        let started = Instant::now();
        while running.fake.dropped.load(Ordering::Relaxed) == 0
            || queue(&watching).await["host_state"] != "idle"
        {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{path}, closes {closes}: the work went on"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !closes {
            client.close().await;
        }
        running.server.shutdown().await;
    }
    watcher.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn revoking_an_app_ends_its_running_stream_and_the_work() {
    let client = new_client().await;
    let running = start(
        ServeLimits::default(),
        1,
        vec![grant_for(&client, Limits::default())],
    )
    .await;
    *running.fake.between.lock().unwrap() = Duration::from_secs(30);
    let connection = connect(&running, &client).await;
    let mut stream = connection.chat_stream(&ask(), None).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap(),
        Some(ChatEvent::Chunk(_))
    ));

    assert!(running.host.revoke(&client.id(), now()));
    running.server.close_app(&client.id());
    let ended = read(&mut stream).await;
    assert!(ended.is_err(), "{ended:?}");
    let started = Instant::now();
    while running.fake.cancelled.load(Ordering::Relaxed) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the work was not cancelled"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client.close().await;
    running.server.shutdown().await;
}
