//! The pairing proof, the check phrase and the manifest digest (§1.3, §1.5).

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

use crate::offer::PairingSecret;
use crate::{EndpointId, encoding};

type HmacSha256 = Hmac<Sha256>;

const PROOF_LABEL: &[u8] = b"oml-pair-v0";
const PHRASE_LABEL: &[u8] = b"oml-check-v0";

/// `SHA-256(JCS(manifest))` (§1.5): the manifest's digest, over its RFC 8785 canonical form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ManifestDigest([u8; 32]);

impl ManifestDigest {
    /// Digest of a manifest that has passed [`crate::manifest::parse`] (so it is I-JSON).
    pub fn of(manifest: &serde_json::Value) -> Self {
        let canonical = serde_jcs::to_vec(manifest).expect("a JSON value always canonicalizes");
        Self(Sha256::digest(canonical).into())
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Lowercase hex, as the grant's `manifest_digest` field carries it (§1.5).
impl fmt::Display for ManifestDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&encoding::hex(&self.0))
    }
}

impl fmt::Debug for ManifestDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ManifestDigest({self})")
    }
}

fn proof_mac(
    secret: &PairingSecret,
    host_id: &EndpointId,
    app_id: &EndpointId,
    digest: &ManifestDigest,
) -> HmacSha256 {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(PROOF_LABEL);
    mac.update(host_id.as_bytes());
    mac.update(app_id.as_bytes());
    mac.update(digest.as_bytes());
    mac
}

/// The app's proof that it knows the offer's secret, base64url without padding (§1.3 step 2):
/// `HMAC-SHA-256(secret, "oml-pair-v0" || host_id || app_id || SHA-256(JCS(manifest)))`.
pub fn proof(
    secret: &PairingSecret,
    host_id: &EndpointId,
    app_id: &EndpointId,
    digest: &ManifestDigest,
) -> String {
    encoding::b64url(
        &proof_mac(secret, host_id, app_id, digest)
            .finalize()
            .into_bytes(),
    )
}

/// The host's check of a proof (§1.3 step 3), compared in constant time. A proof that is not
/// 32 bytes of base64url without padding is simply wrong.
pub fn verify_proof(
    secret: &PairingSecret,
    host_id: &EndpointId,
    app_id: &EndpointId,
    digest: &ManifestDigest,
    proof: &str,
) -> bool {
    let Some(sent) = encoding::from_b64url::<32>(proof) else {
        return false;
    };
    proof_mac(secret, host_id, app_id, digest)
        .verify_slice(&sent)
        .is_ok()
}

/// Writes a `nonce_h` as the pairing answer carries it.
pub fn format_nonce(nonce_h: &[u8; 16]) -> String {
    encoding::b64url(nonce_h)
}

/// The host's `nonce_h` as the pairing answer carries it: 16 bytes, base64url without padding
/// (§1.3 step 4).
pub fn parse_nonce(text: &str) -> Option<[u8; 16]> {
    encoding::from_b64url(text)
}

/// The 6-digit check phrase both sides show (§1.3 step 5). `Display` writes it as two groups
/// of three with leading zeros, for example `048 213`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckPhrase(u32);

impl CheckPhrase {
    /// `uint32_be(first 4 bytes of SHA-256("oml-check-v0" || host_id || app_id || nonce_h))
    /// mod 1_000_000`. An app computes it only once the host's `nonce_h` has arrived.
    pub fn new(host_id: &EndpointId, app_id: &EndpointId, nonce_h: &[u8; 16]) -> Self {
        let hash = Sha256::new()
            .chain_update(PHRASE_LABEL)
            .chain_update(host_id.as_bytes())
            .chain_update(app_id.as_bytes())
            .chain_update(nonce_h)
            .finalize();
        let first = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]);
        Self(first % 1_000_000)
    }

    /// The number, 0 to 999 999.
    pub const fn value(&self) -> u32 {
        self.0
    }
}

impl fmt::Display for CheckPhrase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:03} {:03}", self.0 / 1000, self.0 % 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> (EndpointId, EndpointId) {
        (
            EndpointId::from_bytes([1; 32]),
            EndpointId::from_bytes([2; 32]),
        )
    }

    #[test]
    fn a_proof_verifies_and_any_change_breaks_it() {
        let (host, app) = ids();
        let secret = PairingSecret::from_bytes([7; 16]);
        let digest = ManifestDigest::of(&serde_json::json!({"oml": "0.1"}));
        let p = proof(&secret, &host, &app, &digest);
        assert_eq!(p.len(), 43);
        assert!(verify_proof(&secret, &host, &app, &digest, &p));

        let other = ManifestDigest::of(&serde_json::json!({"oml": "0.2"}));
        assert!(!verify_proof(&secret, &host, &app, &other, &p));
        assert!(!verify_proof(&secret, &app, &host, &digest, &p));
        assert!(!verify_proof(
            &PairingSecret::from_bytes([8; 16]),
            &host,
            &app,
            &digest,
            &p
        ));
        assert!(!verify_proof(&secret, &host, &app, &digest, &p[..42]));
        assert!(!verify_proof(
            &secret,
            &host,
            &app,
            &digest,
            &format!("{p}=")
        ));
    }

    #[test]
    fn the_digest_ignores_member_order_and_spacing() {
        let a: serde_json::Value = serde_json::from_str(r#"{"b": 1, "a": [1, 2]}"#).unwrap();
        let b: serde_json::Value = serde_json::from_str(r#"{"a":[1,2],"b":1}"#).unwrap();
        assert_eq!(ManifestDigest::of(&a), ManifestDigest::of(&b));
    }

    #[test]
    fn the_phrase_is_two_groups_of_three_with_leading_zeros() {
        assert_eq!(CheckPhrase(48_213).to_string(), "048 213");
        assert_eq!(CheckPhrase(7).to_string(), "000 007");
        assert_eq!(CheckPhrase(999_999).to_string(), "999 999");
        let (host, app) = ids();
        assert!(CheckPhrase::new(&host, &app, &[0; 16]).value() < 1_000_000);
        assert_eq!(
            parse_nonce("AAECAwQFBgcICQoLDA0ODw"),
            Some(core::array::from_fn(|i| i as u8))
        );
        assert_eq!(parse_nonce("AAECAwQFBgcICQoLDA0ODw=="), None);
        assert_eq!(parse_nonce("AAECAwQFBgcICQoLDA0O"), None);
    }
}
