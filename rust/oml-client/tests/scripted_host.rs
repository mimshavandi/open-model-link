//! The client against a scripted host over iroh on loopback: pairing with a real proof check,
//! polling, a streamed chat with queue feedback, a cut-off stream and an error answer.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use oml_client::{ChatEvent, Client, ClientError, PairingState, needs_pairing_again};
use oml_proto::EndpointId;
use oml_proto::error::{ApiError, ErrorType};
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::Offer;
use oml_proto::pairing::{CheckPhrase, verify_proof};
use oml_transport::{Body, Endpoint, RequestBody, Role, bind, id_of, remote_id, serve};
use serde_json::{Value, json};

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
                "busy" => {
                    assert_eq!(headers["OML-Max-Wait"], "1500");
                    let busy = ApiError::new(ErrorType::QueueBusy, "The computer is busy.")
                        .with_detail("position", 2)
                        .with_detail("estimated_wait_ms", Value::Null);
                    json_response(StatusCode::SERVICE_UNAVAILABLE, busy.to_json())
                }
                model => {
                    let cut = model == "cut";
                    let (tx, stream) = Body::channel();
                    tokio::spawn(async move {
                        tx.send(": oml-queue {\"position\":1,\"estimated_wait_ms\":40}\n\n")
                            .await;
                        tokio::time::sleep(Duration::from_millis(40)).await;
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
                    tokio::spawn(serve(recv, send, move |request| {
                        handle(request, app, script)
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

    let connection = client
        .connect_to_offer(&script.offer, 1_800_000_000)
        .await
        .unwrap();
    let pending = connection.pair(&script.offer, &manifest).await.unwrap();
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
    match connection.pair(&wrong, &manifest).await {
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
