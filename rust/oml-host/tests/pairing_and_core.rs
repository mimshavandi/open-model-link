//! The host state machine through its public calls: the pairing checks in their order, the
//! approval rules, the Core endpoints, and what happens when a grant ends.

use std::collections::BTreeMap;

use oml_host::{
    Approval, DecideError, ENDED_KEEP_SECS, Handled, Hold, Host, HostConfig, Limits, Model, Peer,
    Reply, Saved, Turn,
};
use oml_proto::EndpointId;
use oml_proto::offer::Offer;
use oml_proto::pairing::{CheckPhrase, ManifestDigest, parse_nonce, proof};
use serde_json::{Value, json};

const NOW: u64 = 1_800_000_000;
const HOST: EndpointId = EndpointId::from_bytes([1; 32]);
const APP: EndpointId = EndpointId::from_bytes([2; 32]);
const OTHER: EndpointId = EndpointId::from_bytes([3; 32]);

fn manifest() -> Value {
    json!({"oml": "0.1", "app": {"name": "Test App"}, "purpose": "Tests.", "capabilities": [
        {"id": "writer", "type": "chat", "purpose": "Writes.", "required": true, "constraints": {"languages": ["en"]}},
        {"id": "coder", "type": "chat", "purpose": "Codes.", "constraints": {"tool_calls": true}},
        {"id": "future", "type": "chat", "purpose": "Later.", "constraints": {"x-new": 1}},
    ]})
}

fn host() -> Host {
    host_serving(false)
}

fn host_serving(serves_chat: bool) -> Host {
    let models: Vec<Model> = serde_json::from_value(json!([
        {"id": "small", "type": "chat", "languages": ["en"], "context_tokens": 4096},
        {"id": "tools", "type": "chat", "languages": ["en", "de"], "tool_calls": true},
        {"id": "cloud", "type": "chat", "languages": ["en"], "runs_on_this_computer": false},
    ]))
    .unwrap();
    let config = HostConfig {
        host_id: HOST,
        name: "Test Host".into(),
        implementation_name: "oml-host tests".into(),
        implementation_version: "0".into(),
        models,
        max_request_bytes: 1024,
        serves_chat,
        chat_slots: 1,
    };
    Host::new(config, Saved::default()).unwrap()
}

fn call(host: &Host, app: EndpointId, method: &str, path: &str, body: &[u8], now: u64) -> Handled {
    host.handle(Peer { app, addr: None }, method, path, body, now)
}

fn status(handled: &Handled) -> u16 {
    match &handled.reply {
        Reply::Answer { status, .. } => *status,
        Reply::NoAnswer => 0,
    }
}

fn body(handled: &Handled) -> Value {
    match &handled.reply {
        Reply::Answer {
            body: Some(body), ..
        } => body.clone(),
        other => panic!("no body: {other:?}"),
    }
}

