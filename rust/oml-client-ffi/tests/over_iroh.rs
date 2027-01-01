//! The interface the bindings are made from, used from Rust as Swift or Kotlin would use
//! it, against a host served over iroh on loopback with a made-up model server: pairing from
//! offer text, the calls, a streamed chat, cancelling, and the errors.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oml_client_ffi::{
    ChatEvent, HostLink, OmlClient, OmlError, PairingOutcome, generate_key, needs_pairing_again,
    parse_offer,
};
use oml_host::{
    Approval, Backend, BackendFuture, ChatAnswer, EmbeddingsFuture, Host, HostConfig, Limits,
    Model, Saved, ServeLimits, Server,
};
use oml_transport::Role;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const MANIFEST: &str = r#"{"oml":"0.1","app":{"name":"Test App"},"purpose":"Tests.",
    "capabilities":[{"id":"writer","type":"chat","purpose":"Writes."}]}"#;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A model server that says "Hello there." in two chunks. With `slow`, it stops after the
/// first until the request is cancelled.
#[derive(Default)]
struct Fake {
    slow: AtomicBool,
    cancelled: Arc<AtomicUsize>,
}

impl Backend for Fake {
    fn embeddings(&self, _request: Value) -> EmbeddingsFuture<'_> {
        Box::pin(async { Ok(json!({ "data": [] })) })
    }

    fn chat(&self, _request: Value) -> BackendFuture<'_> {
        Box::pin(async move {
            let (tx, rx) = mpsc::channel(1);
            let slow = self.slow.load(Ordering::Relaxed);
            let cancelled = self.cancelled.clone();
            tokio::spawn(async move {
                let chunk = |delta: Value, finish: Value| {
                    json!({ "object": "chat.completion.chunk",
                        "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
                };
                let first = json!({ "role": "assistant", "content": "Hello" });
                if tx.send(Ok(chunk(first, Value::Null))).await.is_err() {
                    return;
                }
                if slow {
                    tx.closed().await;
                    cancelled.fetch_add(1, Ordering::Relaxed);
                    return;
                }
                let _ = tx
                    .send(Ok(chunk(json!({ "content": " there." }), Value::Null)))
                    .await;
                let _ = tx.send(Ok(chunk(json!({}), json!("stop")))).await;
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
}

async fn start() -> Running {
    let key = oml_transport::generate_key();
    let endpoint = oml_transport::bind(Role::Host, &key, &["127.0.0.1:0".parse().unwrap()])
        .await
        .unwrap();
    let addrs = endpoint.bound_sockets();
    let models: Vec<Model> =
        serde_json::from_value(json!([{ "id": "small", "type": "chat" }])).unwrap();
    let config = HostConfig {
        host_id: oml_transport::id_of(&endpoint),
        name: "Test Host".into(),
        implementation_name: "oml-client-ffi tests".into(),
        implementation_version: "0".into(),
        models,
        max_request_bytes: 64 * 1024,
        serves_chat: true,
        chat_slots: 1,
    };
    let host = Arc::new(Host::new(config, Saved::default()).unwrap());
    let fake = Arc::new(Fake::default());
    let limits = ServeLimits::default();
    let server = Server::start(host.clone(), endpoint, limits, Some(fake.clone()), || {});
    Running {
        host,
        server,
        addrs,
        fake,
    }
}

impl Running {
    fn offer_text(&self) -> String {
        self.host
            .new_offer(now(), 300, self.addrs.clone())
            .unwrap()
            .to_uri()
    }

    /// The person at the host approves the one waiting request, when it shows `phrase`.
    fn approve(&self, phrase: &str) {
        let waiting = self.host.pending(now());
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].phrase.to_string(), phrase);
        let approval = Approval {
            capabilities: BTreeMap::from([("writer".to_owned(), vec!["small".to_owned()])]),
            limits: Limits::default(),
            expires_at: None,
        };
        self.host
            .approve(&waiting[0].pending_id, approval, now())
            .unwrap();
    }
}

/// Pairs a new client, and returns it with a link made as an app does later: from the saved
/// host id and addresses.
async fn paired(running: &Running) -> (Arc<OmlClient>, Arc<HostLink>) {
    let client = OmlClient::start(generate_key()).await.unwrap();
    let pairing = client
        .pair(running.offer_text(), MANIFEST.into())
        .await
        .unwrap();
    running.approve(&pairing.phrase());
    assert!(matches!(
        pairing.wait().await.unwrap(),
        PairingOutcome::Approved { .. }
    ));
    let link = client
        .connect(pairing.host_id(), pairing.addresses())
        .await
        .unwrap();
    (client, link)
}

fn ask() -> String {
    json!({ "model": "writer", "messages": [{ "role": "user", "content": "Say hello." }] })
        .to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_pairs_from_offer_text_and_chats() {
    let running = start().await;
    let offer = running.offer_text();
    let info = parse_offer(offer.clone()).unwrap();
    assert_eq!(info.host_name.as_deref(), Some("Test Host"));
    assert_eq!(info.addresses.len(), running.addrs.len());

    let client = OmlClient::start(generate_key()).await.unwrap();
    let pairing = client.pair(offer, MANIFEST.into()).await.unwrap();
    assert_eq!(pairing.host_id(), info.host_id);
    assert_eq!(pairing.phrase().len(), 7, "{}", pairing.phrase());
    running.approve(&pairing.phrase());
    let PairingOutcome::Approved { grant_json } = pairing.wait().await.unwrap() else {
        panic!("not approved");
    };
    let grant: Value = serde_json::from_str(&grant_json).unwrap();
    assert_eq!(grant["app_id"], client.app_id());
    assert_eq!(grant["capabilities"][0]["models"], json!(["small"]));

    // The connection of the pairing goes on working.
    let link = pairing.link();
    let reply = link
        .call("GET".into(), "/oml/v0/host".into(), None)
        .await
        .unwrap();
    assert_eq!(reply.status, 200);
    let host: Value = serde_json::from_str(&reply.json).unwrap();
    assert_eq!(host["name"], "Test Host");
    assert!(reply.timings.total_ms >= reply.timings.first_byte_ms);

    // Later, from what the app saved.
    let link = client
        .connect(pairing.host_id(), pairing.addresses())
        .await
        .unwrap();
    assert_eq!(link.host_id(), info.host_id);
    let answer = link.chat(ask(), None, None).await.unwrap();
    let mut text = String::new();
    let mut finish = Value::Null;
    while let Some(event) = answer.next().await.unwrap() {
        let ChatEvent::Chunk { text: piece, json } = event else {
            panic!("nothing was waiting");
        };
        text.push_str(piece.as_deref().unwrap_or(""));
        let chunk: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(chunk["model"], "small");
        if !chunk["choices"][0]["finish_reason"].is_null() {
            finish = chunk["choices"][0]["finish_reason"].clone();
        }
    }
    assert_eq!(text, "Hello there.");
    assert_eq!(finish, "stop");
    // After the end there is nothing more, and the timings are final.
    assert_eq!(answer.next().await.unwrap(), None);
    let timings = answer.timings();
    assert!(timings.total_ms >= timings.first_byte_ms);
    assert_eq!(timings.queue_estimate_ms, None);

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_an_answer_stops_the_work_on_the_host() {
    let running = start().await;
    let (client, link) = paired(&running).await;
    running.fake.slow.store(true, Ordering::Relaxed);

    // While `next` waits for the second chunk.
    let answer = link.chat(ask(), None, None).await.unwrap();
    assert!(matches!(
        answer.next().await.unwrap(),
        Some(ChatEvent::Chunk { .. })
    ));
    let waiting = {
        let answer = answer.clone();
        tokio::spawn(async move { answer.next().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    answer.cancel();
    assert_eq!(waiting.await.unwrap(), Err(OmlError::Cancelled));
    assert_eq!(answer.next().await, Err(OmlError::Cancelled));

    // With no `next` waiting, and by letting go of the object.
    let answer = link.chat(ask(), None, None).await.unwrap();
    assert!(answer.next().await.unwrap().is_some());
    answer.cancel();
    answer.cancel();
    let answer = link.chat(ask(), None, None).await.unwrap();
    assert!(answer.next().await.unwrap().is_some());
    drop(answer);

    // By cancelling the `next` that waits, as a cancelled task in Swift or Kotlin does.
    let answer = link.chat(ask(), None, None).await.unwrap();
    assert!(answer.next().await.unwrap().is_some());
    let waiting = {
        let answer = answer.clone();
        tokio::spawn(async move { answer.next().await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    waiting.abort();
    let _ = waiting.await;
    assert_eq!(answer.next().await, Err(OmlError::Cancelled));

    // By the limit on a whole answer.
    let answer = link.chat(ask(), None, Some(150)).await.unwrap();
    assert!(answer.next().await.unwrap().is_some());
    assert_eq!(answer.next().await, Err(OmlError::TimedOut));
    assert_eq!(answer.next().await, Ok(None));

    let started = Instant::now();
    while running.fake.cancelled.load(Ordering::Relaxed) < 5 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the host was told of {} of 5",
            running.fake.cancelled.load(Ordering::Relaxed)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    client.close().await;
    running.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_come_back_typed() {
    let running = start().await;
    let (client, link) = paired(&running).await;

    // The host's own errors, with the field they are about.
    let mut request: Value = serde_json::from_str(&ask()).unwrap();
    request["logit_bias"] = json!({});
    let error = link
        .chat(request.to_string(), None, None)
        .await
        .err()
        .unwrap();
    let OmlError::Host {
        kind,
        status,
        param,
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(
        (kind.as_str(), *status, param.as_deref()),
        ("unsupported_parameter", 400, Some("logit_bias"))
    );
    assert!(!needs_pairing_again(error));

    // What the app passed in.
    for bad in [
        link.chat("not json".into(), None, None).await.err(),
        link.call("GET".into(), "/oml/v0/host".into(), Some("{".into()))
            .await
            .err(),
        link.call("G E T".into(), "/oml/v0/host".into(), None)
            .await
            .err(),
        link.call("GET".into(), "oml/v0/host".into(), None)
            .await
            .err(),
        link.call("GET".into(), "/a b".into(), None).await.err(),
        client.connect("abc".into(), vec![]).await.err(),
        client
            .connect(link.host_id(), vec!["localhost:1".into()])
            .await
            .err(),
        client
            .pair(running.offer_text(), r#"{"oml":"0.1"}"#.into())
            .await
            .err(),
        OmlClient::start(vec![1, 2, 3]).await.err(),
    ] {
        assert!(
            matches!(bad, Some(OmlError::InvalidInput { .. })),
            "{bad:?}"
        );
    }

    // An offer that has run out is refused before anything is sent.
    let mut offer = running.host.new_offer(now(), 300, running.addrs.clone());
    offer.as_mut().unwrap().expires_at = now() - 1;
    let expired = client
        .pair(offer.unwrap().to_uri(), MANIFEST.into())
        .await
        .err();
    assert_eq!(expired, Some(OmlError::OfferExpired));

    // The person revokes the app: the next call says to pair again.
    let app = client.app_id().parse().unwrap();
    assert!(running.host.revoke(&app, now()));
    running.server.close_app(&app);
    let error = match client
        .connect(link.host_id(), running_addrs(&running))
        .await
    {
        Ok(link) => link
            .call("GET".into(), "/oml/v0/grant".into(), None)
            .await
            .err()
            .unwrap(),
        Err(error) => error,
    };
    assert!(needs_pairing_again(error.clone()), "{error:?}");

    client.close().await;
    running.server.shutdown().await;
}

fn running_addrs(running: &Running) -> Vec<String> {
    running.addrs.iter().map(ToString::to_string).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_or_abandoned_request_is_not_a_grant() {
    let running = start().await;
    let client = OmlClient::start(generate_key()).await.unwrap();
    let pairing = client
        .pair(running.offer_text(), MANIFEST.into())
        .await
        .unwrap();
    let waiting = running.host.pending(now());
    running.host.refuse(&waiting[0].pending_id, now()).unwrap();
    assert_eq!(pairing.wait().await.unwrap(), PairingOutcome::Refused);
    client.close().await;

    let client = OmlClient::start(generate_key()).await.unwrap();
    let pairing = client
        .pair(running.offer_text(), MANIFEST.into())
        .await
        .unwrap();
    assert_eq!(running.host.pending(now()).len(), 1);
    pairing.abandon().await.unwrap();
    assert!(running.host.pending(now()).is_empty());

    client.close().await;
    running.server.shutdown().await;
}

/// Swift and Kotlin free an object on a thread of their own, with no async runtime around.
#[test]
fn objects_can_be_let_go_outside_the_runtime() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let (running, client, link, answer) = runtime.block_on(async {
        let running = start().await;
        let (client, link) = paired(&running).await;
        running.fake.slow.store(true, Ordering::Relaxed);
        let answer = link.chat(ask(), None, None).await.unwrap();
        assert!(answer.next().await.unwrap().is_some());
        (running, client, link, answer)
    });
    // Only the client is let go, without `close`; the link and the answer are kept. The
    // host is told all the same, because the client closes its connections.
    std::thread::spawn(move || drop(client)).join().unwrap();
    runtime.block_on(async {
        let started = Instant::now();
        while running.fake.cancelled.load(Ordering::Relaxed) == 0 {
            assert!(started.elapsed() < Duration::from_secs(5));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // What was made from the client has ended with it.
        assert!(answer.next().await.is_err());
        assert!(
            link.call("GET".into(), "/oml/v0/host".into(), None)
                .await
                .is_err()
        );
    });
    // The rest, also on a thread of its own.
    std::thread::spawn(move || {
        drop(answer);
        drop(link);
    })
    .join()
    .unwrap();
    runtime.block_on(running.server.shutdown());
}
