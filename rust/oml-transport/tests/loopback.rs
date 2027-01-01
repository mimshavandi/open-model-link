//! Two endpoints on loopback, with no relay and no address lookup: a request and its answer, a
//! streamed answer, a cancelled request, and the ids each side sees.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use oml_proto::EndpointId;
use oml_transport::{
    Body, Endpoint, ExchangeError, Role, TransportError, Waits, bind, connect, exchange, id_of,
    remote_id, serve,
};
use tokio::sync::mpsc;

/// Waits for the tests that expect an answer.
const T: Duration = Duration::from_secs(3);
const W: Waits = Waits {
    head: Duration::from_secs(5),
    idle: Duration::from_secs(5),
    probe: false,
};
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
                    let closing = connection.clone();
                    tokio::spawn(serve(recv, send, move |request| {
                        handle(request, app, gone, closing)
                    }));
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
    connection: oml_transport::Connection,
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
        // Answers after the probe's shortest wait.
        "/slow" => {
            tokio::time::sleep(oml_transport::PROBE + Duration::from_secs(2)).await;
            Response::new(Body::full("late"))
        }
        // Never answers.
        "/silent" => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Response::new(Body::empty())
        }
        // Sends one piece, then nothing, and keeps the stream open.
        "/stall" => {
            let (tx, body) = Body::channel();
            tokio::spawn(async move {
                tx.send("data: 0\n\n").await;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
            Response::new(body)
        }
        // Closes the connection in the middle of the exchange.
        "/hangup" => {
            connection.close(0u32.into(), b"");
            tokio::time::sleep(Duration::from_secs(30)).await;
            Response::new(Body::empty())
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
    let connection = connect(&app, &id_of(&host), &addrs, T).await.unwrap();
    assert_eq!(remote_id(&connection), id_of(&host));

    let request = Request::post("/echo")
        .body(Bytes::from_static(b"hello"))
        .unwrap();
    let response = exchange(&connection, request, W).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect(1024).await.unwrap();
    // The host saw the app's id from the handshake, and `Host` was the host's own id.
    assert_eq!(body, format!("{} {} hello", id_of(&app), id_of(&host)));

    // Each request has its own stream; a second one works on the same connection.
    let missing = exchange(&connection, get("/nothing"), W).await.unwrap();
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
    let connection = connect(&app, &id_of(&host), &addrs, T).await.unwrap();

    let mut body = exchange(&connection, get("/stream"), W)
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
        exchange(&connection, get("/nothing"), W)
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
        connect(&app, &id_of(&host), &[], T).await,
        Err(TransportError::NoAddress)
    ));

    // Another endpoint's id at the host's address: the handshake fails, because the host
    // can't prove it holds that key.
    let other = bind(Role::App, &[3; 32], &loopback()).await.unwrap();
    let attempt = tokio::time::timeout(
        Duration::from_secs(4),
        connect(&app, &id_of(&other), &addrs, T),
    )
    .await;
    assert!(
        matches!(
            attempt,
            Ok(Err(
                TransportError::Connect(_) | TransportError::ConnectTimedOut(_)
            )) | Err(_)
        ),
        "connected to the wrong key"
    );

    // An app endpoint accepts nothing: it has no ALPN to offer.
    let app_addrs = app.bound_sockets();
    let attempt = tokio::time::timeout(
        Duration::from_secs(4),
        connect(&other, &id_of(&app), &app_addrs, T),
    )
    .await;
    assert!(
        matches!(
            attempt,
            Ok(Err(
                TransportError::Connect(_) | TransportError::ConnectTimedOut(_)
            )) | Err(_)
        ),
        "an app accepted a connection"
    );

    other.close().await;
    app.close().await;
    host.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_side_that_goes_quiet_or_away_is_an_error_not_a_wait() {
    let (gone, _rx) = mpsc::channel(1);
    let (host, addrs) = start_host(gone).await;
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();
    let connection = connect(&app, &id_of(&host), &addrs, T).await.unwrap();
    let short = Waits {
        head: Duration::from_millis(300),
        idle: Duration::from_millis(300),
        probe: false,
    };

    // No response head in time.
    let silent = exchange(&connection, get("/silent"), short).await;
    assert!(
        matches!(silent, Err(ExchangeError::TimedOut(d)) if d == short.head),
        "{:?}",
        silent.err()
    );

    // A body that stops arriving. One piece can be given more time than the rest.
    let mut body = exchange(&connection, get("/stall"), short)
        .await
        .unwrap()
        .into_body();
    assert_eq!(body.chunk().await.unwrap().unwrap(), "data: 0\n\n");
    let longer = Duration::from_millis(600);
    assert!(matches!(
        body.chunk_within(longer).await,
        Some(Err(ExchangeError::TimedOut(d))) if d == longer
    ));
    drop(body);

    // The host closes the connection before it answers.
    let hangup = exchange(&connection, get("/hangup"), W).await;
    assert!(
        matches!(hangup, Err(ExchangeError::Closed(_))),
        "{:?}",
        hangup.err()
    );
    // And a request on a connection that is already closed.
    let after = exchange(&connection, get("/echo"), W).await;
    assert!(
        matches!(after, Err(ExchangeError::Closed(_))),
        "{:?}",
        after.err()
    );

    // Nothing listens at this address, for an id this endpoint has never met: the dial gives
    // up after its own wait.
    let nowhere: Vec<SocketAddr> = vec!["127.0.0.1:9".parse().unwrap()];
    let wait = Duration::from_millis(400);
    let absent = bind(Role::App, &[5; 32], &loopback()).await.unwrap();
    let absent_id = id_of(&absent);
    absent.close().await;
    let dial = connect(&app, &absent_id, &nowhere, wait).await;
    assert!(
        matches!(
            dial,
            Err(TransportError::ConnectTimedOut(d)) if d == wait
        ) || matches!(dial, Err(TransportError::Connect(_))),
        "{:?}",
        dial.err()
    );

    app.close().await;
    host.close().await;
}

/// A host on a runtime of its own, and a way to end that runtime abruptly: the host's
/// program is gone at once and says nothing, as when it is killed or its computer sleeps.
fn start_host_to_kill() -> (Vec<SocketAddr>, EndpointId, std::sync::mpsc::Sender<()>) {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (kill_tx, kill_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let (gone, _rx) = mpsc::channel(1);
        let (host, addrs) = runtime.block_on(start_host(gone));
        ready_tx.send((addrs, id_of(&host))).unwrap();
        let _ = kill_rx.recv();
        // Drops every task and socket without sending anything.
        std::mem::forget(host);
        runtime.shutdown_background();
    });
    let (addrs, id) = ready_rx.recv().unwrap();
    (addrs, id, kill_tx)
}

