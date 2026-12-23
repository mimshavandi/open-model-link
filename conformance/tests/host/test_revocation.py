"""Core profile: revocation and `grant_revoked` (spec/01-pairing.md §1.6).

Two ways to end a grant are tested, each with a request waiting in the queue
when the host offers the queue-hold control:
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

pytestmark = pytest.mark.profile("core")


def _assert_refused(client, chat_model: str) -> None:
    """§1.6: every new request from the app is refused with grant_revoked."""
    assert_error(client.get("/oml/v0/grant"), "grant_revoked")
    assert_error(client.get("/oml/v0/host"), "grant_revoked")
    assert_error(client.get("/oml/v0/capabilities"), "grant_revoked")
    assert_error(client.post("/v1/chat/completions", chat_body(chat_model)), "grant_revoked")


def _assert_waiting_answered(waiting: Background) -> None:
    """§1.6: a request waiting in the queue is answered grant_revoked."""
    assert waiting.join(5.0), "a queued request was still open 5 s after its grant ended"
    assert waiting.error is None, f"the queued request got no answer ({waiting.error!r}); §1.6 says grant_revoked"
    assert_error(waiting.result, "grant_revoked")


def test_app_ends_own_grant(client_for, grant_fixture, controls, primary):
    g = grant_fixture["revoke-self"]
    client = client_for("revoke-self")
    model = g.bound("chat")[0]
    before = client.get("/oml/v0/grant")
    assert before.status == 200, (
        f"revoke-self grant is not live ({before.describe()}); restart the host with the fixture before each run"
    )
    waiting = None
    if controls.offers(QUEUE_HOLD):
        # Put a request in the queue first: ending the grant must answer it.
        controls.hold_queue(60000)
        try:
            waiting = Background(lambda: client.post("/v1/chat/completions", chat_body(model), timeout=20))
            assert wait_for_queue_item(client) is not None, "the held request never showed in GET /oml/v0/queue"
            r = client.call("DELETE", "/oml/v0/grant")
            waiting.join(5.0)
        finally:
            controls.release_queue()
    else:
        r = client.call("DELETE", "/oml/v0/grant")
    assert r.status == 204, f"DELETE /oml/v0/grant: expected 204, got {r.describe()}"
    if waiting is not None:
        _assert_waiting_answered(waiting)
    _assert_refused(client, model)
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
            waiting.join(5.0)
        finally:
            controls.release_queue()
    else:
        controls.revoke(g.app_id)

    if waiting is not None:
        _assert_waiting_answered(waiting)
    _assert_refused(client, model)
    assert primary.get("/oml/v0/grant").status == 200, "revoking one app's grant must not affect another app"
