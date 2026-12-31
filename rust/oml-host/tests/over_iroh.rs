//! A host served over iroh on loopback, and the client crate as the app: pairing to a grant,
//! the Core endpoints, and the server's rules on who gets an answer and for how long.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use http::Method;
use oml_client::{Client, ClientError, PairingState, needs_pairing_again};
use oml_host::{Approval, Host, HostConfig, Limits, Model, Saved, ServeLimits, Server};
use oml_proto::error::ErrorType;
use oml_proto::manifest::{self, Manifest, V01_TYPES};
use oml_proto::offer::Offer;
use oml_transport::Role;
use serde_json::json;

const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App"},"purpose":"Tests.",
    "capabilities":[{"id":"writer","type":"chat","purpose":"Writes."}]}"#;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn app_manifest() -> Manifest {
    manifest::parse(MANIFEST.as_bytes(), V01_TYPES).unwrap()
}

struct Running {
    host: Arc<Host>,
    server: Server,
    addrs: Vec<SocketAddr>,
    saved: Arc<Mutex<Vec<Saved>>>,
}

impl Running {
    fn offer(&self) -> Offer {
        self.host.new_offer(now(), 300, self.addrs.clone()).unwrap()
    }
}

async fn start(limits: ServeLimits) -> Running {
    let key = oml_transport::generate_key();
    let endpoint = oml_transport::bind(Role::Host, &key, &["127.0.0.1:0".parse().unwrap()])
        .await
        .unwrap();
    let addrs = endpoint.bound_sockets();
    let models: Vec<Model> =
        serde_json::from_value(json!([{"id": "small", "type": "chat"}])).unwrap();
    let config = HostConfig {
        host_id: oml_transport::id_of(&endpoint),
        name: "Test Host".into(),
        implementation_name: "oml-host tests".into(),
        implementation_version: "0".into(),
        models,
        max_request_bytes: 1024,
        serves_chat: false,
        chat_slots: 1,
    };
    let host = Arc::new(Host::new(config, Saved::default()).unwrap());
    let saved = Arc::new(Mutex::new(Vec::new()));
    let sink = saved.clone();
    let saving = host.clone();
    let server = Server::start(host.clone(), endpoint, limits, None, move || {
        sink.lock().unwrap().push(saving.saved());
    });
    Running {
        host,
        server,
        addrs,
        saved,
    }
}

async fn new_client() -> Client {
    Client::new(&oml_client::generate_key()).await.unwrap()
}

