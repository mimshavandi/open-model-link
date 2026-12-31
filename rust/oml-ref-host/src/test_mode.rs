//! Test mode: the conformance suite's loopback test binding and its controls
//! (conformance/README.md). **For testing only.**
//!
//! In this mode any program on the computer can act as any app, by naming the app in a
//! header. So the mode is a separate command that shares nothing with a real run: it opens no
//! iroh endpoint and no state folder, pairs with nobody, holds only the grants of a grants
//! fixture, and listens on a loopback address only. The feature that compiles it can't be
//! part of a release build (see `main.rs`).

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use oml_host::{
    Backend, BackendFuture, ChatAnswer, ChatLimits, EmbeddingsFuture, Grant, GrantCapability, Hold,
    Host, HostConfig, Model, Peer, Reply, RequestOptions, Saved, answer_ticket,
};
use oml_proto::EndpointId;
use oml_transport::Body;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::state::at;

const FORMAT: &str = "oml-conformance-grants/0.1";

#[derive(Debug, PartialEq)]
pub struct Options {
    grants: PathBuf,
    port: u16,
    bind: IpAddr,
}

pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let (mut grants, mut port, mut bind) = (None, None, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = |what: &str| rest.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--grants" => grants = Some(PathBuf::from(value("a grants fixture")?)),
            "--port" => {
                let text = value("a port")?;
                port = Some(text.parse().map_err(|_| format!("{text} is not a port"))?);
            }
            "--bind" => {
                let text = value("127.0.0.1 or ::1")?;
                bind = text
                    .parse()
                    .map_err(|_| format!("{text} is not an address"))?;
            }
            other => return Err(format!("unknown test-mode option {other}")),
        }
    }
    // Only these two literals, as the suite does: a name can resolve elsewhere, and another
    // 127.x address is not what the suite calls.
    if bind != IpAddr::V4(Ipv4Addr::LOCALHOST) && bind != IpAddr::V6(Ipv6Addr::LOCALHOST) {
        return Err("test mode listens on 127.0.0.1 or ::1 only".into());
    }
    Ok(Options {
        grants: grants.ok_or("test-mode needs --grants <fixture>")?,
        port: port.ok_or("test-mode needs --port <port>")?,
        bind,
    })
}

/// The grants of a fixture, and one model for every model id it binds.
fn load(fixture: &Value, now: u64) -> Result<(Saved, Vec<Model>), String> {
    if fixture["format"] != json!(FORMAT) {
        return Err(format!("the grants fixture is not in the format {FORMAT}"));
    }
    let roles = fixture["grants"]
        .as_object()
        .ok_or("the grants fixture has no grants")?;
    let mut grants = Vec::new();
    let mut models = BTreeMap::new();
    for (role, grant) in roles {
        let problem = |what: &str| format!("the grant {role:?} {what}");
        let app_id = grant["app_id"]
            .as_str()
            .ok_or_else(|| problem("has no app_id"))?;
        let declared = grant["manifest"]["capabilities"]
            .as_array()
            .ok_or_else(|| problem("has no manifest capabilities"))?;
        let approved = grant["capabilities"]
            .as_object()
            .ok_or_else(|| problem("has no capabilities"))?;
        if !grant["expires_at"].is_null() {
            return Err(problem("has an expiry, which this test mode does not read"));
        }
        let mut capabilities = Vec::new();
        for capability in declared {
            let (Some(id), Some(kind)) = (capability["id"].as_str(), capability["type"].as_str())
            else {
                return Err(problem("has a capability without an id or a type"));
            };
            // A capability not listed was refused by the user: it is not in the grant.
            let Some(bound) = approved.get(id) else {
                continue;
            };
            let bound: Vec<String> = serde_json::from_value(bound.clone())
                .map_err(|_| problem("binds something that is not a list of model ids"))?;
            for model in &bound {
                models
                    .entry(model.clone())
                    .or_insert_with(|| kind.to_owned());
            }
            capabilities.push(GrantCapability {
                id: id.to_owned(),
                kind: kind.to_owned(),
                models: bound,
            });
        }
        grants.push(Grant {
            grant_id: format!("test-{role}"),
            app_id: app_id.to_owned(),
            manifest: grant["manifest"].clone(),
            capabilities,
            limits: serde_json::from_value(grant["limits"].clone())
                .map_err(|e| problem(&format!("has limits that can't be read: {e}")))?,
            created_at: now,
            expires_at: None,
        });
    }
    let models = models
        .into_iter()
        .map(|(id, kind)| serde_json::from_value(json!({ "id": id, "type": kind })))
        .collect::<Result<Vec<Model>, _>>()
        .map_err(|e| e.to_string())?;
    let saved = Saved {
        grants,
        ended: Vec::new(),
    };
    Ok((saved, models))
}

