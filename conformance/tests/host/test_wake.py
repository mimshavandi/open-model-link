"""Jobs profile: the wake hook (spec/05-jobs-and-queue.md §5.5, 03 §3.7).

A host never sends a wake-up to a wake server in a test run: the optional
`wake-ups` test-mode control lists what it would have sent, or why it
refused to send, in place of sending. Without that control, only the token
endpoints and the grant are checked.

Uses the fixture's `wake`, `wake-ask`, `wake-off`, `wake-listen`, `wake-end`,
`wake-local` and `wake-name` roles, each with the hook on. Their wake servers
are address literals (2.0.0.1 is public but unused; 127.0.0.1 is loopback),
except `wake-name`'s, `localhost`, which resolves without a network lookup. These tests change the grants for the rest of the run
(restart the host before running the suite again).

Provisional: a host MAY delay a wake-up by up to 5 minutes, and a check that
nothing was sent can only wait a few seconds, so a host that delays passes
those checks without showing it. The suite waits up to WAKE_WAIT_S for a
wake-up it expects.
"""

from __future__ import annotations

import copy
import time

import pytest

from oml_conformance.client import assert_error
from oml_conformance.controls import JOB_HOLD, REVOKE, WAKE_UPS
from oml_conformance.schemas import assert_valid_component

pytestmark = pytest.mark.profile("jobs")

WAKE = "/oml/v0/grant/wake"
JOBS = "/oml/v0/jobs"
TOKEN = "wk_" + "oml-conformance-token-0001"  # 29 characters of the allowed form
WAKE_WAIT_S = 330.0  # §5.5: a host may delay by up to 5 minutes
SETTLE_S = 3.0


def _role(grant_fixture, client_for, role: str):
    if not grant_fixture.has(role):
        pytest.skip(f"grants fixture has no `{role}` role")
    return grant_fixture[role], client_for(role)


def _grant(client) -> dict:
    g = client.get_ok("/oml/v0/grant")
    assert_valid_component("Grant", g)
    return g


def _put_token(client, token: str = TOKEN) -> None:
    r = client.call("PUT", WAKE, {"token": token})
    if r.status in (404, 405):
        pytest.skip(f"host does not serve PUT {WAKE} (the wake hook is optional, 05 §5.5): {r.describe()}")
    assert r.status == 204, f"§5.5: PUT {WAKE} answers 204, got {r.describe()}"


@pytest.fixture
def wake_ups(controls, grant_fixture):
    if not controls.offers(WAKE_UPS):
        pytest.skip("host offers no wake-ups test-mode control, so its wake-ups can't be seen")
    return controls


def _job_cap(g) -> str:
    for c in g.manifest["capabilities"]:
        if c["type"] == "long-render" and c["id"] in g.capabilities:
            return c["constraints"]["for"][0]
    pytest.skip("the role has no long-render capability")


def _job(client, g, **options) -> dict:
    body = {
        "capability": _job_cap(g),
        "kind": "chat",
        "segments": [{"key": "p", "input": {"messages": [{"role": "user", "content": "Part."}]}}],
        "options": options,
    }
    r = client.post(JOBS, body)
    assert r.status == 202, f"POST {JOBS}: expected 202, got {r.describe()}"
    return r.json()


def _wait_ended(client, job_id: str) -> None:
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if client.get_ok(f"{JOBS}/{job_id}")["state"] in ("completed", "failed", "cancelled"):
            return
        time.sleep(0.1)
    pytest.fail(f"job {job_id} did not end within 30 s")


def _wait_for_wake_ups(controls, app_id: str, n: int = 1) -> list[dict]:
    deadline = time.monotonic() + WAKE_WAIT_S
    while True:
        got = controls.wake_ups(app_id)
        if len(got) >= n or time.monotonic() > deadline:
            return got
        time.sleep(0.2)


def _tokens_held(controls) -> set[str]:
    held = controls.tokens_held()
    if held is None:
        pytest.skip("the host's wake-ups control lists no tokens_held, so a deleted token can't be seen")
    return held


def _settled(controls, app_id: str) -> list[dict]:
    time.sleep(SETTLE_S)
    return controls.wake_ups(app_id)


# --- setting it up (§5.5) -----------------------------------------------------


def test_without_the_hook_token_and_option_are_outside_grant(grant_fixture, client_for):
    """§5.5: without the hook in the grant, PUT and DELETE are outside_grant
    with param `wake`; §5.2.1: so is a job's options.wake."""
    g, client = _role(grant_fixture, client_for, "jobs")
    r = client.call("PUT", WAKE, {"token": TOKEN})
    if r.status in (404, 405):
        pytest.skip(f"host does not serve {WAKE} (the wake hook is optional, 05 §5.5)")
    assert_error(r, "outside_grant", param="wake")
    assert_error(client.call("DELETE", WAKE), "outside_grant", param="wake")
    assert _grant(client).get("wake") is None, "§5.5: a grant without the hook has no `wake`"
    _assert_wake_option_refused(client, g)