/// Pairs `client` with the host, with the user approving, and returns the connection.
async fn paired(running: &Running, client: &Client) -> oml_client::HostConnection {
    let offer = running.offer();
    let connection = client.connect_to_offer(&offer, now()).await.unwrap();
    let pending = connection
        .pair(&offer, &app_manifest(), now())
        .await
        .unwrap();
    let waiting = running.host.pending(now());
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].phrase, pending.phrase);
    let approval = Approval {
        capabilities: BTreeMap::from([("writer".to_owned(), vec!["small".to_owned()])]),
        limits: Limits::default(),
        expires_at: None,
    };
    running
        .host
        .approve(&waiting[0].pending_id, approval, now())
        .unwrap();
    let state = connection
        .wait_for_pairing(&pending, Duration::from_millis(20))
        .await
        .unwrap();
    assert!(matches!(state, PairingState::Approved(_)), "{state:?}");
    connection
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_pairs_and_uses_the_core_endpoints() {
    let running = start(ServeLimits::default()).await;
    let client = new_client().await;
    let connection = paired(&running, &client).await;

    let grant = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap();
    assert_eq!(grant.json["app_id"], client.id().to_string());
    assert_eq!(grant.json["capabilities"][0]["models"], json!(["small"]));
    let host = connection
        .call(Method::GET, "/oml/v0/host", None)
        .await
        .unwrap();
    assert_eq!(host.json["name"], "Test Host");
    assert_eq!(host.json["profiles"], json!(["core"]));
    let models = connection
        .call(Method::GET, "/v1/models", None)
        .await
        .unwrap();
    assert_eq!(models.json["data"][0]["id"], "small");

    // Errors come back typed, with the Allow header's rule kept by the state machine.
    let error = connection
        .call(Method::GET, "/nowhere", None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Api(e) if e.kind == ErrorType::UnknownEndpoint),
        "{error:?}"
    );
    // A body longer than the host reads is refused, not read to its end.
    let big = json!({"x": "y".repeat(100_000)});
    let error = connection
        .call(Method::DELETE, "/oml/v0/grant", Some(&big))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Api(e) if e.kind == ErrorType::PayloadTooLarge),
        "{error:?}"
    );

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_with_no_business_gets_no_answer() {
    let running = start(ServeLimits::default()).await;
    let stranger = new_client().await;
    let host_id = running.host.new_offer(now(), 300, vec![]).unwrap().host_id;
    running.host.cancel_offers();

    // No grant, no offer open, nothing pending: the connection is closed, whatever is asked.
    let outcome = match stranger.connect(&host_id, &running.addrs).await {
        Ok(connection) => connection
            .call(Method::GET, "/oml/v0/host", None)
            .await
            .map(|_| ()),
        Err(e) => Err(e),
    };
    let error = outcome.unwrap_err();
    assert!(
        matches!(
            error,
            ClientError::ClosedByHost | ClientError::Unreachable(_)
        ),
        "{error:?}"
    );

    // With an offer open the app may come, but only for pairing: anything else is closed
    // without an answer.
    let _offer = running.offer();
    let connection = stranger.connect(&host_id, &running.addrs).await.unwrap();
    let error = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap_err();
    assert!(matches!(error, ClientError::ClosedByHost), "{error:?}");

    stranger.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_grant_that_ends_closes_the_apps_connections() {
    let running = start(ServeLimits::default()).await;

    // The app ends its own grant: answered, then closed; later requests get grant_revoked.
    let client = new_client().await;
    let connection = paired(&running, &client).await;
    connection
        .call(Method::DELETE, "/oml/v0/grant", None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(running.server.connections(), 0);
    let host_id = *connection.host_id();
    let again = client.connect(&host_id, &running.addrs).await.unwrap();
    let error = again
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap_err();
    assert!(needs_pairing_again(&error), "{error:?}");
    client.close().await;

    // The user revokes: the program calls revoke and close_app, and the app is cut off.
    let client = new_client().await;
    let connection = paired(&running, &client).await;
    assert!(running.host.revoke(&client.id(), now()));
    running.server.close_app(&client.id());
    let error = connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap_err();
    assert!(needs_pairing_again(&error), "{error:?}");
    client.close().await;

    // The change the server made itself (the app ending its grant) was handed over to be
    // saved; what the program did through the host's own calls is the program's to save.
    let saved = running.saved.lock().unwrap().clone();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].grants.is_empty());
    assert_eq!(saved[0].ended.len(), 1);
    assert_eq!(running.host.saved().ended.len(), 2);
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_keeps_to_its_limits() {
    let limits = ServeLimits {
        connections_per_app: 1,
        request: Duration::from_millis(400),
        ..ServeLimits::default()
    };
    let running = start(limits).await;
    let client = new_client().await;
    let connection = paired(&running, &client).await;
    let host_id = *connection.host_id();

    // A second connection from the same app is one too many.
    let second = client.connect(&host_id, &running.addrs).await;
    let outcome = match second {
        Ok(second) => second
            .call(Method::GET, "/oml/v0/grant", None)
            .await
            .map(|_| ()),
        Err(e) => Err(e),
    };
    assert!(outcome.is_err());
    // The first is untouched.
    connection
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap();

    // A request that doesn't arrive within the time for one is dropped: the stream ends
    // with no answer, and the connection stays.
    let offer = running.offer();
    let key = oml_transport::generate_key();
    let slow = oml_transport::bind(Role::App, &key, &[]).await.unwrap();
    let raw = oml_transport::connect(
        &slow,
        &offer.host_id,
        &running.addrs,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    let (mut send, mut recv) = raw.open_bi().await.unwrap();
    send.write_all(b"POST /oml/v0/pair HTTP/1.1\r\nContent-Length: 10\r\n\r\n12345")
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(4096))
        .await
        .expect("the host gives up on the request");
    assert!(answer.map_or(true, |bytes| bytes.is_empty()));
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
    // The same connection still takes a request.
    let (mut send, mut recv) = raw.open_bi().await.unwrap();
    send.write_all(b"GET /oml/v0/pair HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    let answer = recv.read_to_end(4096).await.unwrap();
    assert!(
        answer.starts_with(b"HTTP/1.1 405"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    slow.close().await;

    client.close().await;
    running.server.shutdown().await;
}

/// Whether the host lets this connection ask for pairing: it answers a pairing request that
/// says nothing (`invalid_request`), or closes without an answer.
async fn let_in(connection: &oml_client::HostConnection) -> bool {
    match connection
        .call(Method::POST, "/oml/v0/pair", Some(&json!({})))
        .await
    {
        Err(ClientError::Api(e)) => {
            assert_eq!(e.kind, ErrorType::InvalidRequest);
            true
        }
        Err(ClientError::ClosedByHost | ClientError::Unreachable(_) | ClientError::CutOff) => false,
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_cannot_take_the_places_of_paired_apps() {
    let limits = ServeLimits {
        connections: 3,
        unpaired_connections: 1,
        ..ServeLimits::default()
    };
    let running = start(limits).await;
    let client = new_client().await;
    // Pairing happens on a connection let in without a grant. Once the app is paired, the
    // connection no longer holds the one place for unpaired apps.
    let first = paired(&running, &client).await;
    let host_id = *first.host_id();
    let _offer = running.offer();

    let stranger = new_client().await;
    let held = stranger.connect(&host_id, &running.addrs).await.unwrap();
    assert!(
        let_in(&held).await,
        "the place was not given back by pairing"
    );
    // The stranger holds it now: a second one is refused.
    let other = new_client().await;
    let refused = match other.connect(&host_id, &running.addrs).await {
        Ok(connection) => !let_in(&connection).await,
        Err(_) => true,
    };
    assert!(refused, "a second connection without a grant was let in");

    // The paired app still gets in, up to the limit on all connections.
    let second = client.connect(&host_id, &running.addrs).await.unwrap();
    second
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap();
    assert_eq!(running.server.connections(), 3);
    let third = match client.connect(&host_id, &running.addrs).await {
        Ok(connection) => connection
            .call(Method::GET, "/oml/v0/grant", None)
            .await
            .map(|_| ()),
        Err(e) => Err(e),
    };
    assert!(third.is_err(), "a connection past the limit was served");
    first
        .call(Method::GET, "/oml/v0/grant", None)
        .await
        .unwrap();

    client.close().await;
    stranger.close().await;
    other.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nine_apps_pair_one_after_another_on_connections_that_stay_open() {
    // Eight places for unpaired apps: a ninth pairing works only if each paired app gave
    // its place back.
    let running = start(ServeLimits::default()).await;
    let mut kept = Vec::new();
    for _ in 0..9 {
        let client = new_client().await;
        let connection = paired(&running, &client).await;
        running.host.cancel_offers();
        kept.push((client, connection));
    }
    assert_eq!(running.server.connections(), 9);
    for (_, connection) in &kept {
        connection
            .call(Method::GET, "/oml/v0/grant", None)
            .await
            .unwrap();
    }
    for (client, _) in kept {
        client.close().await;
    }
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_who_does_not_pair_loses_the_place() {
    let limits = ServeLimits {
        unpaired_connections: 1,
        unpaired_life: Duration::from_millis(300),
        ..ServeLimits::default()
    };
    let running = start(limits).await;
    let offer = running.offer();

    // A stranger connects and only sends requests that pair nothing.
    let stranger = new_client().await;
    let idle = stranger
        .connect(&offer.host_id, &running.addrs)
        .await
        .unwrap();
    assert!(let_in(&idle).await);
    assert_eq!(running.server.connections(), 1);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(running.server.connections(), 0);
    assert!(!let_in(&idle).await, "the stranger's connection was kept");

    // The place is free: an app pairs, and waits for the user for longer than that life
    // without being closed.
    let client = new_client().await;
    let connection = client.connect_to_offer(&offer, now()).await.unwrap();
    let pending = connection
        .pair(&offer, &app_manifest(), now())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(running.server.connections(), 1);
    let waiting = running.host.pending(now());
    running.host.refuse(&waiting[0].pending_id, now()).unwrap();
    // The outcome is read on the same connection, which then goes too.
    let state = connection
        .wait_for_pairing(&pending, Duration::from_millis(20))
        .await
        .unwrap();
    assert!(matches!(state, PairingState::Refused), "{state:?}");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(running.server.connections(), 0);

    client.close().await;
    stranger.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_is_read_only_as_far_as_the_asker_may_send() {
    let running = start(ServeLimits::default()).await;
    let offer = running.offer();
    let stranger = new_client().await;
    let big = json!({"manifest": {"x": "y".repeat(100_000)}, "proof": "p"});

    // On the pairing path a stranger may send 64 KiB: more is refused by name.
    let connection = stranger
        .connect(&offer.host_id, &running.addrs)
        .await
        .unwrap();
    assert!(let_in(&connection).await);
    let error = connection
        .call(Method::POST, "/oml/v0/pair", Some(&big))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ClientError::Api(e) if e.kind == ErrorType::PayloadTooLarge),
        "{error:?}"
    );
    // Anywhere else a stranger is owed no answer, and nothing of the body is waited for:
    // the connection closes although the request never ends.
    let key = oml_transport::generate_key();
    let raw_app = oml_transport::bind(Role::App, &key, &[]).await.unwrap();
    let raw = oml_transport::connect(
        &raw_app,
        &offer.host_id,
        &running.addrs,
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    let (mut send, mut recv) = raw.open_bi().await.unwrap();
    send.write_all(b"POST /oml/v0/grant HTTP/1.1\r\nContent-Length: 1000000\r\n\r\nab")
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(4096))
        .await
        .expect("the host closes");
    assert!(answer.map_or(true, |bytes| bytes.is_empty()));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );

    raw_app.close().await;
    stranger.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_past_the_limit_on_a_connection_wait_their_turn() {
    let limits = ServeLimits {
        requests_per_connection: 2,
        request: Duration::from_millis(700),
        ..ServeLimits::default()
    };
    let running = start(limits).await;
    let offer = running.offer();
    let key = oml_transport::generate_key();
    let app = oml_transport::bind(Role::App, &key, &[]).await.unwrap();
    let raw = oml_transport::connect(&app, &offer.host_id, &running.addrs, Duration::from_secs(5))
        .await
        .unwrap();
    let ask = b"GET /oml/v0/pair HTTP/1.1\r\n\r\n";

    // With nothing else going on, an answer comes at once.
    let (mut send, mut recv) = raw.open_bi().await.unwrap();
    let started = std::time::Instant::now();
    send.write_all(ask).await.unwrap();
    assert!(
        recv.read_to_end(4096)
            .await
            .unwrap()
            .starts_with(b"HTTP/1.1 405")
    );
    let alone = started.elapsed();

    // Two requests that never finish take both turns. A third waits until the host gives
    // up on one of them, and is then answered.
    let mut stalled = Vec::new();
    for _ in 0..2 {
        let (mut send, recv) = raw.open_bi().await.unwrap();
        send.write_all(b"POST /oml/v0/pair HTTP/1.1\r\nContent-Length: 10\r\n\r\n1")
            .await
            .unwrap();
        stalled.push((send, recv));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (mut send, mut recv) = raw.open_bi().await.unwrap();
    let started = std::time::Instant::now();
    send.write_all(ask).await.unwrap();
    assert!(
        recv.read_to_end(4096)
            .await
            .unwrap()
            .starts_with(b"HTTP/1.1 405")
    );
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(400),
        "{waited:?}, alone {alone:?}"
    );
    assert!(alone < Duration::from_millis(400), "{alone:?}");

    app.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handshake_that_takes_too_long_is_dropped() {
    // No handshake finishes in a nanosecond: every one runs into the limit.
    let limits = ServeLimits {
        handshake: Duration::from_nanos(1),
        ..ServeLimits::default()
    };
    let running = start(limits).await;
    let offer = running.offer();
    let quick = oml_client::Timeouts {
        connect: Duration::from_secs(2),
        response: Duration::from_secs(2),
        ..oml_client::Timeouts::default()
    };
    let client = Client::with_timeouts(&oml_client::generate_key(), quick)
        .await
        .unwrap();
    let outcome = match client.connect(&offer.host_id, &running.addrs).await {
        Ok(connection) => connection
            .call(Method::POST, "/oml/v0/pair", Some(&json!({})))
            .await
            .map(|_| ()),
        Err(e) => Err(e),
    };
    let error = outcome.unwrap_err();
    assert!(!matches!(error, ClientError::Api(_)), "{error:?}");
    assert_eq!(running.server.connections(), 0);
    client.close().await;
    running.server.shutdown().await;
}
