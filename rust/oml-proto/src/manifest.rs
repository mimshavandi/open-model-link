//! The app manifest (§3.1, §3.2): I-JSON parsing, the JSON Schema in
//! `schemas/manifest.schema.json`, and the rules the schema can't express.

use std::collections::HashSet;
use std::fmt;
use std::sync::OnceLock;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::pairing::ManifestDigest;

/// The capability types of the v0.1 taxonomy (§3.2).
pub const V01_TYPES: &[&str] = &[
    "chat",
    "vision",
    "embeddings",
    "speech-to-text",
    "text-to-speech",
    "voice-clone",
    "image",
    "music",
    "long-render",
];

/// The largest integer I-JSON allows (RFC 7493 §2.2).
const I_JSON_MAX_INT: u64 = (1 << 53) - 1;

static SCHEMA_TEXT: &str = include_str!("../../../schemas/manifest.schema.json");

/// A manifest that passed every check, with its digest.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    value: Value,
    digest: ManifestDigest,
}

impl Manifest {
    pub fn value(&self) -> &Value {
        &self.value
    }

    pub fn digest(&self) -> &ManifestDigest {
        &self.digest
    }
}

/// The largest pairing request body, in bytes (§1.3 step 3). A manifest travels inside that
/// body, so a longer one can never be accepted.
pub const MAX_PAIR_BODY_BYTES: usize = 64 * 1024;

/// Which check refused the manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// Longer than [`MAX_PAIR_BODY_BYTES`]. A host answers `payload_too_large` for a pairing
    /// body over the limit before it reads the manifest (§4.9, order of checks); this check
    /// keeps the parser from being given more than that by any other caller.
    Size,
    /// Not I-JSON (RFC 7493): duplicate member names, a lone surrogate, an integer beyond
    /// ±(2^53 − 1), or not JSON at all.
    IJson,
    /// The JSON Schema.
    Schema,
    /// A §3.1 rule the schema can't express.
    Rule,
}

/// Why a manifest is refused: the host answers `manifest_invalid` with `param` (§4.9).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ManifestError {
    pub check: Check,
    /// Where the problem is, relative to the manifest, in the `param` style of §4.1, for
    /// example `capabilities[2].id`. Empty for the manifest as a whole. A caller that received
    /// the manifest inside a request body prefixes the field's name.
    pub path: String,
    pub message: String,
}

/// Checks a manifest. `known_types` are the capability types this implementation knows;
/// [`V01_TYPES`] for a v0.1 host.
pub fn parse(text: &[u8], known_types: &[&str]) -> Result<Manifest, ManifestError> {
    if text.len() > MAX_PAIR_BODY_BYTES {
        return Err(ManifestError {
            check: Check::Size,
            path: String::new(),
            message: format!("the manifest is longer than {MAX_PAIR_BODY_BYTES} bytes"),
        });
    }
    let IJson(value) = serde_json::from_slice(text).map_err(|e| ManifestError {
        check: Check::IJson,
        path: String::new(),
        message: format!("the manifest is not I-JSON: {e}"),
    })?;
    if let Some(error) = schema().iter_errors(&value).next() {
        return Err(ManifestError {
            check: Check::Schema,
            path: param_path(error.instance_path().as_str()),
            message: error.to_string(),
        });
    }
    rules(&value, known_types)?;
    let digest = ManifestDigest::of(&value);
    Ok(Manifest { value, digest })
}

/// Parses any JSON text as I-JSON (RFC 7493): duplicate member names and integers beyond
/// ±(2^53 − 1) are refused. A host reads a pairing request with it, so that the manifest
/// inside has one meaning before its proof is checked (01 §1.3).
pub fn parse_i_json(text: &[u8]) -> Result<Value, String> {
    serde_json::from_slice::<IJson>(text)
        .map(|IJson(value)| value)
        .map_err(|e| e.to_string())
}

fn schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let schema: Value = serde_json::from_str(SCHEMA_TEXT).expect("the manifest schema is JSON");
        jsonschema::draft202012::new(&schema).expect("the manifest schema compiles")
    })
}

