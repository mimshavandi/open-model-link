"""Per-app limits on short requests (spec/05-jobs-and-queue.md §5.4):
`requests_per_minute` and `max_concurrent_requests`, answered with
`rate_limited` and `oml.limit` naming the limit (spec/04-api.md §4.9).

They use the fixture's optional `rate-minute` and `rate-concurrent` roles, and
send only chat completions from them: the spec doesn't say whether reads such
as GET /oml/v0/queue count as short requests, so the tests don't send any.
They send chat requests, so they belong to the Chat profile.
"""

from __future__ import annotations

import time

import pytest

from oml_conformance.client import assert_error
from oml_conformance.testing import Background, chat_body

pytestmark = pytest.mark.profile("chat")

CHAT = "/v1/chat/completions"


def _role(grant_fixture, client_for, role: str):
    if not grant_fixture.has(role):
        pytest.skip(f"grants fixture has no `{role}` role")
    g = grant_fixture[role]
    return g, client_for(role), g.bound("chat")[0]


def _check_limit_error(r, limit: str) -> None:
    err = assert_error(r, "rate_limited")
    oml = err.get("oml") or {}
    assert oml.get("limit") == limit, f"§5.4: rate_limited names the limit in oml.limit, expected {limit!r}, got {err!r}"
    if "retry_after_ms" in oml:
        ra = oml["retry_after_ms"]
        assert isinstance(ra, int) and not isinstance(ra, bool) and ra >= 0, f"retry_after_ms must be milliseconds, got {ra!r}"


def test_requests_per_minute(grant_fixture, client_for):
    """§5.4: past requests_per_minute short requests started in a minute, the
    next is rate_limited with oml.limit requests_per_minute. The spec doesn't
    say whether the minute is a sliding or a fixed one, so the test sends up to
    twice the limit plus one at once (enough for either), and checks that at
    least the limit's worth went through before the first refusal."""
    g, client, cap = _role(grant_fixture, client_for, "rate-minute")
    limit = g.limits["requests_per_minute"]
    ok = 0
    refused = None
    for _ in range(2 * limit + 1):
        r = client.post(CHAT, chat_body(cap))
        if r.status != 200:
            refused = r
            break
        ok += 1
    assert refused is not None, f"§5.4: {2 * limit + 1} requests at once, with requests_per_minute {limit}, and none refused"
    _check_limit_error(refused, "requests_per_minute")
    assert ok >= limit, f"§5.4: the first {limit} requests of a minute are within the limit, but request {ok + 1} was refused"


def test_max_concurrent_requests(grant_fixture, client_for, controls, held_queue):
    """§5.4: with max_concurrent_requests requests in flight, one more is
    rate_limited with oml.limit max_concurrent_requests. Once the first is
    answered, a new request goes through. A request waiting in the queue is in
    flight; the held queue (the `queue-hold` control) keeps it there."""
    g, client, cap = _role(grant_fixture, client_for, "rate-concurrent")
    assert g.limits["max_concurrent_requests"] == 1
    held_queue(60000)
    if controls.held_requests() is None:
        pytest.skip("host doesn't report held requests (GET /oml-test/v0/queue-hold), so the test can't tell when the first request is in flight")
    first = Background(lambda: client.post(CHAT, chat_body(cap), timeout=30))
    # Wait until the host holds it. The control is asked, not GET /oml/v0/queue,
    # which would send a second request from this app (the spec doesn't say
    # whether reads count as short requests).
    _wait_for(lambda: controls.held_requests() == 1, 10, "the first request never reached the held queue")
    assert not first.join(0), "the first request should wait in the held queue"
    _check_limit_error(client.post(CHAT, chat_body(cap), timeout=10), "max_concurrent_requests")
    controls.release_queue()
    assert first.join(10), "the first request did not finish after the queue was released"
    assert first.error is None, repr(first.error)
    assert first.result.status == 200, f"the request in flight is answered as usual: {first.result.describe()}"
    # The host may count the first request as in flight until just after its
    # response is written, so allow it a moment to drop.
    deadline = time.monotonic() + 2.0
    while True:
        r = client.post(CHAT, chat_body(cap))
        if r.status == 200 or time.monotonic() >= deadline:
            break
        _check_limit_error(r, "max_concurrent_requests")
        time.sleep(0.05)
    assert r.status == 200, f"with nothing in flight, the limit no longer applies: {r.describe()}"


def _wait_for(cond, seconds: float, message: str) -> None:
    deadline = time.monotonic() + seconds
    while not cond():
        assert time.monotonic() < deadline, message
        time.sleep(0.02)
