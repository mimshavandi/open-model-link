//! API errors (§4.9): the types, their HTTP status, the response shape and the order in
//! which a host checks a request.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Every error type of §4.9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorType {
    InvalidRequest,
    UnknownEndpoint,
    MethodNotAllowed,
    ManifestInvalid,
    UnsupportedParameter,
    PairingFailed,
    OfferUsed,
    GrantRevoked,
    InvalidKey,
    OutsideGrant,
    ConsentRequired,
    CapabilityMissing,
    ModelUnavailable,
    RateLimited,
    QueueBusy,
    QueueFull,
    PayloadTooLarge,
    JobNotFound,
    Cancelled,
    Internal,
}

impl ErrorType {
    /// The HTTP status the table gives. `cancelled` uses 499, which is not a registered
    /// status (§4.9).
    pub const fn status(self) -> u16 {
        use ErrorType::*;
        match self {
            InvalidRequest | ManifestInvalid | UnsupportedParameter => 400,
            PairingFailed | GrantRevoked | InvalidKey => 401,
            OutsideGrant | ConsentRequired => 403,
            UnknownEndpoint | CapabilityMissing | JobNotFound => 404,
            MethodNotAllowed => 405,
            OfferUsed => 409,
            PayloadTooLarge => 413,
            RateLimited => 429,
            Cancelled => 499,
            Internal => 500,
            ModelUnavailable | QueueBusy | QueueFull => 503,
        }
    }

    /// Where the type falls in the order of checks (§4.9): when a request breaks more than one
    /// rule, the host answers the type with the smallest rank. `invalid_key` (compatibility
    /// listener only) comes first of all, then `grant_revoked`. Types outside the list, which
    /// depend on the endpoint's own logic, have no rank.
    pub const fn check_rank(self) -> Option<u8> {
        use ErrorType::*;
        Some(match self {
            InvalidKey => 0,
            GrantRevoked => 1,
            UnknownEndpoint => 2,
            MethodNotAllowed => 3,
            PayloadTooLarge => 4,
            InvalidRequest => 5,
            OutsideGrant => 6,
            CapabilityMissing => 7,
            UnsupportedParameter => 8,
            RateLimited => 9,
            ModelUnavailable => 10,
            QueueFull => 11,
            QueueBusy => 12,
            _ => return None,
        })
    }
}

/// The error a host answers when a request breaks several rules: the one whose check comes
/// first in the order of §4.9. An error outside that order (for example `job_not_found`)
/// comes from an endpoint's own logic, which runs after the ordered checks, so it is chosen
/// only when nothing ordered failed.
pub fn first_failing(errors: impl IntoIterator<Item = ApiError>) -> Option<ApiError> {
    errors
        .into_iter()
        .min_by_key(|e| e.kind.check_rank().unwrap_or(u8::MAX))
}

/// An error answer: `{"error": {"type", "code", "message", "param", "oml"}}` (§4.9). `code`
/// repeats `type`. `oml` is left out when it has no details.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiError {
    pub kind: ErrorType,
    /// A short sentence an app can show. Never the user's data, other apps' data or file
    /// paths (§4.9).
    pub message: String,
    pub param: Option<String>,
    pub oml: Map<String, Value>,
}

