//! The client against a scripted host over iroh on loopback: pairing with a real proof check,
//! polling, a streamed chat with queue feedback, a cut-off stream and an error answer.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use oml_client::{
    ChatEvent, Client, ClientError, PairingState, Pending, Timeouts, needs_pairing_again,
};
use oml_proto::EndpointId;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use oml_proto::pairing::{CheckPhrase, verify_proof};
use oml_transport::{Body, Endpoint, RequestBody, Role, bind, id_of, remote_id, serve};
use serde_json::{Value, json};

/// The offers in these tests expire then, ten minutes after `NOW`.
const OFFER_EXPIRY: u64 = 4_102_444_800;
const NOW: u64 = OFFER_EXPIRY - 600;
const HOST_KEY: [u8; 32] = [21; 32];
const APP_KEY: [u8; 32] = [22; 32];
const SECRET_B64: &str = "AAECAwQFBgcICQoLDA0ODw";
const NONCE: [u8; 16] = [5; 16];
const NONCE_B64: &str = "BQUFBQUFBQUFBQUFBQUFBQ";
const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App"},"purpose":"Tests.",
    "capabilities":[{"id":"writer","type":"chat","purpose":"Writes."}]}"#;

struct Script {
    host_id: EndpointId,
    offer: Offer,
    polls: AtomicUsize,
}

fn json_response(status: StatusCode, body: Value) -> Response<Body> {
    let mut response = Response::new(Body::full(body.to_string()));
    *response.status_mut() = status;
    response
}

fn error(kind: ErrorType, message: &str) -> Response<Body> {
    let error = ApiError::new(kind, message);
    json_response(
        StatusCode::from_u16(error.status()).unwrap(),
        error.to_json(),
    )
}