/// The model of the test mode: it says the same few words to every request, so that the
/// suite can check the host's side of chat without a model.
struct Echo;

const ECHO_SAYS: [&str; 4] = ["Hello", " from", " the", " test host."];

impl Backend for Echo {
    fn embeddings(&self, request: Value) -> EmbeddingsFuture<'_> {
        Box::pin(async move {
            let texts: Vec<&str> = match &request["input"] {
                Value::Array(texts) => texts.iter().filter_map(Value::as_str).collect(),
                text => text.as_str().into_iter().collect(),
            };
            // Four numbers from the text's bytes: the same text, the same vector.
            let data: Vec<Value> = texts
                .iter()
                .map(|text| {
                    let mut sums = [0u32; 4];
                    for (index, byte) in text.bytes().enumerate() {
                        sums[index % 4] += u32::from(byte);
                    }
                    json!({ "embedding": sums.map(|sum| f64::from(sum % 1000) / 1000.0) })
                })
                .collect();
            Ok(json!({ "data": data,
                "usage": { "prompt_tokens": texts.len(), "total_tokens": texts.len() } }))
        })
    }

    fn chat(&self, request: Value) -> BackendFuture<'_> {
        Box::pin(async move {
            let asked = request["messages"].as_array().map_or(0, Vec::len);
            let usage = json!({ "prompt_tokens": asked, "completion_tokens": ECHO_SAYS.len(),
                "total_tokens": asked + ECHO_SAYS.len() });
            if request["stream"] != json!(true) {
                return Ok(ChatAnswer::Whole(json!({
                    "id": "chatcmpl-echo",
                    "choices": [{ "index": 0, "finish_reason": "stop",
                        "message": { "role": "assistant", "content": ECHO_SAYS.concat() } }],
                    "usage": usage,
                })));
            }
            let chunk = |delta: Value, finish: Value| {
                json!({ "id": "chatcmpl-echo",
                    "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }] })
            };
            let mut chunks: Vec<Value> = ECHO_SAYS
                .iter()
                .map(|word| chunk(json!({ "role": "assistant", "content": word }), Value::Null))
                .collect();
            chunks.push(chunk(json!({}), json!("stop")));
            if request["stream_options"]["include_usage"] == json!(true) {
                chunks.push(json!({ "id": "chatcmpl-echo", "choices": [], "usage": usage }));
            }
            let (sender, receiver) = tokio::sync::mpsc::channel(chunks.len());
            for chunk in chunks {
                // The channel has room for all of them.
                let _ = sender.try_send(Ok(chunk));
            }
            Ok(ChatAnswer::Stream(receiver))
        })
    }

    fn report(&self, problem: &str) {
        eprintln!("test model: {problem}");
    }
}

/// A request this binding does not answer: the connection closes with nothing written.
#[derive(Debug)]
struct NoAnswer;

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("closed without an answer")
    }
}

impl std::error::Error for NoAnswer {}

fn respond(
    status: StatusCode,
    body: Option<&Value>,
    allow: Option<&'static str>,
) -> Response<Body> {
    let mut response = match body {
        Some(json) => {
            let mut response = Response::new(Body::full(Bytes::from(json.to_string())));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            );
            response
        }
        None => Response::new(Body::empty()),
    };
    *response.status_mut() = status;
    if let Some(allow) = allow {
        response
            .headers_mut()
            .insert(header::ALLOW, header::HeaderValue::from_static(allow));
    }
    response
}

