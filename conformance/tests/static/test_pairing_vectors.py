"""The pairing test vectors (fixtures/vectors/pairing.json), recomputed from their inputs
with this suite's own JCS, so that the vectors and the Rust implementation are checked against
an independent implementation (spec/01-pairing.md §1.3, §1.5)."""

from __future__ import annotations

import base64
import hashlib
import hmac
import json
from pathlib import Path

import pytest

from oml_conformance import jcs, manifest_rules, offer

VECTORS = json.loads(
    (Path(__file__).resolve().parents[2] / "fixtures" / "vectors" / "pairing.json").read_text(encoding="utf-8")
)


def _b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


@pytest.mark.parametrize("case", VECTORS["pairing"], ids=lambda c: c["description"][:40])
def test_pairing_vector(case):
    host, app = bytes.fromhex(case["host_id"]), bytes.fromhex(case["app_id"])
    secret = base64.urlsafe_b64decode(case["secret"] + "==")
    assert len(host) == len(app) == 32 and len(secret) == 16
    assert manifest_rules.manifest_problems(json.dumps(case["manifest"])) == []

    canonical = jcs.canonicalize(case["manifest"])
    assert canonical == case["manifest_jcs"]
    digest = hashlib.sha256(canonical.encode("utf-8")).digest()
    assert digest.hex() == case["manifest_digest"]

    proof = hmac.new(secret, b"oml-pair-v0" + host + app + digest, hashlib.sha256).digest()
    assert _b64(proof) == case["proof"]

    nonce = base64.urlsafe_b64decode(case["nonce_h"] + "==")
    assert len(nonce) == 16
    hashed = hashlib.sha256(b"oml-check-v0" + host + app + nonce).digest()
    number = int.from_bytes(hashed[:4], "big") % 1_000_000
    assert f"{number // 1000:03d} {number % 1000:03d}" == case["check_phrase"]


def test_one_vector_has_a_phrase_with_leading_zeros():
    assert any(c["check_phrase"].startswith("0") for c in VECTORS["pairing"])


@pytest.mark.parametrize("case", VECTORS["offers"]["valid"], ids=lambda c: c["uri"][-24:])
def test_valid_offer_vector(case):
    expected = {k: case[k] for k in ("host_id", "secret", "expires_at", "addrs", "relay", "name")}
    assert offer.parse(case["uri"]) == expected


@pytest.mark.parametrize("case", VECTORS["offers"]["invalid"], ids=lambda c: c["why"])
def test_invalid_offer_vector(case):
    with pytest.raises(offer.OfferError):
        offer.parse(case["uri"])