/// The §3.1 rules, on a manifest that passed the schema: unique capability ids; a
/// `long-render`'s `for` names capabilities in the manifest that are not `long-render`; a
/// `required` capability has a type this implementation knows.
fn rules(manifest: &Value, known_types: &[&str]) -> Result<(), ManifestError> {
    let caps = manifest["capabilities"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let rule = |path: String, message: String| ManifestError {
        check: Check::Rule,
        path,
        message,
    };
    let mut seen = HashSet::new();
    for (i, cap) in caps.iter().enumerate() {
        let id = cap["id"].as_str().unwrap_or_default();
        if !seen.insert(id) {
            return Err(rule(
                format!("capabilities[{i}].id"),
                format!("the capability id {id:?} is used more than once"),
            ));
        }
    }
    let type_of = |id: &str| {
        caps.iter()
            .find(|c| c["id"] == id)
            .and_then(|c| c["type"].as_str())
    };
    for (i, cap) in caps.iter().enumerate() {
        let id = cap["id"].as_str().unwrap_or_default();
        let kind = cap["type"].as_str().unwrap_or_default();
        if kind == "long-render" {
            let targets = cap["constraints"]["for"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            for (j, target) in targets.iter().enumerate() {
                let target = target.as_str().unwrap_or_default();
                let path = format!("capabilities[{i}].constraints.for[{j}]");
                match type_of(target) {
                    None => {
                        return Err(rule(
                            path,
                            format!("{id:?} names {target:?}, which is not in the manifest"),
                        ));
                    }
                    Some("long-render") => {
                        return Err(rule(
                            path,
                            format!("{id:?} names another long-render, {target:?}"),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
        if cap["required"] == true && !known_types.contains(&kind) {
            return Err(rule(
                format!("capabilities[{i}].required"),
                format!("{id:?} is required, but this host doesn't know its type {kind:?}"),
            ));
        }
    }
    Ok(())
}

/// `/capabilities/0/id` → `capabilities[0].id`.
fn param_path(pointer: &str) -> String {
    let mut out = String::new();
    for token in pointer.split('/').skip(1) {
        let token = token.replace("~1", "/").replace("~0", "~");
        if !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(&format!("[{token}]"));
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(&token);
        }
    }
    out
}

/// A JSON value that is I-JSON (RFC 7493): no duplicate member names, no integer beyond
/// ±(2^53 − 1). serde_json already refuses lone surrogates, NaN and infinities.
struct IJson(Value);

impl<'de> Deserialize<'de> for IJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(IJsonVisitor).map(IJson)
    }
}

struct IJsonVisitor;

impl<'de> Visitor<'de> for IJsonVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("I-JSON")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        if v > I_JSON_MAX_INT {
            return Err(E::custom("an integer outside the I-JSON range"));
        }
        Ok(v.into())
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        if v.unsigned_abs() > I_JSON_MAX_INT {
            return Err(E::custom("an integer outside the I-JSON range"));
        }
        Ok(v.into())
    }

    /// Integers too large for 64 bits arrive here as floats. A whole number beyond the
    /// I-JSON range is refused however it was written.
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        if v.fract() == 0.0 && v.abs() > I_JSON_MAX_INT as f64 {
            return Err(E::custom("an integer outside the I-JSON range"));
        }
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("not a finite number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(IJson(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut members = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if members.contains_key(&key) {
                return Err(de::Error::custom(format!(
                    "the member name {key:?} appears twice"
                )));
            }
            let IJson(value) = map.next_value()?;
            members.insert(key, value);
        }
        Ok(Value::Object(members))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) -> Result<Manifest, ManifestError> {
        parse(text.as_bytes(), V01_TYPES)
    }

    const MINIMAL: &str = r#"{"oml":"0.1","app":{"name":"A"},"purpose":"P",
        "capabilities":[{"id":"chat","type":"chat","purpose":"Q"}]}"#;

    #[test]
    fn a_minimal_manifest_passes_and_has_a_digest() {
        let m = check(MINIMAL).unwrap();
        assert_eq!(m.digest(), &ManifestDigest::of(m.value()));
    }

    #[test]
    fn a_manifest_over_the_pairing_body_limit_is_refused_before_parsing() {
        let padded = format!("{MINIMAL}{}", " ".repeat(MAX_PAIR_BODY_BYTES));
        assert_eq!(check(&padded).unwrap_err().check, Check::Size);
        let at_limit = format!(
            "{MINIMAL}{}",
            " ".repeat(MAX_PAIR_BODY_BYTES - MINIMAL.len())
        );
        assert!(check(&at_limit).is_ok());
    }

    #[test]
    fn i_json_breaches_are_refused() {
        for text in [
            r#"{"oml":"0.1","oml":"0.1"}"#,
            r#"{"a":{"b":1,"b":2}}"#,
            r#"{"n":9007199254740992}"#,
            r#"{"n":-9007199254740992}"#,
            r#"{"n":99999999999999999999}"#,
            r#"{"n":1e300}"#,
            r#"{"s":"\ud800"}"#,
            "not json",
        ] {
            assert_eq!(check(text).unwrap_err().check, Check::IJson, "{text}");
        }
    }

    #[test]
    fn the_largest_i_json_integer_is_fine() {
        let IJson(v) =
            serde_json::from_str(r#"{"n":9007199254740991,"m":-9007199254740991,"f":1.5}"#)
                .unwrap();
        assert_eq!(v["n"], 9_007_199_254_740_991_u64);
    }

    #[test]
    fn a_schema_problem_names_the_field() {
        let text = MINIMAL.replace(r#""id":"chat""#, r#""id":"no_underscores""#);
        let err = check(&text).unwrap_err();
        assert_eq!(
            (err.check, err.path.as_str()),
            (Check::Schema, "capabilities[0].id")
        );
    }

    #[test]
    fn a_required_capability_of_an_unknown_type_needs_the_type_known() {
        let text = MINIMAL.replace(r#""type":"chat""#, r#""type":"x-future","required":true"#);
        let err = check(&text).unwrap_err();
        assert_eq!(
            (err.check, err.path.as_str()),
            (Check::Rule, "capabilities[0].required")
        );
        assert!(parse(text.as_bytes(), &["x-future"]).is_ok());
    }

    #[test]
    fn param_paths_follow_the_api_style() {
        assert_eq!(param_path(""), "");
        assert_eq!(
            param_path("/capabilities/3/constraints/for/0"),
            "capabilities[3].constraints.for[0]"
        );
        assert_eq!(param_path("/a~1b/c~0d"), "a/b.c~d");
    }
}