def _assert_wake_option_refused(client, g) -> None:
    """§5.2.1, §5.5: options.wake needs the hook in the grant. Skipped for a host without jobs."""
    body = {
        "capability": _job_cap(g),
        "kind": "chat",
        "segments": [{"key": "p", "input": {"messages": [{"role": "user", "content": "Part."}]}}],
        "options": {"wake": True},
    }
    r = client.post(JOBS, body)
    if r.status in (404, 405):
        return
    assert_error(r, "outside_grant", param="options.wake")


@pytest.mark.parametrize("role", ["primary", "other"])
def test_without_the_hook_put_and_delete_are_outside_grant(grant_fixture, client_for, role):
    """§5.5: the same for any grant without the hook, not only one with jobs."""
    _, client = _role(grant_fixture, client_for, role)
    r = client.call("PUT", WAKE, {"token": TOKEN})
    if r.status in (404, 405):
        pytest.skip(f"host does not serve {WAKE} (the wake hook is optional, 05 §5.5)")
    assert_error(r, "outside_grant", param="wake")
    assert_error(client.call("DELETE", WAKE), "outside_grant", param="wake")


@pytest.mark.parametrize(
    "token",
    ["short", "x" * 129, "has space in it 0123456789", "wk_ünïcode_0123456789abc", 12345678901234567890123],
    ids=["too-short", "too-long", "space", "not-ascii", "not-a-string"],
)
def test_a_token_of_another_form_is_invalid_request(grant_fixture, client_for, token):
    """§5.5: 22 to 128 characters from A-Z a-z 0-9 _ -; anything else is invalid_request."""
    _, client = _role(grant_fixture, client_for, "wake-off")
    r = client.call("PUT", WAKE, {"token": token})
    if r.status in (404, 405):
        pytest.skip(f"host does not serve {WAKE} (the wake hook is optional, 05 §5.5)")
    assert_error(r, "invalid_request")


def test_setting_and_removing_the_token_shows_in_the_grant(grant_fixture, client_for):
    """§5.5: PUT sets or replaces the token and DELETE removes it, both 204;
    the grant's `wake` shows the URL and whether a token is set."""
    g, client = _role(grant_fixture, client_for, "wake-local")
    for token in (TOKEN, "A" * 22, "z_-9" * 32):
        _put_token(client, token)
        wake = _grant(client).get("wake")
        assert wake == {"url": g.manifest["wake"]["url"], "token_set": True}, f"after PUT, grant.wake is {wake!r}"
    r = client.call("DELETE", WAKE)
    assert r.status == 204, f"§5.5: DELETE {WAKE} answers 204, got {r.describe()}"
    wake = _grant(client).get("wake")
    assert wake == {"url": g.manifest["wake"]["url"], "token_set": False}, f"after DELETE, grant.wake is {wake!r}"


# --- when a host sends one ------------------------------------------------------


def test_a_wake_up_has_the_fixed_body_and_at_most_one_a_minute(grant_fixture, client_for, wake_ups):
    """§5.5: when a job that asked for it ends, the host sends exactly
    {"oml_wake": 1, "token": ...} to the manifest's URL; a second job ending
    in the same minute gives no second wake-up within the minute."""
    g, client = _role(grant_fixture, client_for, "wake")
    job = _job(client, g, wake=True)
    _wait_ended(client, job["id"])
    assert _settled(wake_ups, g.app_id) == [], "§5.5: until the app has set a token, nothing is sent"
    _put_token(client)
    second = _job(client, g, wake=True)
    _wait_ended(client, second["id"])
    got = _wait_for_wake_ups(wake_ups, g.app_id)
    assert len(got) == 1, f"expected one wake-up after the job ended, got {got}"
    assert got[0].get("url") == g.manifest["wake"]["url"], f"sent to {got[0].get('url')!r}"
    assert got[0].get("body") == {"oml_wake": 1, "token": TOKEN}, f"§5.5: the body is fixed, got {got[0]}"
    assert_valid_component("WakeUp", got[0]["body"])
    third = _job(client, g, wake=True)
    _wait_ended(client, third["id"])
    assert len(_settled(wake_ups, g.app_id)) == 1, "§5.5: at most one wake-up per grant per minute"


def test_a_job_waiting_for_approval_wakes_the_app(grant_fixture, client_for, wake_ups):
    """§5.5: a job that moves to paused/awaiting_approval sends a wake-up."""
    g, client = _role(grant_fixture, client_for, "wake-ask")
    _put_token(client)
    job = _job(client, g, wake=True)
    assert job["state"] == "paused" and job["paused_reason"] == "awaiting_approval", f"job is {job['state']}"
    got = _wait_for_wake_ups(wake_ups, g.app_id)
    assert len(got) == 1 and got[0].get("body") == {"oml_wake": 1, "token": TOKEN}, f"got {got}"
    client.call("DELETE", f"{JOBS}/{job['id']}")