async fn handle(
    request: Request<RequestBody>,
    app: EndpointId,
    script: Arc<Script>,
    connection: oml_transport::Connection,
) -> Response<Body> {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let headers = request.headers().clone();
    let body = request.into_body().collect().await.unwrap().to_bytes();
    match (method, path.as_str()) {
        (Method::POST, "/oml/v0/pair") => {
            let body: Value = serde_json::from_slice(&body).unwrap();
            let manifest =
                manifest::parse(body["manifest"].to_string().as_bytes(), V01_TYPES).unwrap();
            let proof = body["proof"].as_str().unwrap();
            if !verify_proof(
                &script.offer.secret,
                &script.host_id,
                &app,
                manifest.digest(),
                proof,
            ) {
                return error(
                    ErrorType::PairingFailed,
                    "The pairing code is wrong or no longer valid.",
                );
            }
            let answer = json!({"pending_id": "p-1", "nonce_h": NONCE_B64, "expires_at": "2030-01-01T00:00:00Z"});
            json_response(StatusCode::ACCEPTED, answer)
        }
        (Method::GET, "/oml/v0/pair/p-1") => {
            if script.polls.fetch_add(1, Ordering::SeqCst) == 0 {
                json_response(StatusCode::OK, json!({"state": "pending"}))
            } else {
                json_response(
                    StatusCode::OK,
                    json!({"state": "approved", "grant": {"grant_id": "g-1"}}),
                )
            }
        }
        (Method::DELETE, "/oml/v0/pair/p-1") => {
            let mut gone = Response::new(Body::empty());
            *gone.status_mut() = StatusCode::NO_CONTENT;
            gone
        }
        (Method::POST, "/v1/chat/completions") => {
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["stream"], true);
            assert_eq!(headers["OML-Queue-Events"], "1");
            match body["model"].as_str().unwrap() {
                "revoked" => error(ErrorType::GrantRevoked, "This app is no longer paired."),
                // The same line ten times a second until the app hangs up: "comments" sends
                // comment lines that mean nothing, "queue" queue feedback and never an
                // answer, "empty" chunks that carry nothing, "endless" real text.
                kind @ ("comments" | "queue" | "empty" | "endless") => {
                    let line = match kind {
                        "queue" => ": oml-queue {\"position\":1,\"estimated_wait_ms\":null}\n\n",
                        "empty" => {
                            "data: {}\n\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n"
                        }
                        "endless" => {
                            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"la \"}}]}\n\n"
                        }
                        _ => ": still here\n\n",
                    };
                    let (tx, stream) = Body::channel();
                    tokio::spawn(async move {
                        while tx.send(line).await {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    });
                    Response::new(stream)
                }
                "busy" => {
                    assert_eq!(headers["OML-Max-Wait"], "1500");
                    let busy = ApiError::new(ErrorType::QueueBusy, "The computer is busy.")
                        .with_detail("position", 2)
                        .with_detail("estimated_wait_ms", Value::Null);
                    json_response(StatusCode::SERVICE_UNAVAILABLE, busy.to_json())
                }
                model => {
                    if model == "capped" {
                        // An hour, whatever the app asked for.
                        assert_eq!(headers["OML-Max-Wait"], "3600000");
                    }
                    let cut = model == "cut";
                    // "queued": waits in the queue for a while, and says nothing meanwhile.
                    let queued = if model == "queued" { 700 } else { 40 };
                    let (tx, stream) = Body::channel();
                    tokio::spawn(async move {
                        tx.send(": oml-queue {\"position\":1,\"estimated_wait_ms\":40}\n\n")
                            .await;
                        tokio::time::sleep(Duration::from_millis(queued)).await;
                        for word in ["Hel", "lo"] {
                            let chunk = json!({"object": "chat.completion.chunk", "choices": [{"delta": {"content": word}}]});
                            tx.send(format!("data: {chunk}\n\n")).await;
                        }
                        if !cut {
                            tx.send("data: [DONE]\n\n").await;
                        }
                    });
                    let mut response = Response::new(stream);
                    response
                        .headers_mut()
                        .insert("content-type", "text/event-stream".parse().unwrap());
                    response
                }
            }
        }
        (Method::GET, "/oml/v0/pair/p-forever") => {
            json_response(StatusCode::OK, json!({"state": "pending"}))
        }
        // An answer from something that is not an OML host, for example a proxy.
        (Method::GET, "/oml/v0/teapot") => {
            let mut response = Response::new(Body::full("<html>bad gateway</html>"));
            *response.status_mut() = StatusCode::BAD_GATEWAY;
            response
        }
        (Method::GET, "/oml/v0/hangup") => {
            connection.close(0u32.into(), b"");
            tokio::time::sleep(Duration::from_secs(30)).await;
            Response::new(Body::empty())
        }
        _ => error(ErrorType::UnknownEndpoint, "This host doesn't serve that."),
    }
}

