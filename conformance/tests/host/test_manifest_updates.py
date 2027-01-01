"""Manifest updates (spec/03-manifest.md §3.4): POST /oml/v0/grant/manifest.

Narrowing (only removing capabilities) applies at once. Anything else is a
widening: the host answers 202 with a pending_id, the grant's
pending_manifest shows it, the old grant applies until the user approves, a
new widening replaces the pending one, and after the user refuses the host
doesn't ask again for 24 hours.

Uses the fixture's optional `manifest` and `manifest-refuse` roles. The
user's answer comes from the optional `manifest-consent` test-mode control.
These tests change the grants for the rest of the run (restart the host
before running the suite again), and are written so their order doesn't
matter: each manifest sent differs from any the others leave in place.
"""

from __future__ import annotations

import copy

import pytest

from oml_conformance import jcs
from oml_conformance.client import assert_error
from oml_conformance.controls import MANIFEST_CONSENT
from oml_conformance.manifest_rules import rule_problems
from oml_conformance.schemas import assert_valid_component, assert_valid_response, errors_of, manifest_validator
from oml_conformance.testing import chat_body

pytestmark = pytest.mark.profile("core")

MANIFEST = "/oml/v0/grant/manifest"
CHAT = "/v1/chat/completions"
NEW_CAP = {"id": "oml-conformance-new", "type": "chat", "purpose": "Added by a widening."}
APPROVED_CAP = {"id": "oml-conformance-approved", "type": "chat", "purpose": "Added by a widening the user approves."}


def _role(grant_fixture, client_for, role: str):
    if not grant_fixture.has(role):
        pytest.skip(f"grants fixture has no `{role}` role")
    return grant_fixture[role], client_for(role)


@pytest.fixture
def consent(controls):
    if not controls.offers(MANIFEST_CONSENT):
        pytest.skip("host offers no manifest-consent test-mode control, so no one can answer a widening")
    return controls


def _changed(g, change) -> dict:
    """The role's fixture manifest with one change, checked to be valid, so a
    refusal can't be the suite's fault."""
    m = copy.deepcopy(g.manifest)
    change(m)
    problems = errors_of(manifest_validator(), m) + rule_problems(m)
    assert not problems, f"the suite built an invalid manifest: {problems}"
    return m


def _grant(client) -> dict:
    g = client.get_ok("/oml/v0/grant")
    assert_valid_component("Grant", g)
    return g


def _cap_ids(grant: dict) -> set[str]:
    return {c["id"] for c in grant["capabilities"]}


def _post_manifest(client, manifest: dict):
    """POST the manifest; a host that doesn't serve the endpoint is skipped, not failed."""
    r = client.post(MANIFEST, manifest)
    if r.status in (404, 405):
        pytest.skip(f"host does not serve POST {MANIFEST} (manifest updates, 03 §3.4): {r.describe()}")
    return r


def _widen(client, manifest: dict) -> str:
    r = _post_manifest(client, manifest)
    assert r.status == 202, f"§3.4: a widening is answered 202 Accepted, got {r.describe()}"
    body = r.json()
    assert_valid_response(MANIFEST, "post", "202", body)
    return body["pending_id"]


def _check_pending(grant: dict, pending_id: str, manifest: dict) -> None:
    pm = grant.get("pending_manifest")
    assert pm, "§3.4: the grant's pending_manifest shows a widening waiting for the user"
    assert pm.get("pending_id") == pending_id, f"pending_manifest.pending_id is {pm.get('pending_id')!r}, expected {pending_id!r}"
    if "manifest_digest" in pm:
        assert pm["manifest_digest"] == jcs.digest(manifest), "pending_manifest.manifest_digest is not the digest of the manifest sent"


def _add(cap: dict):
    return lambda m: m["capabilities"].append(dict(cap))


def _first_cap(field: str, value):
    def change(m):
        cap = m["capabilities"][0]
        cap[field] = value(cap)

    return change


WIDENINGS = [
    ("new capability", _add(NEW_CAP)),
    ("capability type", _first_cap("type", lambda c: "vision" if c["type"] == "chat" else "chat")),
    ("capability purpose", _first_cap("purpose", lambda c: c["purpose"][:270] + " Changed.")),
    (
        "capability constraints",
        _first_cap(
            "constraints",
            lambda c: {**c.get("constraints", {}), "min_context_tokens": c.get("constraints", {}).get("min_context_tokens", 0) + 1024},
        ),
    ),
    ("app.name", lambda m: m["app"].update(name=m["app"]["name"][:60] + " (2)")),
    ("app.developer", lambda m: m["app"].update(developer=m["app"].get("developer", "")[:50] + " (changed)")),
    ("purpose", lambda m: m.update(purpose=m["purpose"][:270] + " Changed.")),
]


