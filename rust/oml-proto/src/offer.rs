//! The pairing offer (§1.2):
//! `oml:pair?v=0.1&h=<host id>&s=<secret>&e=<expiry>&a=<addr>&r=<relay url>&n=<host name>`.

use std::fmt;
use std::net::SocketAddr;

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{EndpointId, encoding};

const PREFIX: &str = "oml:pair?";
const VERSION: &str = "0.1";
/// The longest host name, in characters after percent-decoding (§1.2).
pub const MAX_NAME_CHARS: usize = 64;
/// How far ahead of an app's clock an offer's expiry may be, in seconds. A host sets the
/// expiry at most 10 minutes after it makes the offer (§1.2); the rest of this hour is room
/// for two clocks that disagree. The limit is this implementation's.
pub const MAX_OFFER_AHEAD_SECS: u64 = 60 * 60;

/// The longest offer text this implementation reads, in bytes. The spec sets no limit; a QR
/// code holds less than this, and an offer with every field is a few hundred bytes.
pub const MAX_OFFER_BYTES: usize = 2048;
/// The most `a` addresses this implementation reads. The spec sets no limit.
pub const MAX_ADDRS: usize = 16;

/// The one-time pairing secret: 16 bytes, base64url without padding in the offer (§1.2).
/// Its `Debug` output never shows the value, its memory is cleared when it is dropped, and it
/// can't be compared with `==`: a host checks the proof ([`crate::pairing::verify_proof`]),
/// never the secret itself.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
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
#[derive(Debug, Clone)]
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
pub enum OfferTimeError {
    #[error("the pairing offer has expired")]
    Expired,
    #[error(
        "the pairing offer expires more than an hour from now: it is not a real offer, or the \
         clock of this device or of the host is wrong"
    )]
    TooFarAhead,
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
    #[error("the offer is longer than {MAX_OFFER_BYTES} bytes")]
    TooLong,
    #[error("the offer has more than {MAX_ADDRS} addresses")]
    TooManyAddrs,
}

impl Offer {
    /// Parses offer text, scanned or pasted. Unknown parameters are ignored (§1.2). A
    /// parameter that may appear once and appears twice is refused, so that text appended to
    /// an offer can't change which host it names.
    pub fn parse(text: &str) -> Result<Self, OfferError> {
        let query = text.strip_prefix(PREFIX).ok_or(OfferError::NotAnOffer)?;
        if text.len() > MAX_OFFER_BYTES {
            return Err(OfferError::TooLong);
        }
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
                    if addrs.len() == MAX_ADDRS {
                        return Err(OfferError::TooManyAddrs);
                    }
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
        if relay.as_deref().is_some_and(|r| !is_relay_url(r)) {
            return Err(OfferError::Invalid("r"));
        }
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

    /// Whether an app may use the offer at `now` (Unix seconds): not expired, and not valid
    /// for longer than a host may make it. An offer is text from outside; its `e` can be any
    /// number, and an app must not plan its waiting by it unchecked.
    pub fn usable_at(&self, now: u64) -> Result<(), OfferTimeError> {
        if self.is_expired(now) {
            Err(OfferTimeError::Expired)
        } else if self.expires_at - now > MAX_OFFER_AHEAD_SECS {
            Err(OfferTimeError::TooFarAhead)
        } else {
            Ok(())
        }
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

/// The shape of a relay URL: `https://`, a host name or IP literal, an optional port and path;
/// no user name, no spaces or control characters. (iroh relays are reached over HTTPS.)
fn is_relay_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_ok = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').is_some_and(|(addr, port)| {
            addr.parse::<std::net::Ipv6Addr>().is_ok()
                && (port.is_empty() || port.strip_prefix(':').is_some_and(is_port))
        }),
        None => {
            let (name, port) = match authority.rsplit_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (authority, None),
            };
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
                && port.is_none_or(is_port)
        }
    };
    host_ok && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn is_port(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) && text.parse::<u16>().is_ok()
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
        let enc = |relay: &str| format!("{}&r={}", minimal(), percent_encode(relay));
        let cases = [
            (
                format!("{}&x={}", minimal(), "x".repeat(MAX_OFFER_BYTES)),
                OfferError::TooLong,
            ),
            (
                format!("{}{}", minimal(), "&a=10.0.0.1:1".repeat(MAX_ADDRS + 1)),
                OfferError::TooManyAddrs,
            ),
            (enc("http://relay.example"), OfferError::Invalid("r")),
            (enc("https://user@relay.example"), OfferError::Invalid("r")),
            (enc("https://"), OfferError::Invalid("r")),
            (enc("https://relay.example:99999"), OfferError::Invalid("r")),
            (enc("https://relay.example/a b"), OfferError::Invalid("r")),
            (enc("https://[::1"), OfferError::Invalid("r")),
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
            assert_eq!(Offer::parse(&text).unwrap_err(), want, "{text}");
        }
    }

    #[test]
    fn relay_urls_with_a_port_a_path_or_an_ip_literal_are_read() {
        for relay in [
            "https://relay.example",
            "https://relay.example:8443/x",
            "https://[2001:db8::1]:443",
            "https://192.0.2.7",
        ] {
            let text = format!("{}&r={}", minimal(), percent_encode(relay));
            assert_eq!(Offer::parse(&text).unwrap().relay.as_deref(), Some(relay));
        }
        let most = format!("{}{}", minimal(), "&a=10.0.0.1:1".repeat(MAX_ADDRS));
        assert_eq!(Offer::parse(&most).unwrap().addrs.len(), MAX_ADDRS);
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

    #[test]
    fn an_offer_is_usable_until_it_expires_and_not_if_it_expires_too_late() {
        let offer = |expires_at| {
            let id = "ab".repeat(32);
            Offer::parse(&format!(
                "oml:pair?v=0.1&h={id}&s=AAECAwQFBgcICQoLDA0ODw&e={expires_at}"
            ))
            .unwrap()
        };
        let now = 1_800_000_000;
        assert_eq!(offer(now + 1).usable_at(now), Ok(()));
        assert_eq!(offer(now + MAX_OFFER_AHEAD_SECS).usable_at(now), Ok(()));
        assert_eq!(offer(now).usable_at(now), Err(OfferTimeError::Expired));
        assert_eq!(offer(0).usable_at(now), Err(OfferTimeError::Expired));
        for too_late in [now + MAX_OFFER_AHEAD_SECS + 1, u64::MAX] {
            assert_eq!(
                offer(too_late).usable_at(now),
                Err(OfferTimeError::TooFarAhead)
            );
            assert_eq!(
                offer(too_late).usable_at(0),
                Err(OfferTimeError::TooFarAhead)
            );
        }
    }
}
