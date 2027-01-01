//! The host's models, and which of them meet a capability's constraints (spec 03 §3.3, §3.5).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One model the host can serve, as the person who runs the host declared it. A property that
/// is not declared meets no constraint that needs it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    /// The id apps use, and the id grants bind.
    pub id: String,
    /// A name for people.
    #[serde(default)]
    pub name: Option<String>,
    /// The capability type it serves, for example `chat`.
    #[serde(rename = "type")]
    pub kind: String,
    /// False for a model reached over the network. Such a model matches only a capability
    /// with `allow_remote: true`.
    #[serde(default = "yes")]
    pub runs_on_this_computer: bool,
    #[serde(default)]
    pub context_tokens: Option<u64>,
    /// BCP 47 tags.
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub tool_calls: bool,
    #[serde(default)]
    pub json_output: bool,
}

const fn yes() -> bool {
    true
}

/// Whether a model meets a capability's constraints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    Meets,
    DoesNotMeet,
}

impl Model {
    /// As `GET /oml/v0/capabilities` lists it (04 §4.2). The fit is `unknown`: this crate
    /// measures nothing.
    pub fn listed(&self) -> Value {
        let mut out = json!({
            "id": self.id,
            "runs_on": if self.runs_on_this_computer { "this_computer" } else { "elsewhere" },
            "loaded": false,
            "fit": { "rating": "unknown", "measured": false },
        });
        if let Some(name) = &self.name {
            out["name"] = json!(name);
        }
        if !self.languages.is_empty() {
            out["languages"] = json!(self.languages);
        }
        if let Some(tokens) = self.context_tokens {
            out["context_tokens"] = json!(tokens);
        }
        out
    }
}

/// The chat constraints this implementation understands (§3.3), also listed in `features` in
/// host information (§4.3).
pub const CHAT_CONSTRAINTS: &[&str] = &[
    "languages",
    "allow_remote",
    "min_context_tokens",
    "tool_calls",
    "json_output",
];

/// The constraints of `capability` that this implementation doesn't understand. A capability
/// with any of them matches no model (§3.3).
pub fn not_understood(capability: &Value) -> Vec<String> {
    let known: &[&str] = match capability["type"].as_str() {
        Some("chat") => CHAT_CONSTRAINTS,
        _ => &[],
    };
    let Some(constraints) = capability["constraints"].as_object() else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = constraints
        .keys()
        .filter(|k| !known.contains(&k.as_str()))
        .cloned()
        .collect();
    // Every constraint of a type this implementation doesn't serve is "not understood"; so is
    // the type itself, which the caller shows.
    unknown.sort();
    unknown
}

/// Whether `model` meets every constraint of `capability` (§3.5). The caller has checked
/// [`not_understood`] first.
pub fn meets(model: &Model, capability: &Value) -> Match {
    let wanted = |name: &str| capability["constraints"].get(name);
    let language_ok = |tag: &str| {
        model
            .languages
            .iter()
            .any(|have| have.eq_ignore_ascii_case(tag))
    };
    let ok = capability["type"].as_str() == Some(model.kind.as_str())
        && (model.runs_on_this_computer
            || wanted("allow_remote").and_then(Value::as_bool) == Some(true))
        && wanted("languages")
            .and_then(Value::as_array)
            .is_none_or(|tags| tags.iter().all(|t| t.as_str().is_some_and(language_ok)))
        && wanted("min_context_tokens")
            .and_then(Value::as_u64)
            .is_none_or(|min| model.context_tokens.is_some_and(|have| have >= min))
        && (wanted("tool_calls").and_then(Value::as_bool) != Some(true) || model.tool_calls)
        && (wanted("json_output").and_then(Value::as_bool) != Some(true) || model.json_output);
    if ok { Match::Meets } else { Match::DoesNotMeet }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> Model {
        serde_json::from_value(json!({"id": "m", "type": "chat", "context_tokens": 8192, "languages": ["en", "de"], "tool_calls": true})).unwrap()
    }

    fn chat(constraints: Value) -> Value {
        json!({"id": "c", "type": "chat", "purpose": "p", "constraints": constraints})
    }

    #[test]
    fn a_model_meets_only_what_it_declares() {
        let m = model();
        for (constraints, want) in [
            (json!({}), Match::Meets),
            (
                json!({"languages": ["EN"], "min_context_tokens": 8192, "tool_calls": true}),
                Match::Meets,
            ),
            (
                json!({"tool_calls": false, "json_output": false}),
                Match::Meets,
            ),
            (json!({"languages": ["en", "fr"]}), Match::DoesNotMeet),
            (json!({"min_context_tokens": 8193}), Match::DoesNotMeet),
            (json!({"json_output": true}), Match::DoesNotMeet),
        ] {
            assert_eq!(meets(&m, &chat(constraints.clone())), want, "{constraints}");
        }
        // No declared context length meets no minimum.
        let undeclared = Model {
            context_tokens: None,
            ..model()
        };
        assert_eq!(
            meets(&undeclared, &chat(json!({"min_context_tokens": 1}))),
            Match::DoesNotMeet
        );
        // Another type never matches.
        assert_eq!(
            meets(
                &m,
                &json!({"id": "e", "type": "embeddings", "purpose": "p"})
            ),
            Match::DoesNotMeet
        );
    }

    #[test]
    fn a_model_elsewhere_needs_allow_remote() {
        let remote = Model {
            runs_on_this_computer: false,
            ..model()
        };
        assert_eq!(meets(&remote, &chat(json!({}))), Match::DoesNotMeet);
        assert_eq!(
            meets(&remote, &chat(json!({"allow_remote": false}))),
            Match::DoesNotMeet
        );
        assert_eq!(
            meets(&remote, &chat(json!({"allow_remote": true}))),
            Match::Meets
        );
        assert_eq!(remote.listed()["runs_on"], "elsewhere");
    }

    #[test]
    fn constraints_this_host_does_not_know_are_named() {
        assert_eq!(
            not_understood(&chat(
                json!({"languages": ["en"], "x-new": 1, "image_input_formats": []})
            )),
            ["image_input_formats", "x-new"]
        );
        assert!(not_understood(&chat(json!({"languages": ["en"]}))).is_empty());
        assert_eq!(
            not_understood(
                &json!({"id": "e", "type": "embeddings", "purpose": "p", "constraints": {"dimensions": 3}})
            ),
            ["dimensions"]
        );
    }
}
