"""Core profile: revocation and `grant_revoked` (spec/01-pairing.md §1.6).

Two ways to end a grant are tested:
- the app ends its own grant with DELETE /oml/v0/grant (part of the protocol);
- the user revokes it on the host, through the optional `revoke` test-mode
  control (skipped if the host doesn't offer it).

Each uses its own grant from the fixture, so the order of tests doesn't matter.
Restart the host before running the suite again: these grants stay ended.
"""

from __future__ import annotations

import pytest

from oml_conformance.client import assert_error
from oml_conformance.controls import QUEUE_HOLD, REVOKE
from oml_conformance.testing import Background, chat_body, wait_for_queue_item
from oml_conformance.transport import NoResponse

pytestmark = pytest.mark.profile("core")


def _assert_refused(client, chat_model: str) -> None:
    """§1.6: every new request from the app is refused with grant_revoked."""
    assert_error(client.get("/oml/v0/grant"), "grant_revoked")
    assert_error(client.get("/oml/v0/host"), "grant_revoked")
    assert_error(client.get("/oml/v0/capabilities"), "grant_revoked")
    assert_error(client.post("/v1/chat/completions", chat_body(chat_model)), "grant_revoked")


def test_app_ends_own_grant(client_for, grant_fixture, primary):
    g = grant_fixture["revoke-self"]
    client = client_for("revoke-self")
    before = client.get("/oml/v0/grant")
    assert before.status == 200, (
        f"revoke-self grant is not live ({before.describe()}); restart the host with the fixture before each run"
    )
    r = client.call("DELETE", "/oml/v0/grant")
    assert r.status == 204, f"DELETE /oml/v0/grant: expected 204, got {r.describe()}"
    _assert_refused(client, g.bound("chat")[0])
    assert primary.get("/oml/v0/grant").status == 200, "ending one app's grant must not affect another app"


def test_user_revokes_grant(client_for, grant_fixture, controls, primary):
    if not controls.offers(REVOKE):
        pytest.skip("host offers no revoke test-mode control, so user revocation can't be triggered")
    g = grant_fixture["revoke-user"]
    client = client_for("revoke-user")
    model = g.bound("chat")[0]
    before = client.get("/oml/v0/grant")
    assert before.status == 200, (
        f"revoke-user grant is not live ({before.describe()}); restart the host with the fixture before each run"
    )

    waiting = None
    if controls.offers(QUEUE_HOLD):
        # Put a request in the queue first: revocation must cancel it.
        controls.hold_queue(60000)
        try:
            waiting = Background(lambda: client.post("/v1/chat/completions", chat_body(model), timeout=20))
            assert wait_for_queue_item(client) is not None, "the held request never showed in GET /oml/v0/queue"
            controls.revoke(g.app_id)
            assert waiting.join(5.0), "a queued request was still open 5 s after its grant was revoked"
        finally:
            controls.release_queue()
    else:
        controls.revoke(g.app_id)

    if waiting is not None:
        # §1.6: the host closes the app's connections and cancels its queued
        # work. The spec doesn't say what the waiting exchange receives, so
        # the suite only checks that it did not complete.
        if waiting.error is not None:
            assert isinstance(waiting.error, (NoResponse, ConnectionError)), repr(waiting.error)
        else:
            assert waiting.result.status != 200, "a request queued before revocation still completed"
    _assert_refused(client, model)
    assert primary.get("/oml/v0/grant").status == 200, "revoking one app's grant must not affect another app"