fn error_type(handled: &Handled) -> String {
    body(handled)["error"]["type"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn pair_body(offer: &Offer, app: &EndpointId, manifest: &Value) -> Vec<u8> {
    let proof = proof(&offer.secret, &HOST, app, &ManifestDigest::of(manifest));
    json!({"manifest": manifest, "proof": proof})
        .to_string()
        .into_bytes()
}

/// Pairs APP and approves `writer` with `small`.
fn paired() -> Host {
    let host = host();
    pair(&host);
    host
}

fn pair(host: &Host) {
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let accepted = call(
        host,
        APP,
        "POST",
        "/oml/v0/pair",
        &pair_body(&offer, &APP, &manifest()),
        NOW,
    );
    assert_eq!(status(&accepted), 202);
    let approval = Approval {
        capabilities: BTreeMap::from([
            ("writer".to_owned(), vec!["small".to_owned()]),
            ("future".to_owned(), vec![]),
        ]),
        limits: Limits::default(),
        expires_at: None,
    };
    host.approve(
        body(&accepted)["pending_id"].as_str().unwrap(),
        approval,
        NOW,
    )
    .unwrap();
}

const CHAT: &[u8] = br#"{"model":"writer","messages":[{"role":"user","content":"Hi."}]}"#;

fn accepted(host: &Host) -> oml_host::Ticket {
    let peer = Peer {
        app: APP,
        addr: None,
    };
    let options = oml_host::RequestOptions::default();
    host.handle_with(peer, "POST", "/v1/chat/completions", options, CHAT, NOW)
        .ticket
        .expect("accepted")
}

#[test]
fn work_for_the_model_server_is_refused_where_nobody_takes_the_ticket() {
    let host = host_serving(true);
    pair(&host);
    let refused = call(&host, APP, "POST", "/v1/chat/completions", CHAT, NOW);
    assert_eq!(status(&refused), 503);
    assert_eq!(error_type(&refused), "model_unavailable");
    // Nothing stays in the queue to hold up the next request.
    let ticket = accepted(&host);
    assert_eq!(host.turn(&ticket.id, NOW), Turn::Start);
}

#[test]
fn a_request_accepted_under_one_grant_does_not_run_under_the_next() {
    let host = host_serving(true);
    pair(&host);
    let running = accepted(&host);
    assert_eq!(host.turn(&running.id, NOW), Turn::Start);
    let waiting = accepted(&host);
    assert!(matches!(host.turn(&waiting.id, NOW), Turn::Wait { .. }));

    // The app pairs again and the user approves a new grant.
    pair(&host);
    assert_eq!(host.turn(&running.id, NOW), Turn::Gone);
    assert_eq!(host.turn(&waiting.id, NOW), Turn::Gone);
    let fresh = accepted(&host);
    assert_eq!(host.turn(&fresh.id, NOW), Turn::Start);
}

#[test]
fn a_held_queue_with_the_largest_position_counts_no_further() {
    let host = host_serving(true);
    pair(&host);
    host.hold(Some(Hold {
        position: u64::MAX,
        estimated_wait_ms: None,
    }));
    let first = accepted(&host);
    let second = accepted(&host);
    for ticket in [&first, &second] {
        assert_eq!(
            host.turn(&ticket.id, NOW),
            Turn::Wait {
                position: u64::MAX,
                estimated_wait_ms: None
            }
        );
    }
    assert_eq!(
        status(&call(&host, APP, "GET", "/oml/v0/queue", b"", NOW)),
        200
    );
}

#[test]
fn a_bound_model_the_host_no_longer_has_serves_nobody() {
    let host = host_serving(true);
    pair(&host);
    let mut saved = host.saved();
    for capability in &mut saved.grants[0].capabilities {
        if capability.id == "writer" {
            capability.models = vec!["removed".to_owned()];
        }
    }
    let host = {
        let models: Vec<Model> =
            serde_json::from_value(json!([{"id": "small", "type": "chat"}])).unwrap();
        let config = HostConfig {
            host_id: HOST,
            name: "Test Host".into(),
            implementation_name: "oml-host tests".into(),
            implementation_version: "0".into(),
            models,
            max_request_bytes: 1024,
            serves_chat: true,
            chat_slots: 1,
        };
        Host::new(config, saved).unwrap()
    };
    let peer = Peer {
        app: APP,
        addr: None,
    };
    for model in ["writer", "removed"] {
        let body = json!({"model": model, "messages": [{"role": "user", "content": "Hi."}]});
        let handled = host.handle_with(
            peer,
            "POST",
            "/v1/chat/completions",
            oml_host::RequestOptions::default(),
            body.to_string().as_bytes(),
            NOW,
        );
        assert!(handled.ticket.is_none());
        assert_eq!(status(&handled), 404, "{model}");
        assert_eq!(error_type(&handled), "capability_missing", "{model}");
    }
}

#[test]
fn a_stranger_gets_no_answer_unless_an_offer_is_open() {
    let host = host();
    assert!(!host.admits(&APP, NOW));
    for (method, path) in [
        ("GET", "/oml/v0/host"),
        ("POST", "/oml/v0/pair"),
        ("GET", "/oml/v0/pair/abc"),
    ] {
        assert_eq!(
            call(&host, APP, method, path, b"", NOW).reply,
            Reply::NoAnswer,
            "{method} {path}"
        );
    }
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    assert!(host.admits(&APP, NOW));
    // With an offer open, only the pairing request is served.
    assert_eq!(
        call(&host, APP, "GET", "/oml/v0/host", b"", NOW).reply,
        Reply::NoAnswer
    );
    assert_eq!(
        error_type(&call(&host, APP, "GET", "/oml/v0/pair", b"", NOW)),
        "method_not_allowed"
    );
    // Once the offer has expired, nothing is.
    assert!(offer.is_expired(NOW + 600));
    assert_eq!(
        call(&host, APP, "POST", "/oml/v0/pair", b"{}", NOW + 600).reply,
        Reply::NoAnswer
    );
}

#[test]
fn pairing_checks_come_in_the_order_of_the_specification() {
    let host = host();
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let pair = |body: &[u8]| call(&host, APP, "POST", "/oml/v0/pair", body, NOW);

    // Size first, even for a body that would pass every later check.
    let mut padded = manifest();
    padded["purpose"] = json!("x".repeat(70_000));
    assert_eq!(
        error_type(&pair(&pair_body(&offer, &APP, &padded))),
        "payload_too_large"
    );

    assert_eq!(error_type(&pair(b"not json")), "invalid_request");
    assert_eq!(
        error_type(&pair(br#"{"manifest": {"a": 1, "a": 2}, "proof": "x"}"#)),
        "invalid_request"
    );
    assert_eq!(
        error_type(&pair(br#"{"manifest": {}, "proof": "x", "more": 1}"#)),
        "invalid_request"
    );

    // A wrong proof: for another app's key, for another manifest, or just wrong.
    assert_eq!(
        error_type(&pair(&pair_body(&offer, &OTHER, &manifest()))),
        "pairing_failed"
    );
    assert_eq!(
        error_type(&pair(br#"{"manifest": {}, "proof": "AAAA"}"#)),
        "pairing_failed"
    );

    // A right proof with an invalid manifest: manifest_invalid, and the offer is not used up.
    let mut invalid = manifest();
    invalid["capabilities"][1]["id"] = json!("writer");
    let refused = pair(&pair_body(&offer, &APP, &invalid));
    assert_eq!(error_type(&refused), "manifest_invalid");
    assert!(
        body(&refused)["error"]["param"]
            .as_str()
            .is_some_and(|p| p.starts_with("capabilities"))
    );

    // The first valid request uses the offer up; the next gets offer_used, also from
    // another app, and also with an invalid manifest (the offer is checked first).
    let accepted = pair(&pair_body(&offer, &APP, &manifest()));
    assert_eq!(status(&accepted), 202);
    assert_eq!(
        error_type(&pair(&pair_body(&offer, &APP, &manifest()))),
        "offer_used"
    );
    assert_eq!(
        error_type(&pair(&pair_body(&offer, &APP, &invalid))),
        "offer_used"
    );
    // To anyone else a used offer is no offer: with no other offer open, a stranger gets no
    // answer and is not let in at all, and no body of theirs is read.
    let stranger = |host: &Host| {
        call(
            host,
            OTHER,
            "POST",
            "/oml/v0/pair",
            &pair_body(&offer, &OTHER, &manifest()),
            NOW,
        )
    };
    assert_eq!(stranger(&host).reply, Reply::NoAnswer);
    assert!(!host.admits(&OTHER, NOW));
    assert!(host.admits(&APP, NOW));
    assert_eq!(host.body_limit(&OTHER, "/oml/v0/grant", NOW), 0);
    assert_eq!(host.body_limit(&OTHER, "/oml/v0/pair?x=1", NOW), 64 * 1024);
    // While another offer is open, the stranger is told why the old one fails.
    let second = host.new_offer(NOW, 300, vec![]).unwrap();
    assert!(host.admits(&OTHER, NOW));
    assert_eq!(error_type(&stranger(&host)), "offer_used");
    host.cancel_offers();
    assert_eq!(stranger(&host).reply, Reply::NoAnswer);
    drop(second);

    // An offer is never valid for longer than the 10 minutes the spec allows.
    let long = host.new_offer(NOW, u64::MAX, vec![]).unwrap();
    assert_eq!(long.expires_at, NOW + 600);
    host.cancel_offers();

    // The host's phrase is the one the app computes from the answer.
    let nonce = parse_nonce(body(&accepted)["nonce_h"].as_str().unwrap()).unwrap();
    let waiting = host.pending(NOW);
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].phrase, CheckPhrase::new(&HOST, &APP, &nonce));
    assert_eq!(body(&accepted)["expires_at"], "2027-01-15T08:15:00Z");
}

#[test]
fn wrong_proofs_are_rate_limited_per_app_and_per_address() {
    let host = host();
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let addr = Some("192.0.2.7".parse().unwrap());
    let wrong = br#"{"manifest": {}, "proof": "AAAA"}"#;
    for _ in 0..5 {
        assert_eq!(
            error_type(&host.handle(Peer { app: APP, addr }, "POST", "/oml/v0/pair", wrong, NOW)),
            "pairing_failed"
        );
    }
    let limited = call(
        &host,
        APP,
        "POST",
        "/oml/v0/pair",
        &pair_body(&offer, &APP, &manifest()),
        NOW + 10,
    );
    assert_eq!(error_type(&limited), "rate_limited");
    assert_eq!(body(&limited)["error"]["oml"]["retry_after_ms"], 50_000);
    // Another key from the same address is limited too; another key from elsewhere is not.
    let same_addr = host.handle(
        Peer { app: OTHER, addr },
        "POST",
        "/oml/v0/pair",
        wrong,
        NOW + 10,
    );
    assert_eq!(error_type(&same_addr), "rate_limited");
    assert_eq!(
        error_type(&call(&host, OTHER, "POST", "/oml/v0/pair", wrong, NOW + 10)),
        "pairing_failed"
    );
    // A minute later the app may try again, and the right proof still works.
    assert_eq!(
        status(&call(
            &host,
            APP,
            "POST",
            "/oml/v0/pair",
            &pair_body(&offer, &APP, &manifest()),
            NOW + 60
        )),
        202
    );
}

#[test]
fn the_approval_screen_offers_only_models_that_match() {
    let host = host();
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let accepted = call(
        &host,
        APP,
        "POST",
        "/oml/v0/pair",
        &pair_body(&offer, &APP, &manifest()),
        NOW,
    );
    let id = body(&accepted)["pending_id"].as_str().unwrap().to_owned();
    let poll = |now| {
        body(&call(
            &host,
            APP,
            "GET",
            &format!("/oml/v0/pair/{id}"),
            b"",
            now,
        ))
    };
    assert_eq!(poll(NOW)["state"], "pending");
    // Another app can't read it.
    assert_eq!(
        call(&host, OTHER, "GET", &format!("/oml/v0/pair/{id}"), b"", NOW).reply,
        Reply::NoAnswer
    );

    let view = &host.pending(NOW)[0];
    let offered: Vec<Vec<&str>> = view
        .capabilities
        .iter()
        .map(|c| c.models.iter().map(|m| m.id.as_str()).collect())
        .collect();
    // `cloud` runs elsewhere and no capability allows that; `future` has a constraint this
    // host doesn't understand, so it matches nothing.
    assert_eq!(offered, [vec!["small", "tools"], vec!["tools"], vec![]]);
    assert_eq!(view.capabilities[2].not_understood, ["x-new"]);

    let approve = |capabilities: &[(&str, &[&str])]| {
        let capabilities = capabilities
            .iter()
            .map(|(id, models)| {
                (
                    (*id).to_owned(),
                    models.iter().map(|m| (*m).to_owned()).collect(),
                )
            })
            .collect();
        host.approve(
            &id,
            Approval {
                capabilities,
                limits: Limits::default(),
                expires_at: None,
            },
            NOW,
        )
    };
    assert_eq!(
        approve(&[("coder", &["small"])]),
        Err(DecideError::ModelDoesNotMatch {
            capability: "coder".into(),
            model: "small".into()
        })
    );
    assert_eq!(
        approve(&[("writer", &["cloud"])]).unwrap_err(),
        DecideError::ModelDoesNotMatch {
            capability: "writer".into(),
            model: "cloud".into()
        }
    );
    assert_eq!(
        approve(&[("nope", &[])]).unwrap_err(),
        DecideError::NoSuchCapability("nope".into())
    );
    assert_eq!(poll(NOW)["state"], "pending");

    let grant = approve(&[("writer", &["small", "tools"]), ("future", &[])]).unwrap();
    assert_eq!(
        approve(&[("writer", &["small"])]).unwrap_err(),
        DecideError::NotWaiting
    );
    let approved = poll(NOW);
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["grant"]["grant_id"], json!(grant.grant_id));
    assert_eq!(
        approved["grant"]["manifest_digest"],
        json!(ManifestDigest::of(&manifest()).to_string())
    );
    assert!(host.pending(NOW).is_empty());
}

#[test]
fn a_request_can_be_refused_abandoned_or_left_to_expire() {
    let host = host();
    let start = |now| {
        let offer = host.new_offer(now, 600, vec![]).unwrap();
        let accepted = call(
            &host,
            APP,
            "POST",
            "/oml/v0/pair",
            &pair_body(&offer, &APP, &manifest()),
            now,
        );
        body(&accepted)["pending_id"].as_str().unwrap().to_owned()
    };
    let state = |id: &str, now| {
        body(&call(
            &host,
            APP,
            "GET",
            &format!("/oml/v0/pair/{id}"),
            b"",
            now,
        ))["state"]
            .clone()
    };

    let refused = start(NOW);
    host.refuse(&refused, NOW).unwrap();
    assert_eq!(state(&refused, NOW), "refused");
    assert_eq!(host.refuse(&refused, NOW), Err(DecideError::NotWaiting));

    let abandoned = start(NOW);
    assert_eq!(
        status(&call(
            &host,
            APP,
            "DELETE",
            &format!("/oml/v0/pair/{abandoned}"),
            b"",
            NOW
        )),
        204
    );
    assert!(host.pending(NOW).is_empty());

    // Five minutes after the offer's expiry the request has expired, and can't be approved.
    let late = start(NOW);
    assert_eq!(state(&late, NOW + 899), "pending");
    assert_eq!(state(&late, NOW + 900), "expired");
    let approval = Approval {
        capabilities: BTreeMap::new(),
        limits: Limits::default(),
        expires_at: None,
    };
    assert_eq!(
        host.approve(&late, approval, NOW + 900),
        Err(DecideError::NotWaiting)
    );
}

#[test]
fn the_core_endpoints_answer_for_the_grant() {
    let host = paired();
    let get = |path: &str| call(&host, APP, "GET", path, b"", NOW);

    let info = body(&get("/oml/v0/host"));
    assert_eq!(
        (&info["name"], &info["versions"], &info["profiles"]),
        (&json!("Test Host"), &json!(["0.1"]), &json!(["core"]))
    );
    // A host that serves no chat lists no features (04 §4.3).
    assert_eq!(info["features"], json!({}));

    let grant = body(&get("/oml/v0/grant?x=1"));
    assert_eq!(grant["app_id"], json!(APP.to_string()));
    assert_eq!(grant["host_id"], json!(HOST.to_string()));
    assert_eq!(grant["created_at"], "2027-01-15T08:00:00Z");
    assert_eq!(grant["expires_at"], Value::Null);
    assert_eq!(grant["limits"]["requests_per_minute"], 60);
    assert_eq!(
        grant["capabilities"],
        json!([{"id": "future", "type": "chat", "models": []}, {"id": "writer", "type": "chat", "models": ["small"]}])
    );

    let capabilities = body(&get("/oml/v0/capabilities"));
    assert_eq!(capabilities["capabilities"][0]["status"], "missing");
    assert_eq!(capabilities["capabilities"][1]["status"], "ready");
    assert_eq!(
        capabilities["capabilities"][1]["models"][0],
        json!({
            "id": "small", "runs_on": "this_computer", "loaded": false, "fit": {"rating": "unknown", "measured": false},
            "languages": ["en"], "context_tokens": 4096,
        })
    );
    assert_eq!(
        body(&get("/v1/models")),
        json!({"object": "list", "data": [{"id": "small", "object": "model"}]})
    );
    assert_eq!(
        body(&get("/oml/v0/queue")),
        json!({"host_state": "idle", "items": []})
    );

    assert_eq!(
        error_type(&call(
            &host,
            APP,
            "POST",
            "/oml/v0/nothing",
            b"not json",
            NOW
        )),
        "unknown_endpoint"
    );
    let wrong_method = call(&host, APP, "PUT", "/oml/v0/host", b"", NOW);
    assert_eq!(error_type(&wrong_method), "method_not_allowed");
    assert!(matches!(
        wrong_method.reply,
        Reply::Answer {
            allow: Some("GET"),
            retry_after_secs: None,
            ..
        }
    ));
    assert_eq!(
        error_type(&call(
            &host,
            APP,
            "DELETE",
            "/oml/v0/grant",
            &[b'x'; 1025],
            NOW
        )),
        "payload_too_large"
    );
    // A stranger still gets nothing.
    assert_eq!(
        call(&host, OTHER, "GET", "/oml/v0/host", b"", NOW).reply,
        Reply::NoAnswer
    );
}

#[test]
fn an_ended_grant_is_answered_grant_revoked_for_a_day_then_forgotten() {
    for by_user in [true, false] {
        let host = paired();
        if by_user {
            assert!(host.revoke(&APP, NOW));
            assert!(!host.revoke(&APP, NOW));
        } else {
            let ended = call(&host, APP, "DELETE", "/oml/v0/grant", b"", NOW);
            assert_eq!(
                (status(&ended), ended.close_connections, ended.state_changed),
                (204, true, true)
            );
        }
        assert!(host.grants(NOW).is_empty());
        let after = call(&host, APP, "GET", "/oml/v0/grant", b"", NOW + 1);
        assert_eq!(error_type(&after), "grant_revoked");
        assert!(after.close_connections);
        // Only the app id and the end time are kept.
        assert_eq!(
            host.saved(),
            Saved {
                grants: vec![],
                ended: vec![(APP.to_string(), NOW)]
            }
        );

        let last = NOW + ENDED_KEEP_SECS - 1;
        assert_eq!(
            error_type(&call(&host, APP, "GET", "/oml/v0/host", b"", last)),
            "grant_revoked"
        );
        let forgotten = call(&host, APP, "GET", "/oml/v0/host", b"", last + 1);
        assert_eq!(
            (forgotten.reply.clone(), forgotten.state_changed),
            (Reply::NoAnswer, true)
        );
        assert_eq!(host.saved(), Saved::default());
    }
}

#[test]
fn an_app_whose_grant_ended_can_pair_again_with_a_fresh_offer() {
    let host = paired();
    host.revoke(&APP, NOW);
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let accepted = call(
        &host,
        APP,
        "POST",
        "/oml/v0/pair",
        &pair_body(&offer, &APP, &manifest()),
        NOW,
    );
    assert_eq!(status(&accepted), 202);
    // Until the user approves, everything else is still grant_revoked.
    assert_eq!(
        error_type(&call(&host, APP, "GET", "/oml/v0/grant", b"", NOW)),
        "grant_revoked"
    );
    let approval = Approval {
        capabilities: BTreeMap::new(),
        limits: Limits::default(),
        expires_at: None,
    };
    host.approve(
        body(&accepted)["pending_id"].as_str().unwrap(),
        approval,
        NOW,
    )
    .unwrap();
    assert_eq!(
        status(&call(&host, APP, "GET", "/oml/v0/grant", b"", NOW)),
        200
    );
    assert!(host.saved().ended.is_empty());
}

#[test]
fn a_grant_with_an_expiry_ends_then_and_survives_a_restart_until_then() {
    let host = host();
    let offer = host.new_offer(NOW, 600, vec![]).unwrap();
    let accepted = call(
        &host,
        APP,
        "POST",
        "/oml/v0/pair",
        &pair_body(&offer, &APP, &manifest()),
        NOW,
    );
    let approval = Approval {
        capabilities: BTreeMap::new(),
        limits: Limits::default(),
        expires_at: Some(NOW + 100),
    };
    host.approve(
        body(&accepted)["pending_id"].as_str().unwrap(),
        approval,
        NOW,
    )
    .unwrap();

    // What was saved brings the grant back after a restart.
    let saved: Saved =
        serde_json::from_str(&serde_json::to_string(&host.saved()).unwrap()).unwrap();
    let restarted = Host::new(
        HostConfig {
            host_id: HOST,
            name: "Test Host".into(),
            implementation_name: "t".into(),
            implementation_version: "0".into(),
            models: vec![],
            max_request_bytes: 1024,
            serves_chat: false,
            chat_slots: 1,
        },
        saved,
    )
    .unwrap();
    let grant = body(&call(
        &restarted,
        APP,
        "GET",
        "/oml/v0/grant",
        b"",
        NOW + 99,
    ));
    assert_eq!(grant["expires_at"], "2027-01-15T08:01:40Z");
    assert!(restarted.take_expired(NOW + 99).is_empty());
    assert_eq!(restarted.take_expired(NOW + 100), [APP]);
    assert!(restarted.take_expired(NOW + 100).is_empty());
    assert_eq!(
        error_type(&call(
            &restarted,
            APP,
            "GET",
            "/oml/v0/grant",
            b"",
            NOW + 100
        )),
        "grant_revoked"
    );

    let broken = Saved {
        grants: vec![],
        ended: vec![("not an id".into(), 1)],
    };
    let config = HostConfig {
        host_id: HOST,
        name: "h".into(),
        implementation_name: "t".into(),
        implementation_version: "0".into(),
        models: vec![],
        max_request_bytes: 1,
        serves_chat: false,
        chat_slots: 1,
    };
    assert!(Host::new(config, broken).is_err());
}