impl ApiError {
    pub fn new(kind: ErrorType, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            param: None,
            oml: Map::new(),
        }
    }

    pub fn with_param(mut self, param: impl Into<String>) -> Self {
        self.param = Some(param.into());
        self
    }

    pub fn with_detail(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.oml.insert(name.to_owned(), value.into());
        self
    }

    pub const fn status(&self) -> u16 {
        self.kind.status()
    }

    /// Reads an error answer, as an app receives it. `None` when the body is not an error of a
    /// type this draft defines.
    pub fn from_json(body: &Value) -> Option<Self> {
        let error = body.get("error")?;
        Some(Self {
            kind: ErrorType::deserialize(error.get("type")?).ok()?,
            message: error.get("message")?.as_str()?.to_owned(),
            param: error
                .get("param")
                .and_then(Value::as_str)
                .map(str::to_owned),
            oml: error
                .get("oml")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// The response body.
    pub fn to_json(&self) -> Value {
        let mut body = serde_json::json!({
            "type": self.kind,
            "code": self.kind,
            "message": self.message,
            "param": self.param,
        });
        if !self.oml.is_empty() {
            body["oml"] = Value::Object(self.oml.clone());
        }
        serde_json::json!({ "error": body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shape_matches_the_spec_example() {
        let err = ApiError::new(
            ErrorType::CapabilityMissing,
            "Your computer has no embeddings model yet.",
        )
        .with_detail(
            "capability",
            serde_json::json!({"id": "search", "type": "embeddings"}),
        );
        assert_eq!(err.status(), 404);
        assert_eq!(
            err.to_json(),
            serde_json::json!({"error": {
                "type": "capability_missing", "code": "capability_missing",
                "message": "Your computer has no embeddings model yet.", "param": null,
                "oml": {"capability": {"id": "search", "type": "embeddings"}}
            }})
        );
    }

    #[test]
    fn an_error_answer_reads_back_as_it_was_written() {
        let err = ApiError::new(ErrorType::QueueBusy, "Busy.")
            .with_detail("position", 3)
            .with_detail("estimated_wait_ms", Value::Null);
        assert_eq!(ApiError::from_json(&err.to_json()), Some(err));
        let plain = ApiError::new(ErrorType::UnsupportedParameter, "No.").with_param("n");
        assert_eq!(ApiError::from_json(&plain.to_json()), Some(plain));
        for not_an_error in [
            serde_json::json!({"error": {"type": "made_up", "message": "x"}}),
            serde_json::json!({"error": {"type": "internal"}}),
            serde_json::json!({"id": "chatcmpl-1"}),
        ] {
            assert_eq!(ApiError::from_json(&not_an_error), None);
        }
    }

    #[test]
    fn without_details_there_is_no_oml_member() {
        let body = ApiError::new(ErrorType::UnsupportedParameter, "No.")
            .with_param("n")
            .to_json();
        assert_eq!(body["error"]["param"], "n");
        assert!(body["error"].get("oml").is_none());
    }

    fn answered(broken: &[ErrorType]) -> ErrorType {
        first_failing(broken.iter().map(|&t| ApiError::new(t, "x")))
            .unwrap()
            .kind
    }

    /// Requests that break several rules at once, with the answer §4.9 requires for each.
    #[test]
    fn a_request_that_breaks_several_rules_gets_the_first_failing_check() {
        use ErrorType::*;
        // A revoked grant is answered before anything about the request.
        assert_eq!(answered(&[UnknownEndpoint, GrantRevoked]), GrantRevoked);
        // On the compatibility listener, a bad key comes before everything.
        assert_eq!(answered(&[GrantRevoked, InvalidKey]), InvalidKey);
        // A wrong method on an unknown path is an unknown path.
        assert_eq!(
            answered(&[MethodNotAllowed, UnknownEndpoint]),
            UnknownEndpoint
        );
        // An oversized body is refused before it is read as JSON.
        assert_eq!(
            answered(&[InvalidRequest, PayloadTooLarge]),
            PayloadTooLarge
        );
        // A model outside the grant, sent with an unsupported field: the grant comes first.
        assert_eq!(
            answered(&[UnsupportedParameter, OutsideGrant]),
            OutsideGrant
        );
        // A granted capability with no model, sent with an unsupported field.
        assert_eq!(
            answered(&[UnsupportedParameter, CapabilityMissing]),
            CapabilityMissing
        );
        // An unsupported field is reported before any limit or queue state.
        assert_eq!(
            answered(&[QueueBusy, RateLimited, UnsupportedParameter]),
            UnsupportedParameter
        );
        assert_eq!(
            answered(&[QueueBusy, QueueFull, ModelUnavailable, RateLimited]),
            RateLimited
        );
        assert_eq!(
            answered(&[QueueBusy, QueueFull, ModelUnavailable]),
            ModelUnavailable
        );
        assert_eq!(answered(&[QueueBusy, QueueFull]), QueueFull);
        // An endpoint's own error is answered only when no ordered check failed.
        assert_eq!(answered(&[JobNotFound, OutsideGrant]), OutsideGrant);
        assert_eq!(answered(&[JobNotFound]), JobNotFound);
        assert!(first_failing([]).is_none());
    }

    #[test]
    fn every_type_in_the_order_of_checks_has_its_own_place() {
        use ErrorType::*;
        let ordered = [
            InvalidKey,
            GrantRevoked,
            UnknownEndpoint,
            MethodNotAllowed,
            PayloadTooLarge,
            InvalidRequest,
            OutsideGrant,
            CapabilityMissing,
            UnsupportedParameter,
            RateLimited,
            ModelUnavailable,
            QueueFull,
            QueueBusy,
        ];
        let mut ranks: Vec<_> = ordered.iter().map(|t| t.check_rank().unwrap()).collect();
        ranks.sort_unstable();
        ranks.dedup();
        assert_eq!(ranks.len(), ordered.len());
        for other in [
            ManifestInvalid,
            PairingFailed,
            OfferUsed,
            ConsentRequired,
            JobNotFound,
            Cancelled,
            Internal,
        ] {
            assert_eq!(other.check_rank(), None);
        }
    }
}