/// A request on a kept connection whose host went silent ends within seconds, with the
/// connection lost, so the app can connect anew instead of waiting for QUIC's idle timeout
/// (55 s here before this was added).
#[tokio::test(flavor = "multi_thread")]
async fn a_request_to_a_host_that_went_silent_ends_in_seconds_and_the_connection_is_lost() {
    let (addrs, host, kill) = start_host_to_kill();
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();
    let connection = connect(&app, &host, &addrs, T).await.unwrap();
    let echo = || {
        Request::post("/echo")
            .body(Bytes::from_static(b"hi"))
            .unwrap()
    };
    let ok = exchange(&connection, echo(), W).await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    drop(ok);

    kill.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    // Waits far longer than the probe, so that only the probe ends it.
    let long = Waits {
        head: Duration::from_secs(60),
        idle: Duration::from_secs(60),
        probe: true,
    };
    let after = exchange(&connection, echo(), long).await;
    let waited = started.elapsed();
    assert!(
        matches!(after, Err(ExchangeError::Closed(_))),
        "{:?}",
        after.err()
    );
    assert!(oml_transport::lost(&connection));
    assert!(
        waited >= oml_transport::PROBE && waited <= oml_transport::PROBE + Duration::from_secs(2),
        "lost after {waited:?}"
    );

    app.close().await;
}

/// A host that is slow to answer but there: its QUIC stack acknowledges the request at once,
/// so the probe stays quiet and the answer arrives after the probe's wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_host_that_is_there_is_not_taken_for_a_gone_one() {
    let (gone, _rx) = mpsc::channel(1);
    let (host, addrs) = start_host(gone).await;
    let app = bind(Role::App, &APP_KEY, &loopback()).await.unwrap();
    let connection = connect(&app, &id_of(&host), &addrs, T).await.unwrap();
    let waits = Waits {
        head: Duration::from_secs(30),
        idle: Duration::from_secs(5),
        probe: true,
    };
    // From a settled connection: late handshake packets could otherwise raise the receive
    // count and keep the probe quiet for the wrong reason.
    let echo = Request::post("/echo")
        .body(Bytes::from_static(b"hi"))
        .unwrap();
    drop(exchange(&connection, echo, W).await.unwrap());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(oml_transport::probe_wait(&connection), oml_transport::PROBE);
    let started = Instant::now();
    let response = exchange(&connection, get("/slow"), waits).await.unwrap();
    assert!(started.elapsed() > oml_transport::PROBE + Duration::from_secs(1));
    assert_eq!(response.into_body().collect(16).await.unwrap(), "late");
    assert!(!oml_transport::lost(&connection));

    app.close().await;
    host.close().await;
}

#[tokio::test]
async fn a_host_must_name_its_addresses() {
    assert!(matches!(
        bind(Role::Host, &HOST_KEY, &[]).await,
        Err(TransportError::NoBindAddress)
    ));
}
