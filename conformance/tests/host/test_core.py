"""Core profile: the read endpoints every host serves (spec/07-conformance.md §7.1).

GET /oml/v0/host, /oml/v0/grant, /oml/v0/capabilities, /v1/models and
/oml/v0/queue, checked against schemas/openapi.yaml and the spec text.
"""

from __future__ import annotations

import pytest

from oml_conformance import jcs
from oml_conformance.client import OmlClient, assert_error
from oml_conformance.schemas import assert_valid_component, assert_valid_response
from oml_conformance.transport import NoResponse

pytestmark = pytest.mark.profile("core")


def test_host_info(host_info):
    """§4.3: host information; §7.1: a host lists its profiles."""
    assert_valid_component("HostInfo", host_info)
    assert "0.1" in host_info["versions"], "a v0.1 host lists '0.1' in versions"
    assert "core" in host_info["profiles"], "Core is required (§7.1)"


def test_grant_matches_fixture(primary, primary_grant):
    """spec/01-pairing.md §1.5: the grant the app reads is the one the user approved."""
    grant = primary.get_ok("/oml/v0/grant")
    assert_valid_component("Grant", grant)
    assert grant["app_id"] == primary_grant.app_id
    assert grant["manifest_digest"] == jcs.digest(primary_grant.manifest), (
        "manifest_digest must be SHA-256(JCS(manifest)) of the approved manifest, in hex"
    )
    got = {c["id"]: (c["type"], set(c["models"])) for c in grant["capabilities"]}
    want = {cid: (primary_grant.cap_type(cid), set(models)) for cid, models in primary_grant.capabilities.items()}
    assert got == want, "grant capabilities differ from the approved capabilities and bound models"
    for key, value in primary_grant.limits.items():
        assert grant["limits"].get(key) == value, f"limits.{key}: expected {value!r}, got {grant['limits'].get(key)!r}"
    assert grant.get("expires_at") == primary_grant.expires_at


def test_grant_is_per_app(primary, other, other_grant):
    """Each app reads its own grant, selected by its endpoint id (spec/02-transport.md §2.6)."""
    grant = other.get_ok("/oml/v0/grant")
    assert_valid_component("Grant", grant)
    assert grant["app_id"] == other_grant.app_id
    assert {c["id"] for c in grant["capabilities"]} == set(other_grant.capabilities)
    assert grant["grant_id"] != primary.get_ok("/oml/v0/grant")["grant_id"]


def test_capabilities(primary, primary_grant):
    """§4.2: what this grant can use now; refused capabilities are absent."""
    data = primary.get_ok("/oml/v0/capabilities")
    assert_valid_response("/oml/v0/capabilities", "get", "200", data)
    by_id = {c["id"]: c for c in data["capabilities"]}
    assert set(by_id) == set(primary_grant.capabilities), (
        "capabilities must list exactly the approved capabilities of this grant"
    )
    for cid, cap in by_id.items():
        assert cap["type"] == primary_grant.cap_type(cid)
        bound = set(primary_grant.capabilities[cid])
        assert {m["id"] for m in cap["models"]} == bound, f"{cid}: models must be the bound models"
        if bound:
            assert cap["status"] in ("ready", "busy", "unavailable"), f"{cid}: has bound models but status is missing"
        else:
            assert cap["status"] == "missing", f"{cid}: no model bound, so status must be 'missing' (§4.2)"


def test_models(primary, primary_grant):
    """§4.2: GET /v1/models lists the models bound to this grant, in the OpenAI list shape."""
    data = primary.get_ok("/v1/models")
    assert_valid_response("/v1/models", "get", "200", data)
    assert {m["id"] for m in data["data"]} == primary_grant.all_models()


def test_models_are_limited_to_the_grant(other, other_grant):
    data = other.get_ok("/v1/models")
    assert_valid_response("/v1/models", "get", "200", data)
    assert {m["id"] for m in data["data"]} == other_grant.all_models()


def test_queue(primary):
    """spec/05-jobs-and-queue.md §5.3: queue feedback for this app."""
    data = primary.get_ok("/oml/v0/queue")
    assert_valid_component("QueueState", data)


def test_unknown_app_gets_no_answer(transport, grant_fixture):
    """spec/02-transport.md §2.6: an endpoint id with no grant (and no pairing
    in progress) gets its connection closed at once, without an answer."""
    stranger = OmlClient(transport, grant_fixture.no_grant_app_id)
    with pytest.raises(NoResponse):
        stranger.get("/oml/v0/host")
    with pytest.raises(NoResponse):
        stranger.get("/oml/v0/grant")


def test_unknown_path_is_unknown_endpoint(primary):
    """§4.9: a path the host doesn't serve is unknown_endpoint, whatever the body
    (the path and method are the first check)."""
    r = primary.post("/oml/v0/oml-conformance-no-such-path", body=b"not json", headers={"Content-Type": "application/json"})
    assert_error(r, "unknown_endpoint")


def test_wrong_method_is_method_not_allowed(primary):
    """§4.9: a path the host serves, with a method it doesn't accept there, is
    method_not_allowed, with an Allow header."""
    r = primary.call("PUT", "/oml/v0/host")
    assert_error(r, "method_not_allowed")
    allow = {m.strip().upper() for m in (r.header("allow") or "").split(",") if m.strip()}
    assert "GET" in allow, f"§4.9: the Allow header must list GET for /oml/v0/host, got {r.header('allow')!r}"