async fn start_host() -> (Endpoint, Arc<Script>) {
    let host = bind(
        Role::Host,
        &HOST_KEY,
        &["127.0.0.1:0".parse::<SocketAddr>().unwrap()],
    )
    .await
    .unwrap();
    let mut uri = format!(
        "oml:pair?v=0.1&h={}&s={SECRET_B64}&e=4102444800&n=Test%20Host",
        id_of(&host)
    );
    for addr in host.bound_sockets() {
        uri.push_str(&format!("&a={addr}"));
    }
    let script = Arc::new(Script {
        host_id: id_of(&host),
        offer: Offer::parse(&uri).unwrap(),
        polls: AtomicUsize::new(0),
    });
    let (accepting, shared) = (host.clone(), script.clone());
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            let script = shared.clone();
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                let app = remote_id(&connection);
                while let Ok((send, recv)) = connection.accept_bi().await {
                    let script = script.clone();
                    let closing = connection.clone();
                    tokio::spawn(serve(recv, send, move |request| {
                        handle(request, app, script, closing)
                    }));
                }
            });
        }
    });
    (host, script)
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_shows_the_hosts_phrase_and_ends_with_a_grant() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let manifest = manifest::parse(MANIFEST.as_bytes(), V01_TYPES).unwrap();

    let connection = client.connect_to_offer(&script.offer, NOW).await.unwrap();
    let pending = connection
        .pair(&script.offer, &manifest, NOW)
        .await
        .unwrap();
    // The phrase is the one the host computes from the ids of the handshake and its nonce.
    assert_eq!(
        pending.phrase,
        CheckPhrase::new(&script.host_id, &client.id(), &NONCE)
    );
    assert_eq!(pending.pending_id, "p-1");

    assert_eq!(
        connection.pairing_state("p-1").await.unwrap(),
        PairingState::Pending
    );
    assert_eq!(
        connection.pairing_state("p-1").await.unwrap(),
        PairingState::Approved(json!({"grant_id": "g-1"}))
    );
    connection.abandon_pairing("p-1").await.unwrap();
    assert!(matches!(
        connection.pairing_state("../grant").await,
        Err(ClientError::Protocol(_))
    ));

    // A proof made with another secret is refused, as `pairing_failed`.
    let wrong = Offer::parse(
        &script
            .offer
            .to_uri()
            .replace(SECRET_B64, "AQECAwQFBgcICQoLDA0ODw"),
    )
    .unwrap();
    match connection.pair(&wrong, &manifest, NOW).await {
        Err(ClientError::Api(e)) => assert_eq!(e.kind, ErrorType::PairingFailed),
        other => panic!("{other:?}"),
    }

    // An expired offer is refused before any connection is made.
    assert!(matches!(
        client.connect_to_offer(&script.offer, 4_102_444_800).await,
        Err(ClientError::OfferExpired)
    ));
    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_streams_with_queue_feedback_and_timings() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let connection = client
        .connect(&script.host_id, &script.offer.addrs)
        .await
        .unwrap();
    let ask =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "Hi"}]});

    let mut stream = connection.chat_stream(&ask("writer"), None).await.unwrap();
    let mut text = String::new();
    let mut queued = Vec::new();
    while let Some(event) = stream.next().await.unwrap() {
        match event {
            ChatEvent::Chunk(chunk) => {
                text.push_str(chunk["choices"][0]["delta"]["content"].as_str().unwrap())
            }
            ChatEvent::Queue(entry) => queued.push(entry),
        }
    }
    assert_eq!(text, "Hello");
    assert_eq!(
        queued,
        vec![json!({"position": 1, "estimated_wait_ms": 40})]
    );
    let timings = stream.timings();
    assert_eq!(timings.queue_estimate, Some(Duration::from_millis(40)));
    assert!(timings.connect > Duration::ZERO);
    assert!(timings.first_byte <= timings.total);
    assert!(timings.total >= Duration::from_millis(40), "{timings:?}");
    assert_eq!(
        stream.timings(),
        timings,
        "the timings are final after the end"
    );

    // A stream that ends without [DONE] was cut off; what arrived before is still given out.
    let mut cut = connection.chat_stream(&ask("cut"), None).await.unwrap();
    let mut chunks = 0;
    let end = loop {
        match cut.next().await {
            Ok(Some(ChatEvent::Chunk(_))) => chunks += 1,
            Ok(Some(ChatEvent::Queue(_))) => {}
            other => break other,
        }
    };
    assert_eq!(chunks, 2);
    assert!(matches!(end, Err(ClientError::CutOff)), "{end:?}");

    // Error answers keep their type and details.
    match connection
        .chat_stream(&ask("busy"), Some(Duration::from_millis(1500)))
        .await
    {
        Err(ClientError::Api(e)) => {
            assert_eq!(e.kind, ErrorType::QueueBusy);
            assert_eq!(e.oml["position"], 2);
            assert!(e.oml["estimated_wait_ms"].is_null());
        }
        other => panic!("{:?}", other.err()),
    }
    let revoked = connection
        .chat_stream(&ask("revoked"), None)
        .await
        .err()
        .unwrap();
    assert!(needs_pairing_again(&revoked), "{revoked:?}");

    let missing = connection
        .call(Method::GET, "/oml/v0/nothing", None)
        .await
        .unwrap_err();
    assert!(matches!(&missing, ClientError::Api(e) if e.kind == ErrorType::UnknownEndpoint));
    assert!(!needs_pairing_again(&missing));
    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_the_users_decision_ends_by_itself() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let manifest = manifest::parse(MANIFEST.as_bytes(), V01_TYPES).unwrap();
    let connection = client.connect_to_offer(&script.offer, NOW).await.unwrap();
    let poll = Duration::from_millis(50);

    // The host decides: the wait ends with its decision.
    let pending = connection
        .pair(&script.offer, &manifest, NOW)
        .await
        .unwrap();
    let left = pending.gives_up_at - std::time::Instant::now();
    let want = Duration::from_secs(OFFER_EXPIRY + 300 - NOW);
    assert!(
        left <= want && left > want - Duration::from_secs(5),
        "{left:?}"
    );
    assert!(matches!(
        connection.wait_for_pairing(&pending, poll).await,
        Ok(PairingState::Approved(_))
    ));

    // The host never decides: the wait ends at the deadline, here one second away, whatever
    // the host goes on answering.
    let forever = Pending {
        pending_id: "p-forever".into(),
        gives_up_at: std::time::Instant::now() + Duration::from_secs(1),
        ..pending
    };
    let started = std::time::Instant::now();
    assert_eq!(
        connection.wait_for_pairing(&forever, poll).await.unwrap(),
        PairingState::Expired
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(900) && took < Duration::from_secs(4),
        "{took:?}"
    );

    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pairing_request_a_host_would_not_read_is_not_sent() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let connection = client.connect_to_offer(&script.offer, NOW).await.unwrap();
    // A manifest just under 64 KiB: valid by itself, too large once the proof is added.
    let mut declared: Value = serde_json::from_str(MANIFEST).unwrap();
    let size = |v: &Value| serde_json::to_vec(v).unwrap().len();
    let limit = 64 * 1024;
    // A constraint no host knows may hold anything; pad with one.
    let room = limit - size(&declared) - 40;
    declared["capabilities"][0]["constraints"] = json!({"x-pad": "p".repeat(room)});
    assert!(size(&declared) > limit - 40, "{}", size(&declared));
    assert!(size(&declared) <= limit, "{}", size(&declared));
    let manifest = manifest::parse(&serde_json::to_vec(&declared).unwrap(), V01_TYPES).unwrap();
    assert!(matches!(
        connection.pair(&script.offer, &manifest, NOW).await,
        Err(ClientError::PairingRequestTooLarge)
    ));
    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn silence_ends_a_call_but_waiting_in_the_queue_is_not_silence() {
    let (host, script) = start_host().await;
    let quick = Timeouts {
        connect: Duration::from_secs(5),
        response: Duration::from_secs(5),
        idle: Duration::from_millis(300),
        chat_total: None,
    };
    let client = Client::with_timeouts(&APP_KEY, quick).await.unwrap();
    let connection = client
        .connect(&script.host_id, &script.offer.addrs)
        .await
        .unwrap();
    let ask = json!({"model": "queued", "messages": [{"role": "user", "content": "Hi"}]});
    let read = |max_wait| {
        let (connection, ask) = (&connection, &ask);
        async move {
            let mut stream = connection.chat_stream(ask, max_wait).await?;
            let mut chunks = 0;
            while let Some(event) = stream.next().await? {
                chunks += usize::from(matches!(event, ChatEvent::Chunk(_)));
            }
            Ok::<_, ClientError>(chunks)
        }
    };

    // The host holds the request for 700 ms and says nothing meanwhile.
    let silent = read(None).await;
    assert!(
        matches!(silent, Err(ClientError::TimedOut(d)) if d == quick.idle),
        "{silent:?}"
    );
    // The app said it accepts a wait of a second: the same silence is fine.
    assert_eq!(read(Some(Duration::from_secs(1))).await.unwrap(), 2);

    // An error status with a body that is no OML error keeps its status.
    let teapot = connection
        .call(Method::GET, "/oml/v0/teapot", None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            teapot,
            ClientError::UnexpectedStatus(StatusCode::BAD_GATEWAY)
        ),
        "{teapot:?}"
    );

    // A host that closes the connection in the middle of an exchange: the app may no longer
    // be paired.
    let hangup = connection
        .call(Method::GET, "/oml/v0/hangup", None)
        .await
        .unwrap_err();
    assert!(matches!(hangup, ClientError::ClosedByHost), "{hangup:?}");
    assert!(needs_pairing_again(&hangup));

    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_this_side_lost_is_not_the_host_hanging_up() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let connection = client
        .connect(&script.host_id, &script.offer.addrs)
        .await
        .unwrap();

    // The app's endpoint goes away under the connection, as when the app closes its client.
    client.close().await;
    let lost = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap_err();
    assert!(matches!(lost, ClientError::ConnectionLost), "{lost:?}");
    assert!(!needs_pairing_again(&lost));

    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offer_from_outside_cannot_set_how_long_the_app_waits() {
    let (host, script) = start_host().await;
    let client = Client::new(&APP_KEY).await.unwrap();
    let manifest = manifest::parse(MANIFEST.as_bytes(), V01_TYPES).unwrap();
    let connection = client.connect_to_offer(&script.offer, NOW).await.unwrap();

    // The same offer with an expiry no host would set: the largest number, and one that is
    // only just too far ahead. Neither panics, connects or pairs.
    for expiry in [u64::MAX, NOW + 3601] {
        let uri = script
            .offer
            .to_uri()
            .replace(&format!("e={OFFER_EXPIRY}"), &format!("e={expiry}"));
        let far = Offer::parse(&uri).unwrap();
        assert!(matches!(
            client.connect_to_offer(&far, NOW).await,
            Err(ClientError::OfferTooFarAhead)
        ));
        assert!(matches!(
            connection.pair(&far, &manifest, NOW).await,
            Err(ClientError::OfferTooFarAhead)
        ));
        // A clock that reads zero is as wrong as any other.
        assert!(matches!(
            connection.pair(&far, &manifest, 0).await,
            Err(ClientError::OfferTooFarAhead)
        ));
    }
    assert!(matches!(
        connection
            .pair(&script.offer, &manifest, OFFER_EXPIRY)
            .await,
        Err(ClientError::OfferExpired)
    ));
    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_never_waits_beyond_its_limits_without_progress() {
    let (host, script) = start_host().await;
    let quick = Timeouts {
        connect: Duration::from_secs(5),
        response: Duration::from_millis(500),
        idle: Duration::from_millis(300),
        chat_total: None,
    };
    let client = Client::with_timeouts(&APP_KEY, quick).await.unwrap();
    let connection = client
        .connect(&script.host_id, &script.offer.addrs)
        .await
        .unwrap();
    let ask =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "Hi"}]});
    let drain = |model: &'static str, max_wait| {
        let (connection, ask) = (&connection, &ask);
        async move {
            let started = std::time::Instant::now();
            let mut stream = connection
                .chat_stream(&ask(model), max_wait)
                .await
                .map_err(|e| (e, 0, started.elapsed()))?;
            let mut queue_events = 0;
            loop {
                match stream.next().await {
                    Ok(Some(ChatEvent::Queue(_))) => queue_events += 1,
                    Ok(Some(ChatEvent::Chunk(_))) => {}
                    Ok(None) => return Ok((queue_events, started.elapsed())),
                    Err(e) => return Err((e, queue_events, started.elapsed())),
                }
            }
        }
    };

    // Comment lines that say nothing, ten a second, for ever: they are not progress.
    let (error, _, took) = drain("comments", None).await.unwrap_err();
    assert!(
        matches!(error, ClientError::TimedOut(d) if d == quick.idle),
        "{error:?}"
    );
    assert!(took < Duration::from_secs(2), "{took:?}");

    // So are chunks that carry nothing: they reach the app, and the stream still ends
    // after the idle time.
    let (error, _, took) = drain("empty", None).await.unwrap_err();
    assert!(
        matches!(error, ClientError::TimedOut(d) if d == quick.idle),
        "{error:?}"
    );
    assert!(took < Duration::from_secs(2), "{took:?}");

    // Queue feedback without end: it is progress, but the first chunk with content must
    // still come within one budget counted from sending the request: the wait the app
    // accepted, the response time and one idle time.
    let accepted = Duration::from_millis(500);
    let budget = accepted + quick.response + quick.idle;
    let (error, queue_events, took) = drain("queue", Some(accepted)).await.unwrap_err();
    assert!(
        matches!(error, ClientError::TimedOut(d) if d == budget),
        "{error:?}"
    );
    assert!(queue_events >= 3, "{queue_events}");
    assert!(
        took >= accepted && took < budget + Duration::from_millis(500),
        "{took:?}"
    );

    // A wait far beyond the cap is cut to an hour; nothing overflows.
    let (_, took) = drain("capped", Some(Duration::MAX)).await.unwrap();
    assert!(took < Duration::from_secs(2));

    // Real text without end is not stopped by the limits above: that is the app's choice.
    let mut stream = connection.chat_stream(&ask("endless"), None).await.unwrap();
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(900) {
        assert!(matches!(stream.next().await, Ok(Some(ChatEvent::Chunk(_)))));
    }
    drop(stream);
    client.close().await;

    // With a limit on the whole chat it is, and so is a response that would start too late.
    let limited = Timeouts {
        chat_total: Some(Duration::from_millis(700)),
        ..quick
    };
    let client = Client::with_timeouts(&APP_KEY, limited).await.unwrap();
    let connection = client
        .connect(&script.host_id, &script.offer.addrs)
        .await
        .unwrap();
    let ask =
        |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "Hi"}]});
    let mut stream = connection.chat_stream(&ask("endless"), None).await.unwrap();
    let started = std::time::Instant::now();
    let error = loop {
        match stream.next().await {
            Ok(Some(_)) => {}
            other => break other.unwrap_err(),
        }
    };
    assert!(
        matches!(error, ClientError::TimedOut(d) if d == Duration::from_millis(700)),
        "{error:?}"
    );
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(500) && took < Duration::from_secs(2),
        "{took:?}"
    );

    client.close().await;
    host.close().await;
}