async fn answer(
    host: Arc<Host>,
    listening_on: SocketAddr,
    request: Request<Incoming>,
) -> Result<Response<Body>, NoAnswer> {
    let (head, mut body) = request.into_parts();
    let text = |name: &str| head.headers.get(name).and_then(|v| v.to_str().ok());
    // A browser sends Origin. A Host other than this address and port is how a page reaches
    // a local server through a name it controls (DNS rebinding).
    if head.headers.contains_key(header::ORIGIN)
        || head.headers.get_all(header::HOST).iter().count() != 1
        || text("host") != Some(listening_on.to_string().as_str())
    {
        return Err(NoAnswer);
    }
    let most = host
        .max_request_bytes()
        .max(oml_proto::manifest::MAX_PAIR_BODY_BYTES)
        + 1;
    let mut bytes = Vec::new();
    while bytes.len() < most {
        match body.frame().await {
            Some(Ok(frame)) => {
                if let Some(data) = frame.data_ref() {
                    let room = most - bytes.len();
                    bytes.extend_from_slice(&data[..data.len().min(room)]);
                }
            }
            Some(Err(_)) => return Err(NoAnswer),
            None => break,
        }
    }
    let now = oml_host::time::unix_now();
    let path = head.uri.path();
    if let Some(control) = path.strip_prefix("/oml-test/v0/") {
        return Ok(match (&head.method, control) {
            (&Method::GET, "controls") => respond(
                StatusCode::OK,
                Some(&json!({"controls": ["queue-hold", "revoke"]})),
                None,
            ),
            (&Method::POST, "queue-hold") => {
                let hold = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|body| {
                        let wait = &body["estimated_wait_ms"];
                        let estimated_wait_ms = match wait.as_u64() {
                            Some(ms) => Some(ms),
                            None if wait.is_null() => None,
                            None => return None,
                        };
                        Some(Hold {
                            position: body["position"].as_u64()?,
                            estimated_wait_ms,
                        })
                    });
                match hold {
                    Some(hold) => {
                        host.hold(Some(hold));
                        respond(StatusCode::NO_CONTENT, None, None)
                    }
                    None => respond(StatusCode::BAD_REQUEST, None, None),
                }
            }
            (&Method::DELETE, "queue-hold") => {
                host.hold(None);
                respond(StatusCode::NO_CONTENT, None, None)
            }
            (&Method::POST, "revoke") => {
                let app = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|body| body["app_id"].as_str()?.parse::<EndpointId>().ok());
                match app {
                    Some(app) => {
                        host.revoke(&app, now);
                        respond(StatusCode::NO_CONTENT, None, None)
                    }
                    None => respond(StatusCode::BAD_REQUEST, None, None),
                }
            }
            _ => respond(StatusCode::NOT_FOUND, None, None),
        });
    }
    // The header stands in for the endpoint id a real connection proves. It proves nothing.
    let app = text("oml-test-app")
        .and_then(|id| id.parse::<EndpointId>().ok())
        .ok_or(NoAnswer)?;
    let path = head.uri.path_and_query().map_or("/", |p| p.as_str());
    let peer = Peer { app, addr: None };
    let options = RequestOptions::from_headers(text("oml-max-wait"), text("oml-queue-events"));
    let handled = host.handle_with(peer, head.method.as_str(), path, options, &bytes, now);
    if let Some(ticket) = handled.ticket {
        let clock = oml_host::time::unix_now;
        return Ok(answer_ticket(host, Arc::new(Echo), ticket, ChatLimits::default(), clock).await);
    }
    match handled.reply {
        Reply::NoAnswer => Err(NoAnswer),
        Reply::Answer {
            status,
            body,
            allow,
            retry_after_secs,
        } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let mut response = respond(status, body.as_ref(), allow);
            if let Some(seconds) = retry_after_secs {
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, header::HeaderValue::from(seconds));
            }
            Ok(response)
        }
    }
}

