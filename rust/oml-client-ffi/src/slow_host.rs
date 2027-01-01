//! A host that keeps every single wait short and never finishes: it sends its answer one
//! byte at a time, for ever. Each call must end at its own limit on the whole exchange.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use http::{Method, Request, Response, StatusCode};
use oml_client::Pending;
use oml_transport::{Body, Endpoint, RequestBody, Role, bind, id_of, serve};
use serde_json::json;

use super::{Limits, OmlClient, OmlError, Pairing, PairingOutcome, unix_now};

const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App"},"purpose":"Tests.",
    "capabilities":[{"id":"writer","type":"chat","purpose":"Writes."}]}"#;

/// Far shorter than any wait of the client underneath (10, 30 and 60 seconds), so a test
/// that ends in time ended by the limit under test.
const SHORT: Duration = Duration::from_millis(300);
const IN_TIME: Duration = Duration::from_secs(5);

/// A body that never ends: a space every 50 ms.
fn trickle(status: StatusCode) -> Response<Body> {
    let (tx, body) = Body::channel();
    tokio::spawn(async move {
        while tx.send(" ").await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

async fn handle(request: Request<RequestBody>, slow_pair: bool) -> Response<Body> {
    match (request.method().clone(), request.uri().path()) {
        (Method::POST, "/oml/v0/pair") if !slow_pair => {
            let answer = json!({
                "pending_id": "p-1",
                "nonce_h": "BQUFBQUFBQUFBQUFBQUFBQ",
                "expires_at": "2030-01-01T00:00:00Z",
            });
            let mut response = Response::new(Body::full(answer.to_string()));
            *response.status_mut() = StatusCode::ACCEPTED;
            response
        }
        // An error answer whose text never ends.
        (Method::POST, "/v1/chat/completions") => trickle(StatusCode::SERVICE_UNAVAILABLE),
        _ => trickle(StatusCode::OK),
    }
}

/// The host and the text of an offer for it.
async fn start_host(slow_pair: bool) -> (Endpoint, String) {
    let host = bind(
        Role::Host,
        &[31; 32],
        &["127.0.0.1:0".parse::<SocketAddr>().unwrap()],
    )
    .await
    .unwrap();
    let mut offer = format!(
        "oml:pair?v=0.1&h={}&s=AAECAwQFBgcICQoLDA0ODw&e={}",
        id_of(&host),
        unix_now() + 600
    );
    for addr in host.bound_sockets() {
        offer.push_str(&format!("&a={addr}"));
    }
    let accepting = host.clone();
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                while let Ok((send, recv)) = connection.accept_bi().await {
                    tokio::spawn(serve(recv, send, move |request| handle(request, slow_pair)));
                }
            });
        }
    });
    (host, offer)
}

async fn client() -> Arc<OmlClient> {
    let limits = Limits {
        pair: SHORT,
        call: SHORT,
    };
    OmlClient::start_with(vec![32; 32], limits).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_host_cant_hold_pair_past_its_limit() {
    let (host, offer) = start_host(true).await;
    let client = client().await;
    let started = Instant::now();
    let pairing = client.pair(offer, MANIFEST.into()).await;
    assert!(matches!(pairing, Err(OmlError::TimedOut)));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());
    client.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_host_cant_hold_wait_abandon_call_or_chat_past_their_limits() {
    let (host, offer) = start_host(false).await;
    let client = client().await;
    let pairing = client.pair(offer, MANIFEST.into()).await.unwrap();

    // `wait`: the request as the app got it, but about to expire by this device's clock.
    let expiring = Pairing {
        connection: pairing.connection.clone(),
        pending: Pending {
            gives_up_at: Instant::now() + SHORT,
            ..pairing.pending.clone()
        },
        addresses: Vec::new(),
        limits: pairing.limits,
    };
    let started = Instant::now();
    assert_eq!(expiring.wait().await, Ok(PairingOutcome::Expired));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());

    let started = Instant::now();
    assert_eq!(pairing.abandon().await, Err(OmlError::TimedOut));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());

    let link = pairing.link();
    let started = Instant::now();
    let reply = link
        .call("GET".into(), "/oml/v0/capabilities".into(), None)
        .await;
    assert_eq!(reply.err(), Some(OmlError::TimedOut));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());

    // A chat the host refuses, with an error text that never ends.
    let ask = json!({"model": "writer", "messages": [{"role": "user", "content": "Hi"}]});
    let started = Instant::now();
    let answer = link.chat(ask.to_string(), None, None).await;
    assert_eq!(answer.err(), Some(OmlError::TimedOut));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());

    client.close().await;
    host.close().await;
}

/// The app's own limit on a whole answer also holds before the answer has started: here
/// while the host sends an error text that never ends.
#[tokio::test(flavor = "multi_thread")]
async fn the_limit_on_a_whole_answer_counts_from_the_call() {
    let (host, offer) = start_host(false).await;
    // The library's own limits, which are minutes long: only the app's limit can end this.
    let client = OmlClient::start(vec![33; 32]).await.unwrap();
    let pairing = client.pair(offer, MANIFEST.into()).await.unwrap();
    let ask = json!({"model": "writer", "messages": [{"role": "user", "content": "Hi"}]});
    let started = Instant::now();
    let answer = pairing.link().chat(ask.to_string(), None, Some(300)).await;
    assert_eq!(answer.err(), Some(OmlError::TimedOut));
    assert!(started.elapsed() < IN_TIME, "{:?}", started.elapsed());
    client.close().await;
    host.close().await;
}
