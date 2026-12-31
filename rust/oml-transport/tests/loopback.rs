//! Two endpoints on loopback, with no relay and no address lookup: a request and its answer, a
//! streamed answer, a cancelled request, and the ids each side sees.

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use oml_proto::EndpointId;
use oml_transport::{
    Body, Endpoint, Role, TransportError, bind, connect, exchange, id_of, remote_id, serve,
};
use tokio::sync::mpsc;

const HOST_KEY: [u8; 32] = [7; 32];
const APP_KEY: [u8; 32] = [9; 32];

fn loopback() -> Vec<SocketAddr> {
    vec!["127.0.0.1:0".parse().unwrap()]
}

/// A host that answers three paths, and reports on `gone` when a streamed answer's reader
/// went away.
async fn start_host(gone: mpsc::Sender<&'static str>) -> (Endpoint, Vec<SocketAddr>) {
    let host = bind(Role::Host, &HOST_KEY, &loopback()).await.unwrap();
    let addrs = host.bound_sockets();
    let accepting = host.clone();
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            let gone = gone.clone();
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else {
                    return;
                };
                let app = remote_id(&connection);
                while let Ok((send, recv)) = connection.accept_bi().await {
                    let gone = gone.clone();
                    tokio::spawn(serve(recv, send, move |request| handle(request, app, gone)));
                }
            });
        }
    });
    (host, addrs)
}

async fn handle(
    request: Request<oml_transport::RequestBody>,
    app: EndpointId,
    gone: mpsc::Sender<&'static str>,
) -> Response<Body> {
    let host_header = request.headers()[http::header::HOST]
        .to_str()
        .unwrap()
        .to_owned();
    match request.uri().path() {
        "/echo" => {
            let body = request.into_body().collect().await.unwrap().to_bytes();
            let text = format!("{app} {host_header} {}", String::from_utf8_lossy(&body));
            Response::new(Body::full(text))
        }
        "/stream" => {
            let (tx, body) = Body::channel();
            tokio::spawn(async move {
                for n in 0.. {
                    if !tx.send(format!("data: {n}\n\n")).await {
                        let _ = gone.send("reader gone").await;
                        return;
                    }
                    if n == 2 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            });
            Response::new(body)
        }
        _ => {
            let mut missing = Response::new(Body::empty());
            *missing.status_mut() = StatusCode::NOT_FOUND;
            missing
        }
    }
}

fn get(path: &str) -> Request<Bytes> {
    Request::get(path).body(Bytes::new()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_gets_its_answer_and_each_side_sees_the_others_id() {
    let (gone, _rx) = mpsc::channel(1);
    let (host, addrs) = start_host(gone).await;
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();
    let connection = connect(&app, &id_of(&host), &addrs).await.unwrap();
    assert_eq!(remote_id(&connection), id_of(&host));

    let request = Request::post("/echo")
        .body(Bytes::from_static(b"hello"))
        .unwrap();
    let response = exchange(&connection, request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect(1024).await.unwrap();
    // The host saw the app's id from the handshake, and `Host` was the host's own id.
    assert_eq!(body, format!("{} {} hello", id_of(&app), id_of(&host)));

    // Each request has its own stream; a second one works on the same connection.
    let missing = exchange(&connection, get("/nothing")).await.unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert!(missing.into_body().collect(16).await.unwrap().is_empty());

    app.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_streamed_answer_arrives_in_pieces_and_dropping_it_cancels_the_request() {
    let (gone, mut gone_rx) = mpsc::channel(1);
    let (host, addrs) = start_host(gone).await;
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();
    let connection = connect(&app, &id_of(&host), &addrs).await.unwrap();

    let mut body = exchange(&connection, get("/stream"))
        .await
        .unwrap()
        .into_body();
    let mut seen = String::new();
    while !seen.contains("data: 2\n\n") {
        seen.push_str(std::str::from_utf8(&body.chunk().await.unwrap().unwrap()).unwrap());
    }
    assert!(seen.starts_with("data: 0\n\ndata: 1\n\n"));

    drop(body);
    let told = tokio::time::timeout(Duration::from_secs(5), gone_rx.recv()).await;
    assert_eq!(
        told.expect("the host never learned the app was gone"),
        Some("reader gone")
    );

    // The connection is still usable after a cancelled request.
    assert_eq!(
        exchange(&connection, get("/nothing"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    app.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connecting_needs_an_address_and_the_expected_key() {
    let (gone, _rx) = mpsc::channel(1);
    let (host, addrs) = start_host(gone).await;
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();

    assert!(matches!(
        connect(&app, &id_of(&host), &[]).await,
        Err(TransportError::NoAddress)
    ));

    // Another endpoint's id at the host's address: the handshake fails, because the host
    // can't prove it holds that key.
    let other = bind(Role::App, &[3; 32], &loopback()).await.unwrap();
    let attempt = tokio::time::timeout(
        Duration::from_secs(4),
        connect(&app, &id_of(&other), &addrs),
    )
    .await;
    assert!(
        matches!(attempt, Ok(Err(TransportError::Connect(_))) | Err(_)),
        "connected to the wrong key"
    );

    // An app endpoint accepts nothing: it has no ALPN to offer.
    let app_addrs = app.bound_sockets();
    let attempt = tokio::time::timeout(
        Duration::from_secs(4),
        connect(&other, &id_of(&app), &app_addrs),
    )
    .await;
    assert!(
        matches!(attempt, Ok(Err(TransportError::Connect(_))) | Err(_)),
        "an app accepted a connection"
    );

    other.close().await;
    app.close().await;
    host.close().await;
}