pub async fn run(options: &Options) -> Result<(), String> {
    let text = std::fs::read(&options.grants).map_err(|e| at(&options.grants, e))?;
    let fixture: Value = serde_json::from_slice(&text).map_err(|e| at(&options.grants, e))?;
    let (saved, models) =
        load(&fixture, oml_host::time::unix_now()).map_err(|e| at(&options.grants, e))?;
    // A key made for this run and kept nowhere: the test host has an id and no endpoint.
    let config = HostConfig {
        host_id: oml_transport::id_of_key(&oml_transport::generate_key()),
        name: "Reference host (test mode)".to_owned(),
        implementation_name: "oml-ref-host".to_owned(),
        implementation_version: env!("CARGO_PKG_VERSION").to_owned(),
        models,
        max_request_bytes: 1024 * 1024,
        serves_chat: true,
        chat_slots: 1,
    };
    let host = Arc::new(Host::new(config, saved)?);
    let listener = TcpListener::bind(SocketAddr::new(options.bind, options.port))
        .await
        .map_err(|e| format!("can't listen on {}:{}: {e}", options.bind, options.port))?;
    let listening_on = listener.local_addr().map_err(|e| e.to_string())?;
    println!(
        "TEST MODE. Any program on this computer can act as any app. No real pairing, no \
         real grants, loopback only. Never run this where real apps can reach it."
    );
    println!("listening on http://{listening_on}");
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let host = host.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(|request| {
                let host = host.clone();
                async move {
                    // An error here makes hyper drop the connection with nothing written,
                    // which is what "closes without an answer" asks for.
                    answer(host, listening_on, request).await
                }
            });
            let _: Result<(), _> = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn test_mode_listens_on_loopback_only() {
        let options = parse_args(&args(&["--grants", "g.json", "--port", "8765"])).unwrap();
        assert_eq!(options.bind, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(parse_args(&args(&["--grants", "g", "--port", "1", "--bind", "::1"])).is_ok());
        for elsewhere in ["0.0.0.0", "127.0.0.2", "192.168.1.20", "::", "localhost"] {
            let asked = parse_args(&args(&[
                "--grants", "g", "--port", "1", "--bind", elsewhere,
            ]));
            assert!(asked.is_err(), "{elsewhere}");
        }
        assert!(parse_args(&args(&["--port", "1"])).is_err());
        assert!(parse_args(&args(&["--grants", "g"])).is_err());
    }

    #[test]
    fn a_fixture_gives_the_approved_capabilities_and_their_models() {
        let fixture = json!({"format": FORMAT, "grants": {"primary": {
            "app_id": "ab".repeat(32),
            "manifest": {"oml": "0.1", "app": {"name": "A"}, "purpose": "P", "capabilities": [
                {"id": "chat-main", "type": "chat", "purpose": "p"},
                {"id": "chat-unbound", "type": "chat", "purpose": "p"},
                {"id": "chat-refused", "type": "chat", "purpose": "p"},
                {"id": "embed", "type": "embeddings", "purpose": "p"}]},
            "capabilities": {"chat-main": ["echo-1"], "chat-unbound": [], "embed": ["echo-embed-1"]},
            "limits": {"requests_per_minute": 600, "max_concurrent_requests": 8,
                "max_queued_jobs": 1, "max_job_segments": 0, "max_job_hours": 0,
                "long_jobs_window": "any_time", "run_on_battery": false},
            "expires_at": null}}});
        let (saved, models) = load(&fixture, 5).unwrap();
        let ids: Vec<&str> = saved.grants[0]
            .capabilities
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["chat-main", "chat-unbound", "embed"]);
        let kinds: Vec<(&str, &str)> = models
            .iter()
            .map(|m| (m.id.as_str(), m.kind.as_str()))
            .collect();
        assert_eq!(kinds, [("echo-1", "chat"), ("echo-embed-1", "embeddings")]);
        assert!(load(&json!({"format": "other", "grants": {}}), 5).is_err());
    }
}
