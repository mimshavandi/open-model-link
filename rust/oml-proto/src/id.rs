use std::fmt;
use std::str::FromStr;

use crate::encoding;

/// An endpoint id: the raw 32-byte Ed25519 public key of a host or an app install (§0.3,
/// §1.1). Written as 64 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EndpointId([u8; 32]);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("an endpoint id is 64 lowercase hex characters")]
pub struct IdError;

impl EndpointId {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl FromStr for EndpointId {
    type Err = IdError;

    fn from_str(text: &str) -> Result<Self, IdError> {
        encoding::from_lower_hex(text).map(Self).ok_or(IdError)
    }
}

impl fmt::Display for EndpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encoding::hex(&self.0))
    }
}

impl fmt::Debug for EndpointId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EndpointId({self})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_round_trips_and_only_lowercase_hex_is_accepted() {
        let text = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let id: EndpointId = text.parse().unwrap();
        assert_eq!(id.to_string(), text);
        assert_eq!(text.to_uppercase().parse::<EndpointId>(), Err(IdError));
        assert_eq!(text[..62].parse::<EndpointId>(), Err(IdError));
        assert_eq!(format!("{text}00").parse::<EndpointId>(), Err(IdError));
    }
}