@pytest.mark.parametrize("name,change", WIDENINGS, ids=[n for n, _ in WIDENINGS])
def test_widening_waits_for_consent(grant_fixture, client_for, name, change):
    """§3.4: everything but removing capabilities is a widening: 202 with a
    pending_id, shown in the grant's pending_manifest, and until the user
    approves, the old grant applies unchanged."""
    g, client = _role(grant_fixture, client_for, "manifest")
    before = _grant(client)
    manifest = _changed(g, change)
    pending_id = _widen(client, manifest)
    after = _grant(client)
    _check_pending(after, pending_id, manifest)
    for key in ("manifest_digest", "capabilities", "limits"):
        assert after[key] == before[key], f"§3.4: until the user approves, the old grant applies; {key} changed"
    if name == "new capability":
        assert_error(client.post(CHAT, chat_body(NEW_CAP["id"])), "outside_grant")


def test_new_widening_replaces_the_pending_one(grant_fixture, client_for):
    """§3.4: a grant has at most one pending widening; a new one replaces it."""
    g, client = _role(grant_fixture, client_for, "manifest")
    _widen(client, _changed(g, _add(NEW_CAP)))
    second = _changed(g, WIDENINGS[2][1])
    pending_id = _widen(client, second)
    _check_pending(_grant(client), pending_id, second)


def test_narrowing_is_immediate(grant_fixture, client_for):
    """§3.4: a manifest that only removes a capability takes effect at once:
    200 with the updated grant, the capability is gone from it, and a request
    for it is outside_grant. The capability kept still works."""
    g, client = _role(grant_fixture, client_for, "manifest")
    named = {f for c in g.manifest["capabilities"] if c["type"] == "long-render" for f in c["constraints"]["for"]}
    keep, drop = [c for c in g.bound("chat") if c not in named][:2]
    assert drop in _cap_ids(_grant(client)), f"{drop!r} must be in the grant before it is removed"
    r = client.post(CHAT, chat_body(drop))
    assert r.status == 200, f"{drop!r} must work before it is removed: {r.describe()}"
    manifest = _changed(g, lambda m: m.update(capabilities=[c for c in m["capabilities"] if c["id"] != drop]))
    r = _post_manifest(client, manifest)
    assert r.status == 200, f"§3.4: narrowing applies at once, answered 200 with the grant, got {r.describe()}"
    updated = r.json()
    assert_valid_response(MANIFEST, "post", "200", updated)
    assert drop not in _cap_ids(updated), "the removed capability is still in the grant returned"
    assert keep in _cap_ids(updated), "a capability that wasn't removed is gone"
    assert drop not in _cap_ids(_grant(client)), "the removed capability is still in GET /oml/v0/grant"
    assert_error(client.post(CHAT, chat_body(drop)), "outside_grant")
    r = client.post(CHAT, chat_body(keep))
    assert r.status == 200, f"the capability kept still works: {r.describe()}"


def test_approved_widening_applies(grant_fixture, client_for, consent):
    """§3.4: once the user approves a widening, it applies: the new capability
    is in the grant, nothing is pending, and manifest_digest is the approved
    manifest's (01 §1.5)."""
    g, client = _role(grant_fixture, client_for, "manifest")
    manifest = _changed(g, _add(APPROVED_CAP))
    _widen(client, manifest)
    assert APPROVED_CAP["id"] not in _cap_ids(_grant(client)), "a widening must not apply before the user approves"
    consent.answer_manifest(g.app_id, "approve")
    after = _grant(client)
    assert not after.get("pending_manifest"), "nothing is pending once the user has answered"
    assert APPROVED_CAP["id"] in _cap_ids(after), "the approved capability is not in the grant"
    assert after["manifest_digest"] == jcs.digest(manifest), "§1.5: manifest_digest is the digest of the approved manifest"


def test_refused_widening_is_not_asked_again(grant_fixture, client_for, consent):
    """§3.4: after the user refuses a widening, the old grant stays, and for 24
    hours the host answers a new widening consent_required with
    retry_after_ms, without asking the user."""
    g, client = _role(grant_fixture, client_for, "manifest-refuse")
    before = _grant(client)
    pending_id = _widen(client, _changed(g, _add(NEW_CAP)))
    assert _grant(client)["pending_manifest"]["pending_id"] == pending_id
    consent.answer_manifest(g.app_id, "refuse")
    after = _grant(client)
    assert not after.get("pending_manifest"), "nothing is pending once the user has refused"
    for key in ("manifest_digest", "capabilities"):
        assert after[key] == before[key], f"a refused widening must not change the grant; {key} changed"
    err = assert_error(client.post(MANIFEST, _changed(g, WIDENINGS[2][1])), "consent_required")
    ra = (err.get("oml") or {}).get("retry_after_ms")
    assert isinstance(ra, int) and not isinstance(ra, bool) and 0 < ra <= 24 * 3600 * 1000, (
        f"§3.4: consent_required carries retry_after_ms, within 24 hours, got {ra!r}"
    )
    assert not _grant(client).get("pending_manifest"), "a widening refused with consent_required must not wait for the user"
