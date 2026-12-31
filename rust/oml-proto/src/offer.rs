//! The pairing offer (§1.2):
//! `oml:pair?v=0.1&h=<host id>&s=<secret>&e=<expiry>&a=<addr>&r=<relay url>&n=<host name>`.

use std::fmt;
use std::net::SocketAddr;

use crate::{EndpointId, encoding};

const PREFIX: &str = "oml:pair?";
const VERSION: &str = "0.1";
/// The longest host name, in characters after percent-decoding (§1.2).
pub const MAX_NAME_CHARS: usize = 64;

/// The one-time pairing secret: 16 bytes, base64url without padding in the offer (§1.2).
/// Its `Debug` output never shows the value.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingSecret([u8; 16]);

impl PairingSecret {
    /// The caller supplies the bytes, from a cryptographically secure random generator.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingSecret(..)")
    }
}

/// A parsed pairing offer. Parsing checks the format only; whether it has expired depends on
/// the clock, see [`Offer::is_expired`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub host_id: EndpointId,
    pub secret: PairingSecret,
    /// Unix time in seconds.
    pub expires_at: u64,
    /// Direct addresses on the local network, in the offer's order.
    pub addrs: Vec<SocketAddr>,
    pub relay: Option<String>,
    /// The host's display name. Unverified: show it labelled so, after
    /// [`crate::display::clean`], and never use it for identity.
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OfferError {
    #[error("not a pairing offer: it must start with \"oml:pair?\"")]
    NotAnOffer,
    #[error("the offer has no `{0}`")]
    Missing(&'static str),
    #[error("the offer has `{0}` more than once")]
    Repeated(&'static str),
    #[error("the offer is for version {0:?}; this implementation reads 0.1")]
    UnsupportedVersion(String),
    #[error("`{0}` is not valid in this offer")]
    Invalid(&'static str),
    #[error("the host name is longer than {MAX_NAME_CHARS} characters")]
    NameTooLong,
}

impl Offer {
    /// Parses offer text, scanned or pasted. Unknown parameters are ignored (§1.2). A
    /// parameter that may appear once and appears twice is refused, so that text appended to
    /// an offer can't change which host it names.
    pub fn parse(text: &str) -> Result<Self, OfferError> {
        let query = text.strip_prefix(PREFIX).ok_or(OfferError::NotAnOffer)?;
        let mut version = None;
        let mut host = None;
        let mut secret = None;
        let mut expiry = None;
        let mut relay = None;
        let mut name = None;
        let mut addrs = Vec::new();

        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, raw) = pair.split_once('=').unwrap_or((pair, ""));
            let slot = match key {
                "v" => &mut version,
                "h" => &mut host,
                "s" => &mut secret,
                "e" => &mut expiry,
                "r" => &mut relay,
                "n" => &mut name,
                "a" => {
                    let addr = percent_decode(raw).ok_or(OfferError::Invalid("a"))?;
                    addrs.push(addr.parse().map_err(|_| OfferError::Invalid("a"))?);
                    continue;
                }
                _ => continue,
            };
            if slot.is_some() {
                return Err(OfferError::Repeated(static_key(key)));
            }
            *slot = Some(percent_decode(raw).ok_or(OfferError::Invalid(static_key(key)))?);
        }

        let version = version.ok_or(OfferError::Missing("v"))?;
        if version != VERSION {
            return Err(OfferError::UnsupportedVersion(version));
        }
        let host_id = host
            .ok_or(OfferError::Missing("h"))?
            .parse()
            .map_err(|_| OfferError::Invalid("h"))?;
        let secret = encoding::from_b64url(&secret.ok_or(OfferError::Missing("s"))?)
            .map(PairingSecret)
            .ok_or(OfferError::Invalid("s"))?;
        let expires_at = parse_decimal(&expiry.ok_or(OfferError::Missing("e"))?)
            .ok_or(OfferError::Invalid("e"))?;
        if name
            .as_ref()
            .is_some_and(|n| n.chars().count() > MAX_NAME_CHARS)
        {
            return Err(OfferError::NameTooLong);
        }

        Ok(Self {
            host_id,
            secret,
            expires_at,
            addrs,
            relay,
            name,
        })
    }

    /// The offer as text, for the QR code and for copying.
    pub fn to_uri(&self) -> String {
        let mut out = format!(
            "{PREFIX}v={VERSION}&h={}&s={}&e={}",
            self.host_id,
            encoding::b64url(self.secret.as_bytes()),
            self.expires_at
        );
        for addr in &self.addrs {
            out.push_str("&a=");
            out.push_str(&percent_encode(&addr.to_string()));
        }
        if let Some(relay) = &self.relay {
            out.push_str("&r=");
            out.push_str(&percent_encode(relay));
        }
        if let Some(name) = &self.name {
            out.push_str("&n=");
            out.push_str(&percent_encode(name));
        }
        out
    }

    /// True once `now` (Unix seconds) has reached the expiry.
    pub fn is_expired(&self, now: u64) -> bool {
        now >= self.expires_at
    }
}

fn static_key(key: &str) -> &'static str {
    match key {
        "v" => "v",
        "h" => "h",
        "s" => "s",
        "e" => "e",
        "r" => "r",
        _ => "n",
    }
}