/// A scripted host on a runtime of its own, and a way to end that runtime abruptly: the
/// host is gone at once and says nothing, as when its process is killed.
fn start_host_to_kill() -> (Arc<Script>, std::sync::mpsc::Sender<()>) {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (kill_tx, kill_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (host, script) = runtime.block_on(start_host());
        ready_tx.send(script).unwrap();
        let _ = kill_rx.recv();
        // Drops every task and socket without sending anything.
        std::mem::forget(host);
        runtime.shutdown_background();
    });
    (ready_rx.recv().unwrap(), kill_tx)
}

/// The client watches for a gone host only on a chat over a connection that has carried a
/// request before: not on the first chat of a connection, and never on `call` (pairing and
/// the rest). Each case kills the host before the request; with the probe the request ends
/// after about `PROBE` as `ConnectionLost`, without it only at the response wait.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_chat_on_a_used_connection_watches_for_a_gone_host() {
    let response = Duration::from_secs(6);
    let timeouts = Timeouts {
        response,
        ..Timeouts::default()
    };
    let ask = json!({"model": "writer", "messages": [{"role": "user", "content": "Hi"}]});
    let case = |chat_first: bool, chat_after: bool| {
        let ask = ask.clone();
        async move {
            let (script, kill) = start_host_to_kill();
            let client = Client::with_timeouts(&APP_KEY, timeouts).await.unwrap();
            let connection = client
                .connect(&script.host_id, &script.offer.addrs)
                .await
                .unwrap();
            if chat_first {
                let mut stream = connection.chat_stream(&ask, None).await.unwrap();
                while stream.next().await.unwrap().is_some() {}
            }
            kill.send(()).unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            let started = std::time::Instant::now();
            let failed = if chat_after {
                connection.chat_stream(&ask, None).await.err()
            } else {
                connection
                    .call(Method::GET, "/oml/v0/teapot", None)
                    .await
                    .err()
            };
            let waited = started.elapsed();
            client.close().await;
            (failed, waited)
        }
    };
    let (first_chat, second_chat, call) =
        tokio::join!(case(false, true), case(true, true), case(true, false));

    let (failed, waited) = first_chat;
    assert!(failed.is_some());
    assert!(
        waited >= response - Duration::from_millis(500),
        "first chat: {waited:?}"
    );

    let (failed, waited) = second_chat;
    assert!(
        matches!(failed, Some(ClientError::ConnectionLost)),
        "{failed:?}"
    );
    assert!(
        waited >= oml_transport::PROBE && waited <= oml_transport::PROBE + Duration::from_secs(1),
        "second chat: {waited:?}"
    );

    let (failed, waited) = call;
    assert!(failed.is_some());
    assert!(
        waited >= response - Duration::from_millis(500),
        "call: {waited:?}"
    );
}
