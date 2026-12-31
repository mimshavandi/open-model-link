//! API errors (§4.9): the types, their HTTP status, the response shape and the order in
//! which a host checks a request.

use serde::Serialize;
use serde_json::{Map, Value};

/// Every error type of §4.9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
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
    fn without_details_there_is_no_oml_member() {
        let body = ApiError::new(ErrorType::UnsupportedParameter, "No.")
            .with_param("n")
            .to_json();
        assert_eq!(body["error"]["param"], "n");
        assert!(body["error"].get("oml").is_none());
    }

    #[test]
    fn the_order_of_checks_is_the_spec_list() {
        use ErrorType::*;
        let order = [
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
        let ranks: Vec<_> = order.iter().map(|t| t.check_rank().unwrap()).collect();
        assert!(ranks.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(Internal.check_rank(), None);
    }
}