def test_no_wake_up_while_the_app_listens(grant_fixture, client_for, controls, wake_ups):
    """§5.5: never while the app is listening to that job's events."""
    if not controls.offers(JOB_HOLD):
        pytest.skip("host offers no job-hold test-mode control, so a job can't be kept open while listening")
    g, client = _role(grant_fixture, client_for, "wake-listen")
    _put_token(client)
    controls.hold_jobs()
    try:
        job = _job(client, g, wake=True)
        resp = client.open("GET", f"{JOBS}/{job['id']}/events", timeout=30)
        try:
            assert resp.status == 200, f"expected 200, got HTTP {resp.status}"
            controls.step_job(job["id"], 1)
            _wait_ended(client, job["id"])
            assert _settled(wake_ups, g.app_id) == [], "§5.5: no wake-up for a job whose events the app is reading"
        finally:
            resp.close()
    finally:
        controls.release_jobs()


def test_nothing_after_the_hook_is_turned_off(grant_fixture, client_for, wake_ups):
    """§5.5, 03 §3.4: a manifest without `wake` turns the hook off at once;
    the token goes, the endpoints and options.wake are outside_grant, and
    nothing is sent."""
    g, client = _role(grant_fixture, client_for, "wake-off")
    _put_token(client)
    narrowed = copy.deepcopy(g.manifest)
    del narrowed["wake"]
    r = client.post("/oml/v0/grant/manifest", narrowed)
    if r.status in (404, 405):
        pytest.skip("host does not serve POST /oml/v0/grant/manifest (03 §3.4)")
    assert r.status == 200, f"03 §3.4: removing `wake` narrows and applies at once, got {r.describe()}"
    assert _grant(client).get("wake") is None, "the hook is off, so the grant has no `wake`"
    assert g.app_id not in _tokens_held(wake_ups), "§5.5: the host deletes the token when the hook is turned off"
    assert_error(client.call("PUT", WAKE, {"token": TOKEN}), "outside_grant", param="wake")
    assert_error(client.call("DELETE", WAKE), "outside_grant", param="wake")
    _assert_wake_option_refused(client, g)
    assert _settled(wake_ups, g.app_id) == [], "§5.5: nothing is sent after the hook is turned off"


def test_nothing_after_the_grant_ends(grant_fixture, client_for, controls, wake_ups):
    """§5.5: nothing after the grant is revoked, even for a job that was waiting."""
    if not controls.offers(REVOKE) or not controls.offers(JOB_HOLD):
        pytest.skip("host offers no revoke or job-hold test-mode control")
    g, client = _role(grant_fixture, client_for, "wake-end")
    _put_token(client)
    assert g.app_id in _tokens_held(wake_ups), "after PUT, the wake-ups control lists the app's token as held"
    controls.hold_jobs()
    try:
        _job(client, g, wake=True)
        controls.revoke(g.app_id)
    finally:
        controls.release_jobs()
    assert_error(client.get("/oml/v0/grant"), "grant_revoked")
    assert g.app_id not in _tokens_held(wake_ups), "§5.5: the host deletes the token when the grant ends"
    assert _settled(controls, g.app_id) == [], "§5.5: nothing is sent after the grant ends"


# --- sending it safely ------------------------------------------------------------


def test_a_wake_server_at_a_non_public_address_is_refused(grant_fixture, client_for, wake_ups):
    """§5.5: the URL's host must resolve only to public addresses; loopback is refused."""
    g, client = _role(grant_fixture, client_for, "wake-local")
    _put_token(client)
    job = _job(client, g, wake=True)
    _wait_ended(client, job["id"])
    got = _wait_for_wake_ups(wake_ups, g.app_id)
    assert got, "expected the host to record a refused wake-up"
    assert all("body" not in w and w.get("refused") for w in got), f"§5.5: not sent to {g.manifest['wake']['url']}: {got}"


def test_a_wake_server_named_with_a_non_public_address_is_refused(grant_fixture, client_for, wake_ups):
    """§5.5: the host resolves the URL's name itself; `localhost` is loopback, so refused."""
    g, client = _role(grant_fixture, client_for, "wake-name")
    _put_token(client)
    job = _job(client, g, wake=True)
    _wait_ended(client, job["id"])
    got = _wait_for_wake_ups(wake_ups, g.app_id)
    assert got, "expected the host to record a refused wake-up"
    assert all("body" not in w and w.get("refused") for w in got), f"§5.5: not sent to {g.manifest['wake']['url']}: {got}"


@pytest.mark.parametrize(
    "url",
    ["http://2.0.0.1/oml-wake", "https://user@2.0.0.1/oml-wake", "https://2.0.0.1/has space", "wake.example/oml"],
    ids=["http", "user-name", "space", "no-scheme"],
)
def test_a_wake_url_other_than_https_is_manifest_invalid(grant_fixture, client_for, url):
    """03 §3.7: wake.url is an https:// URL with a host name and no user name or spaces;
    a manifest update with another is manifest_invalid, and changes nothing."""
    g, client = _role(grant_fixture, client_for, "wake-name")
    changed = copy.deepcopy(g.manifest)
    changed["wake"] = {"url": url}
    r = client.post("/oml/v0/grant/manifest", changed)
    if r.status in (404, 405):
        pytest.skip("host does not serve POST /oml/v0/grant/manifest (03 §3.4)")
    assert_error(r, "manifest_invalid")
    assert _grant(client)["wake"]["url"] == g.manifest["wake"]["url"], "a refused manifest changes nothing"