/// Plain decimal digits only: no sign, no spaces.
fn parse_decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// RFC 3986 percent-decoding to UTF-8. `+` stays `+`: this is a URI, not a form.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let pair = bytes.get(i + 1..i + 3)?;
            if !pair.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Encodes everything except RFC 3986 unreserved characters.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    const S: &str = "AAECAwQFBgcICQoLDA0ODw";

    fn minimal() -> String {
        format!("oml:pair?v=0.1&h={H}&s={S}&e=1767225600")
    }

    #[test]
    fn a_minimal_offer_parses() {
        let offer = Offer::parse(&minimal()).unwrap();
        assert_eq!(offer.host_id.to_string(), H);
        assert_eq!(
            offer.secret.as_bytes(),
            &core::array::from_fn::<u8, 16, _>(|i| i as u8)
        );
        assert_eq!(offer.expires_at, 1_767_225_600);
        assert!(offer.addrs.is_empty() && offer.relay.is_none() && offer.name.is_none());
    }

    #[test]
    fn a_full_offer_round_trips() {
        let text = format!(
            "{}&a=192.168.1.20%3A51820&a=%5Bfe80%3A%3A1%5D%3A51820&r=https%3A%2F%2Frelay.example&n=Study%20Mac%20%E2%80%93%20%C3%BC",
            minimal()
        );
        let offer = Offer::parse(&text).unwrap();
        assert_eq!(offer.addrs.len(), 2);
        assert_eq!(offer.addrs[1].to_string(), "[fe80::1]:51820");
        assert_eq!(offer.relay.as_deref(), Some("https://relay.example"));
        assert_eq!(offer.name.as_deref(), Some("Study Mac – ü"));
        assert_eq!(offer.to_uri(), text);
        assert_eq!(Offer::parse(&offer.to_uri()).unwrap(), offer);
    }

    #[test]
    fn unencoded_addresses_are_read_too() {
        let offer = Offer::parse(&format!("{}&a=10.0.0.2:4433&a=[::1]:4433", minimal())).unwrap();
        assert_eq!(offer.addrs.len(), 2);
    }

    #[test]
    fn unknown_parameters_are_ignored() {
        assert!(Offer::parse(&format!("{}&x=1&future=yes", minimal())).is_ok());
    }

    #[test]
    fn bad_offers_are_refused_with_the_reason() {
        let cases = [
            (
                format!("oml:pairing?v=0.1&h={H}&s={S}&e=1"),
                OfferError::NotAnOffer,
            ),
            (
                format!("oml:pair?h={H}&s={S}&e=1"),
                OfferError::Missing("v"),
            ),
            (
                format!("oml:pair?v=0.2&h={H}&s={S}&e=1"),
                OfferError::UnsupportedVersion("0.2".into()),
            ),
            (
                format!("oml:pair?v=0.1&s={S}&e=1"),
                OfferError::Missing("h"),
            ),
            (
                format!("oml:pair?v=0.1&h={}&s={S}&e=1", H.to_uppercase()),
                OfferError::Invalid("h"),
            ),
            (format!("{}&h={H}", minimal()), OfferError::Repeated("h")),
            (
                format!("oml:pair?v=0.1&h={H}&s={S}=&e=1"),
                OfferError::Invalid("s"),
            ),
            (
                format!("oml:pair?v=0.1&h={H}&s=AAECAwQFBgcICQoLDA0ODx&e=1"),
                OfferError::Invalid("s"),
            ),
            (
                format!("oml:pair?v=0.1&h={H}&s=AAECAwQFBgcICQoLDA0O&e=1"),
                OfferError::Invalid("s"),
            ),
            (
                format!("oml:pair?v=0.1&h={H}&s={S}&e=-1"),
                OfferError::Invalid("e"),
            ),
            (
                format!("oml:pair?v=0.1&h={H}&s={S}"),
                OfferError::Missing("e"),
            ),
            (
                format!("{}&a=example.com:80", minimal()),
                OfferError::Invalid("a"),
            ),
            (format!("{}&n=%E2%80", minimal()), OfferError::Invalid("n")),
            (format!("{}&n=%zz", minimal()), OfferError::Invalid("n")),
            (format!("{}&n=%+1", minimal()), OfferError::Invalid("n")),
            (format!("{}&n=abc%4", minimal()), OfferError::Invalid("n")),
            (
                format!("{}&n={}", minimal(), "x".repeat(65)),
                OfferError::NameTooLong,
            ),
        ];
        for (text, want) in cases {
            assert_eq!(Offer::parse(&text), Err(want), "{text}");
        }
    }

    #[test]
    fn a_name_of_64_characters_is_fine() {
        let text = format!("{}&n={}", minimal(), "%C3%BC".repeat(64));
        assert_eq!(
            Offer::parse(&text).unwrap().name.unwrap().chars().count(),
            64
        );
    }

    #[test]
    fn expiry_is_reached_at_the_stated_second() {
        let offer = Offer::parse(&minimal()).unwrap();
        assert!(!offer.is_expired(1_767_225_599));
        assert!(offer.is_expired(1_767_225_600));
    }

    #[test]
    fn the_secret_never_shows_in_debug_output() {
        let offer = Offer::parse(&minimal()).unwrap();
        assert!(!format!("{offer:?}").contains(S));
    }
}
