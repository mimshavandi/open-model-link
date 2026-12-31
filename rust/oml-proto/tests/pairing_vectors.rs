//! `conformance/fixtures/vectors/pairing.json`: the offers, the JCS form, the digest, the
//! proof and the check phrase.

use std::path::Path;

use oml_proto::EndpointId;
use oml_proto::manifest::{self, V01_TYPES};
use oml_proto::offer::{Offer, PairingSecret};
use oml_proto::pairing::{CheckPhrase, ManifestDigest, proof, verify_proof};
use serde_json::Value;

fn vectors() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance/fixtures/vectors/pairing.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn id(v: &Value) -> EndpointId {
    v.as_str().unwrap().parse().unwrap()
}

fn hex16(v: &Value) -> [u8; 16] {
    let s = v.as_str().unwrap();
    core::array::from_fn(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
}

fn secret(v: &Value) -> PairingSecret {
    let text = format!(
        "oml:pair?v=0.1&h={}&s={}&e=0",
        "0".repeat(64),
        v.as_str().unwrap()
    );
    Offer::parse(&text).unwrap().secret
}

#[test]
fn pairing_vectors() {
    let doc = vectors();
    let cases = doc["pairing"].as_array().unwrap();
    assert!(cases.len() >= 3);
    for case in cases {
        let what = case["description"].as_str().unwrap();
        let (host, app) = (id(&case["host_id"]), id(&case["app_id"]));
        let checked = manifest::parse(case["manifest"].to_string().as_bytes(), V01_TYPES)
            .unwrap_or_else(|e| panic!("{what}: the vector's manifest is refused: {e}"));
        assert_eq!(
            serde_jcs::to_string(&case["manifest"]).unwrap(),
            case["manifest_jcs"],
            "{what}"
        );
        let digest = ManifestDigest::of(&case["manifest"]);
        assert_eq!(checked.digest(), &digest);
        assert_eq!(digest.to_string(), case["manifest_digest"], "{what}");
        let secret = secret(&case["secret"]);
        assert_eq!(
            proof(&secret, &host, &app, &digest),
            case["proof"],
            "{what}"
        );
        assert!(verify_proof(
            &secret,
            &host,
            &app,
            &digest,
            case["proof"].as_str().unwrap()
        ));
        let phrase = CheckPhrase::new(&host, &app, &hex16(&case["nonce_h"]));
        assert_eq!(phrase.to_string(), case["check_phrase"], "{what}");
    }
}

#[test]
fn offer_vectors() {
    let doc = vectors();
    for case in doc["offers"]["valid"].as_array().unwrap() {
        let offer = Offer::parse(case["uri"].as_str().unwrap()).unwrap();
        assert_eq!(offer.host_id, id(&case["host_id"]));
        assert_eq!(offer.secret, secret(&case["secret"]));
        assert_eq!(offer.expires_at, case["expires_at"].as_u64().unwrap());
        let addrs: Vec<String> = offer.addrs.iter().map(ToString::to_string).collect();
        assert_eq!(serde_json::json!(addrs), case["addrs"]);
        assert_eq!(serde_json::json!(offer.relay), case["relay"]);
        assert_eq!(serde_json::json!(offer.name), case["name"]);
    }
    for case in doc["offers"]["invalid"].as_array().unwrap() {
        assert!(
            Offer::parse(case["uri"].as_str().unwrap()).is_err(),
            "{}",
            case["why"]
        );
    }
}
