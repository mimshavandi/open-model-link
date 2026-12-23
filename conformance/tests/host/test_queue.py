"""Queue behaviour (spec/05-jobs-and-queue.md §5.1, §5.3; spec/04-api.md §4.4;
spec/07-conformance.md §7.2.5 and §7.2.6).

A busy queue can't be reached through the protocol alone, so these tests use
the optional `queue-hold` test-mode control and are skipped if the host
doesn't offer it. They send chat requests, so they belong to the Chat profile.
"""

from __future__ import annotations

import json

import pytest

from oml_conformance import sse
from oml_conformance.client import assert_error
from oml_conformance.schemas import assert_valid_component
from oml_conformance.testing import Background, chat_body, wait_for_queue_item

pytestmark = pytest.mark.profile("chat")

CHAT = "/v1/chat/completions"
AT_ONCE_SECONDS = 2.0  # the bound a conformance run uses for "at once" (07 §7.3)


def test_queue_busy_at_once(primary, chat_cap, held_queue):
    """§5.1 and §7.2.5: if the estimated wait is longer than OML-Max-Wait, the
    host answers queue_busy at once, with the position and estimate."""
    held_queue(60000)
    r = primary.post(CHAT, chat_body(chat_cap), headers={"OML-Max-Wait": "1000"}, timeout=AT_ONCE_SECONDS + 5)
    err = assert_error(r, "queue_busy")
    assert r.elapsed < AT_ONCE_SECONDS, f"queue_busy took {r.elapsed:.2f} s; it must come at once"
    oml = err.get("oml", {})
    assert isinstance(oml.get("position"), int), "§5.1: queue_busy carries the position"
    assert "estimated_wait_ms" in oml, "§5.1: queue_busy carries the estimate"


def test_queue_busy_without_estimate(primary, chat_cap, held_queue):
    """§5.1 and §7.2.5: if the work would not start at once and the host has no
    estimate, it answers queue_busy at once, with estimated_wait_ms null."""
    held_queue(None)
    r = primary.post(CHAT, chat_body(chat_cap), headers={"OML-Max-Wait": "1000"}, timeout=AT_ONCE_SECONDS + 5)
    err = assert_error(r, "queue_busy")
    assert r.elapsed < AT_ONCE_SECONDS, f"queue_busy took {r.elapsed:.2f} s; it must come at once"
    oml = err.get("oml", {})
    assert isinstance(oml.get("position"), int), "§5.1: queue_busy carries the position"
    assert "estimated_wait_ms" in oml and oml["estimated_wait_ms"] is None, (
        f"§5.1: with no estimate, estimated_wait_ms is null, got {oml.get('estimated_wait_ms', 'missing')!r}"
    )


def _queued_request(client, chat_cap):
    """Start a chat request that will wait in the held queue; return (background, queue item)."""
    bg = Background(lambda: client.post(CHAT, chat_body(chat_cap), timeout=30))
    item = wait_for_queue_item(client)
    assert item is not None, "a request waiting in the queue never showed in GET /oml/v0/queue"
    return bg, item


def test_queue_shows_own_waiting_request(primary, other, chat_cap, controls, held_queue):
    """§5.3: GET /oml/v0/queue shows this app's own queued work, never other apps'."""
    held_queue(60000)
    bg, item = _queued_request(primary, chat_cap)
    state = primary.get_ok("/oml/v0/queue")
    assert_valid_component("QueueState", state)
    assert isinstance(item["position"], int) and item["position"] >= 0
    wait = item["estimated_wait_ms"]
    assert wait is None or isinstance(wait, int), "§5.3: estimated_wait_ms is an integer or null"
    other_state = other.get_ok("/oml/v0/queue")
    assert_valid_component("QueueState", other_state)
    assert other_state["items"] == [], "§5.3: an app must not see another app's queued work"
    controls.release_queue()
    assert bg.join(10), "the request did not finish after the queue was released"
    assert bg.error is None, repr(bg.error)
    assert bg.result.status == 200, bg.result.describe()


def test_null_estimate_when_unknown(primary, chat_cap, controls, held_queue):
    """§5.3 and §7.2.6: with no wait estimate, the host sends null, not a made-up number."""
    held_queue(None)
    bg, item = _queued_request(primary, chat_cap)
    assert item["estimated_wait_ms"] is None, (
        f"the host has no estimate, so estimated_wait_ms must be null, got {item['estimated_wait_ms']!r}"
    )
    assert item.get("basis", "missing") is None, f"§5.2.2: basis is null when the estimate is, got {item.get('basis')!r}"
    controls.release_queue()
    assert bg.join(10), "the request did not finish after the queue was released"
    assert bg.error is None, repr(bg.error)
    assert bg.result.status == 200, bg.result.describe()


def test_queue_events_in_stream(primary, chat_cap, controls, held_queue):
    """§4.4: with OML-Queue-Events: 1 the host MAY send `: oml-queue {json}`
    comment lines while the request waits. If it does, check their shape."""
    held_queue(60000)
    collected: dict = {}

    def run():
        resp = primary.open(
            "POST", CHAT, chat_body(chat_cap, stream=True), headers={"OML-Queue-Events": "1"}, timeout=30
        )
        collected["status"] = resp.status
        comments, done = [], False
        for it in sse.parse(resp.iter_lines()):
            if it.comment is not None:
                comments.append(it.comment)
            elif it.event.data == "[DONE]":
                done = True
        collected["comments"], collected["done"] = comments, done

    bg = Background(run)
    assert wait_for_queue_item(primary) is not None, "the streamed request never showed in GET /oml/v0/queue"
    bg.join(1.5)  # give the host time to send some queue events
    controls.release_queue()
    assert bg.join(10), "the stream did not finish after the queue was released"
    assert bg.error is None, repr(bg.error)
    assert collected["status"] == 200
    assert collected["done"], "§4.4: the stream must end with data: [DONE]"
    queue_comments = [c for c in collected["comments"] if c.startswith("oml-queue ")]
    if not queue_comments:
        pytest.skip("host sent no queue events (they are a MAY)")
    for c in queue_comments:
        fields = json.loads(c[len("oml-queue ") :])
        assert isinstance(fields.get("position"), int) and fields["position"] >= 0
        assert "estimated_wait_ms" in fields
        assert fields["estimated_wait_ms"] is None or isinstance(fields["estimated_wait_ms"], int)
