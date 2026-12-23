"""Jobs profile, conformance/plans/jobs.md: creating a job, states and progress,
events, cancel, results and deletion, the user's actions on the host, asking
for each job, and saved segments across a restart (spec/05-jobs-and-queue.md
§5.2, §5.4).

Chat jobs only, from the fixture's optional `jobs` and `jobs-ask` roles. Tests
that need a job to wait, or someone on the host to act, use the optional
`job-hold`, `job-user`, `job-approval` and `restart` test-mode controls, and
skip without them. Numbers in the docstrings are the plan's test numbers.
"""

from __future__ import annotations

import json
import time

import pytest

from oml_conformance import sse
from oml_conformance.client import assert_error, assert_json_content_type
from oml_conformance.controls import JOB_APPROVAL, JOB_HOLD, JOB_USER, RESTART
from oml_conformance.schemas import assert_valid_component, assert_valid_response
from oml_conformance.testing import Background

pytestmark = pytest.mark.profile("jobs")

JOBS = "/oml/v0/jobs"
UNKNOWN = "oml_conformance_unknown_field"
ENDED = ("completed", "failed", "cancelled")


@pytest.fixture(scope="session")
def jobs_grant(grant_fixture):
    if not grant_fixture.has("jobs"):
        pytest.skip("grants fixture has no `jobs` role")
    return grant_fixture["jobs"]


@pytest.fixture(scope="session")
def jobs(client_for, jobs_grant):
    return client_for("jobs")


@pytest.fixture(scope="session")
def job_cap(jobs_grant) -> str:
    """A bound chat capability that the grant's long-render names in `for`."""
    for c in jobs_grant.manifest["capabilities"]:
        if c["type"] == "long-render" and c["id"] in jobs_grant.capabilities:
            for cap in c["constraints"]["for"]:
                if cap in jobs_grant.bound("chat"):
                    return cap
    pytest.skip("the `jobs` role has no long-render for a bound chat capability")


@pytest.fixture
def made(jobs):
    """Job ids a test created; deleted afterwards, so the job limit isn't used up."""
    ids: list[str] = []
    yield ids
    for job_id in ids:
        jobs.call("DELETE", f"{JOBS}/{job_id}")


@pytest.fixture
def held_jobs(controls):
    if not controls.offers(JOB_HOLD):
        pytest.skip("host offers no job-hold test-mode control, so a job can't be kept waiting")
    controls.hold_jobs()
    yield controls
    controls.release_jobs()


@pytest.fixture(scope="session")
def ask_grant(grant_fixture):
    if not grant_fixture.has("jobs-ask"):
        pytest.skip("grants fixture has no `jobs-ask` role")
    return grant_fixture["jobs-ask"]


@pytest.fixture(scope="session")
def ask(client_for, ask_grant):
    return client_for("jobs-ask")


@pytest.fixture
def ask_made(ask):
    ids: list[str] = []
    yield ids
    for job_id in ids:
        ask.call("DELETE", f"{JOBS}/{job_id}")


def _needs(controls, control: str, why: str):
    if not controls.offers(control):
        pytest.skip(f"host offers no {control} test-mode control, so {why}")
    return controls


@pytest.fixture
def job_user(controls):
    return _needs(controls, JOB_USER, "the user's actions on the host can't be triggered")


@pytest.fixture
def job_approval(controls):
    return _needs(controls, JOB_APPROVAL, "no one can answer an `ask`")


def job_body(cap: str, n: int = 2, **extra) -> dict:
    segments = [{"key": f"part-{i}", "input": {"messages": [{"role": "user", "content": f"Part {i}."}]}} for i in range(n)]
    return {"capability": cap, "kind": "chat", "segments": segments, **extra}


def create(client, body: dict, made: list[str]) -> dict:
    r = client.post(JOBS, body)
    assert r.status == 202, f"POST {JOBS}: expected 202, got {r.describe()}"
    assert_json_content_type(r)
    job = r.json()
    assert_valid_response(JOBS, "post", "202", job)
    made.append(job["id"])
    return job


def get_job(client, job_id: str) -> dict:
    job = client.get_ok(f"{JOBS}/{job_id}")
    assert_valid_response(f"{JOBS}/{{job_id}}", "get", "200", job)
    return job


def wait_ended(client, job_id: str, timeout: float = 30.0) -> dict:
    deadline = time.monotonic() + timeout
    while True:
        job = get_job(client, job_id)
        if job["state"] in ENDED or time.monotonic() > deadline:
            return job
        time.sleep(0.2)


def job_ids(client) -> set[str]:
    data = client.get_ok(JOBS)
    assert_valid_response(JOBS, "get", "200", data)
    return {j["id"] for j in data["jobs"]}


# --- creating a job (§5.2.1) --------------------------------------------------


def test_create_job(jobs, job_cap, made):
    """1: 202 with the job, its segments under the keys sent."""
    job = create(jobs, job_body(job_cap), made)
    assert job["state"] in ("queued", "running", "completed"), f"a new job can't be {job['state']!r}"
    assert [s["key"] for s in job.get("segments", [])] == ["part-0", "part-1"]
    assert job["progress"]["segments_total"] == 2


def test_create_job_by_model_id(jobs, jobs_grant, job_cap, made):
    """2: `model` may name a bound model, as for chat (04 §4.2)."""
    create(jobs, job_body(job_cap, model=jobs_grant.capabilities[job_cap][0]), made)


def test_grant_without_long_render_is_outside_grant(primary, chat_cap):
    """3: from a grant with no long-render, a job is outside_grant."""
    before = job_ids(primary)
    assert_error(primary.post(JOBS, job_body(chat_cap)), "outside_grant")
    assert job_ids(primary) == before, "a refused job must not be created"


def _with(job_cap: str, change) -> dict:
    body = job_body(job_cap)
    change(body)
    return body


def _set_input(i: int, key: str, value):
    def change(body):
        body["segments"][i]["input"][key] = value

    return change


def _set_key(i: int, key: str):
    def change(body):
        body["segments"][i]["key"] = key

    return change


@pytest.mark.parametrize(
    "name,change,error,param",
    [
        ("capability not in for", lambda b: b.update(capability="oml-conformance-no-such-capability"), "outside_grant", None),
        ("unknown input field", _set_input(1, UNKNOWN, 1), "unsupported_parameter", f"segments[1].input.{UNKNOWN}"),
        ("model in an input", _set_input(0, "model", "x"), "unsupported_parameter", "segments[0].input.model"),
        ("stream in an input", _set_input(0, "stream", True), "unsupported_parameter", "segments[0].input.stream"),
        ("duplicate key", _set_key(1, "part-0"), "invalid_request", None),
        ("key with a space", _set_key(0, "part 0"), "invalid_request", None),
        ("key of 129 characters", _set_key(0, "k" * 129), "invalid_request", None),
    ],
)
def test_whole_job_checks(jobs, job_cap, name, change, error, param):
    """3: a job the host can already see is wrong is refused at once, and not created."""
    before = job_ids(jobs)
    assert_error(jobs.post(JOBS, _with(job_cap, change)), error, param=param)
    assert job_ids(jobs) == before, f"{name}: a refused job must not be created"


def test_too_many_segments_is_outside_grant(jobs, jobs_grant, job_cap):
    """3: over max_job_segments, the job can never run as it is: outside_grant,
    with oml.limit and param segments (05 §5.4)."""
    before = job_ids(jobs)
    r = jobs.post(JOBS, job_body(job_cap, jobs_grant.limits["max_job_segments"] + 1))
    err = assert_error(r, "outside_grant", param="segments")
    assert (err.get("oml") or {}).get("limit") == "max_job_segments", f"§5.4: oml.limit names the limit, got {err!r}"
    assert job_ids(jobs) == before, "a refused job must not be created"


def test_too_many_jobs_is_queue_full(jobs, jobs_grant, job_cap, held_jobs, made):
    """3: over max_queued_jobs: queue_full (05 §5.4)."""
    for _ in range(jobs_grant.limits["max_queued_jobs"]):
        create(jobs, job_body(job_cap, 1), made)
    assert_error(jobs.post(JOBS, job_body(job_cap, 1)), "queue_full")


def test_background_without_the_grant_is_outside_grant(jobs, jobs_grant):
    """3: options.background where the grant's long-render doesn't allow it is
    outside_grant, with param options.background (05 §5.2.1)."""
    cap = next(
        (
            for_cap
            for c in jobs_grant.manifest["capabilities"]
            if c["type"] == "long-render" and c["id"] in jobs_grant.capabilities and not c["constraints"].get("background")
            for for_cap in c["constraints"]["for"]
            if for_cap in jobs_grant.bound("chat")
        ),
        None,
    )
    if cap is None:
        pytest.skip("the `jobs` role has no long-render without `background` for a bound chat capability")
    before = job_ids(jobs)
    r = jobs.post(JOBS, job_body(cap, 1, options={"background": True}))
    assert_error(r, "outside_grant", param="options.background")
    assert job_ids(jobs) == before, "a refused job must not be created"


def _too_many_segments(body: dict) -> None:
    """More segments than the fixture's max_job_segments (4), each with its own key."""
    body["segments"] = [{"key": f"k{i}", "input": dict(body["segments"][0]["input"])} for i in range(10)]


@pytest.mark.parametrize(
    "first,change",
    [
        ("invalid_request", lambda b: (b.update(capability="oml-conformance-no-such-capability"), _set_key(1, "part-0")(b))),
        ("outside_grant", lambda b: b.update(capability="oml-conformance-no-such-capability", **{UNKNOWN: 1})),
        (
            "outside_grant",
            lambda b: (b.update(capability="oml-conformance-no-such-capability"), _set_input(0, UNKNOWN, 1)(b)),
        ),
        ("outside_grant", lambda b: (_too_many_segments(b), _set_input(0, UNKNOWN, 1)(b))),
    ],
)
def test_order_of_checks(jobs, job_cap, first, change):
    """4: the order of 04 §4.9 holds for jobs too."""
    assert_error(jobs.post(JOBS, _with(job_cap, change)), first)


# --- states and progress (§5.2.2) ---------------------------------------------


def test_held_job_steps_to_completed(jobs, job_cap, held_jobs, made):
    """5, 6: a held job stays queued; each step finishes one segment; then completed."""
    job = create(jobs, job_body(job_cap, 3), made)
    job = get_job(jobs, job["id"])
    assert job["state"] == "queued", f"a held job must not start, got {job['state']!r}"
    assert job["progress"]["segments_done"] == 0
    held_jobs.step_job(job["id"])
    job = get_job(jobs, job["id"])
    assert job["progress"]["segments_done"] == 1
    assert job["state"] in ("queued", "running")
    held_jobs.step_job(job["id"], 2)
    job = get_job(jobs, job["id"])
    assert job["state"] == "completed", f"every segment is done, so the job is completed, got {job['state']!r}"
    assert all(s["state"] == "done" for s in job["segments"])


def test_jobs_are_per_grant(jobs, other, job_cap, made):
    """7: an app sees its own jobs, never another app's."""
    job = create(jobs, job_body(job_cap, 1), made)
    assert job["id"] in job_ids(jobs)
    assert job["id"] not in job_ids(other), "another app's job must not be listed"
    assert_error(other.get(f"{JOBS}/{job['id']}"), "job_not_found")


# --- events (§5.2.3) ----------------------------------------------------------


EVENT_DATA = {"state": "Job", "segment": "JobSegment", "progress": "JobProgressEvent"}


def _event_names(resp) -> list[str]:
    """The names of the events, until the host ends the stream. Each event's
    data is checked against its schema (§5.2.3)."""
    names = []
    for item in sse.parse(resp.iter_lines()):
        if item.comment is not None:
            continue
        name = item.event.event
        assert name != "__unterminated__", "the event stream ended in the middle of an event"
        names.append(name)
        if name in EVENT_DATA:
            try:
                data = json.loads(item.event.data)
            except ValueError:
                raise AssertionError(f"§5.2.3: a {name} event's data is JSON, got {item.event.data[:200]!r}") from None
            assert_valid_component(EVENT_DATA[name], data)
    return names


def test_events_follow_the_job(jobs, job_cap, held_jobs, made):
    """8: §5.2.3 names the events, and sends a segment event when a segment
    changes state, so each finished segment gives at least one. Each event's
    data must match its schema; their order isn't set, so it isn't checked."""
    job = create(jobs, job_body(job_cap, 2), made)
    resp = jobs.open("GET", f"{JOBS}/{job['id']}/events", timeout=30)
    try:
        assert resp.status == 200, f"expected 200, got HTTP {resp.status}"
        ctype = (resp.header("content-type") or "").split(";")[0].strip().lower()
        assert ctype == "text/event-stream", f"§5.2.3: events are text/event-stream, got {ctype!r}"
        held_jobs.step_job(job["id"], 2)
        names = _event_names(resp)
    finally:
        resp.close()
    assert set(names) <= {"state", "segment", "progress"}, f"§5.2.3 names state, segment and progress, got {names}"
    assert names.count("segment") >= 2, f"expected at least one segment event per finished segment, got {names}"


def test_closing_events_does_not_cancel(jobs, job_cap, held_jobs, made):
    """9: closing the event stream doesn't cancel the job."""
    job = create(jobs, job_body(job_cap, 2), made)
    resp = jobs.open("GET", f"{JOBS}/{job['id']}/events", timeout=30)
    resp.close()
    held_jobs.step_job(job["id"], 2)
    assert wait_ended(jobs, job["id"])["state"] == "completed"


# --- cancel (§5.2.3) ----------------------------------------------------------


def test_cancel(jobs, job_cap, held_jobs, made):
    """10: done segments keep their results; queued ones become skipped."""
    job = create(jobs, job_body(job_cap, 2), made)
    held_jobs.step_job(job["id"])
    r = jobs.post(f"{JOBS}/{job['id']}/cancel")
    assert r.status == 200, f"POST cancel: expected 200, got {r.describe()}"
    job = r.json()
    assert_valid_response(f"{JOBS}/{{job_id}}/cancel", "post", "200", job)
    assert job["state"] == "cancelled" and job.get("cancelled_by") == "app", job
    states = {s["key"]: s["state"] for s in job["segments"]}
    assert states == {"part-0": "done", "part-1": "skipped"}, states
    assert jobs.get(f"{JOBS}/{job['id']}/segments/part-0").status == 200, "a done segment keeps its result"


# --- results and deletion (§5.2.4) --------------------------------------------


def test_result_is_a_chat_completion(jobs, job_cap, made):
    """12, 14: a done chat segment's result is a chat completion, and is still there later."""
    job = create(jobs, job_body(job_cap, 1), made)
    assert wait_ended(jobs, job["id"])["state"] == "completed"
    for _ in range(2):
        r = jobs.get(f"{JOBS}/{job['id']}/segments/part-0")
        assert r.status == 200, f"expected the result, got {r.describe()}"
        assert_json_content_type(r)
        assert_valid_component("ChatCompletion", r.json())


def test_no_result_before_done(jobs, job_cap, held_jobs, made):
    """13: only a done segment has a result: job_not_found for one that isn't
    done, and for a key the job lacks (05 §5.2.4)."""
    job = create(jobs, job_body(job_cap, 1), made)
    assert_error(jobs.get(f"{JOBS}/{job['id']}/segments/part-0"), "job_not_found")
    assert_error(jobs.get(f"{JOBS}/{job['id']}/segments/oml-conformance-no-such-key"), "job_not_found")


def test_stated_retention(host_info):
    """14: the host states a result retention of at least 24 hours."""
    assert host_info["job_result_retention_seconds"] >= 86400, "§5.2.4: retention must be at least 24 hours"


def test_delete(jobs, job_cap, made):
    """15: DELETE removes the job and its results."""
    job = create(jobs, job_body(job_cap, 1), made)
    wait_ended(jobs, job["id"])
    r = jobs.call("DELETE", f"{JOBS}/{job['id']}")
    assert r.status == 204, f"DELETE: expected 204, got {r.describe()}"
    assert_error(jobs.get(f"{JOBS}/{job['id']}"), "job_not_found")
    assert_error(jobs.get(f"{JOBS}/{job['id']}/segments/part-0"), "job_not_found")


# --- the user's actions on the host (§5.2.3) ------------------------------------


def test_user_pause_resume_and_cancel(jobs, job_cap, held_jobs, job_user, made):
    """11: the user can pause, resume or cancel any job on the host."""
    job = create(jobs, job_body(job_cap, 2), made)
    job_user.user_job(job["id"], "pause")
    job = get_job(jobs, job["id"])
    assert (job["state"], job.get("paused_reason")) == ("paused", "user"), job
    job_user.user_job(job["id"], "resume")
    job = get_job(jobs, job["id"])
    assert job["state"] in ("queued", "running"), f"after resume the job runs again, got {job['state']!r}"
    job_user.user_job(job["id"], "cancel")
    job = get_job(jobs, job["id"])
    assert (job["state"], job.get("cancelled_by")) == ("cancelled", "user"), job


# --- asking for each job (§5.4 `ask`) -------------------------------------------


def _ask_cap(ask_grant) -> str:
    for c in ask_grant.manifest["capabilities"]:
        if c["type"] == "long-render" and c["id"] in ask_grant.capabilities:
            for cap in c["constraints"]["for"]:
                if cap in ask_grant.bound("chat"):
                    return cap
    pytest.skip("the `jobs-ask` role has no long-render for a bound chat capability")


def _awaiting(client, job_id: str) -> dict:
    job = get_job(client, job_id)
    assert (job["state"], job.get("paused_reason")) == ("paused", "awaiting_approval"), (
        f"§5.4: under `ask` a job waits for the person, got {job['state']!r}/{job.get('paused_reason')!r}"
    )
    assert job["progress"]["segments_done"] == 0, "a job waiting for approval must not have run"
    return job


@pytest.mark.parametrize("background", [False, True])
def test_ask_waits_for_the_person(ask, ask_grant, ask_made, background):
    """17: accepted, then paused awaiting_approval, and not started, even in the background."""
    extra = {"options": {"background": True}} if background else {}
    job = create(ask, job_body(_ask_cap(ask_grant), 1, **extra), ask_made)
    _awaiting(ask, job["id"])
    # This only shows the job stayed waiting for half a second, not that it never starts.
    time.sleep(0.5)
    _awaiting(ask, job["id"])


def test_ask_now_runs_the_job(ask, ask_grant, job_approval, ask_made):
    """18: when the person says now, the job runs."""
    job = create(ask, job_body(_ask_cap(ask_grant), 1), ask_made)
    _awaiting(ask, job["id"])
    job_approval.approve_job(job["id"], "now")
    assert wait_ended(ask, job["id"])["state"] == "completed"


def test_ask_later_is_scheduled(ask, ask_grant, job_approval, ask_made):
    """19: when the person picks a later time, the job is scheduled, and
    estimate.start_ms shows that time (§5.4). A host MAY round estimates
    (§5.3), so only that it is a positive number is checked."""
    job = create(ask, job_body(_ask_cap(ask_grant), 1), ask_made)
    _awaiting(ask, job["id"])
    job_approval.approve_job(job["id"], "later", start_in_ms=3_600_000)
    job = get_job(ask, job["id"])
    assert (job["state"], job.get("paused_reason")) == ("paused", "scheduled"), job
    start = job["estimate"]["start_ms"]
    assert isinstance(start, int) and start > 0, f"§5.4: estimate.start_ms shows the chosen time, got {start!r}"


def test_ask_refused_is_cancelled_by_the_user(ask, ask_grant, job_approval, ask_made):
    """20: when the person refuses, the job ends cancelled by the user, with nothing done."""
    job = create(ask, job_body(_ask_cap(ask_grant), 2), ask_made)
    _awaiting(ask, job["id"])
    job_approval.approve_job(job["id"], "refuse")
    job = get_job(ask, job["id"])
    assert (job["state"], job.get("cancelled_by")) == ("cancelled", "user"), job
    assert not any(seg["state"] == "done" for seg in job["segments"]), "a refused job has no done segments"


def test_ask_answer_shows_in_events(ask, ask_grant, job_approval, ask_made):
    """21: after the person answers, a state event arrives (§5.2.3). A host may
    or may not send a snapshot when the stream opens, so only events read from
    the answer on count. Only that one comes is checked here; event data is
    checked in test 8."""
    job = create(ask, job_body(_ask_cap(ask_grant), 1), ask_made)
    _awaiting(ask, job["id"])
    resp = ask.open("GET", f"{JOBS}/{job['id']}/events", timeout=30)
    try:
        assert resp.status == 200, f"expected 200, got HTTP {resp.status}"
        events: list[tuple[float, str]] = []

        def read() -> None:
            for item in sse.parse(resp.iter_lines()):
                if item.comment is None:
                    events.append((time.monotonic(), item.event.event))

        reader = Background(read)
        time.sleep(0.5)  # let anything sent on opening arrive before the answer
        answered = time.monotonic()
        job_approval.approve_job(job["id"], "refuse")
        assert reader.join(10), "the event stream didn't end after the job was cancelled"
        assert reader.error is None, repr(reader.error)
    finally:
        resp.close()
    after = [name for at, name in events if at > answered]
    assert "state" in after, f"a state event must follow the answer; after it came {after}, before it {len(events) - len(after)}"


def test_any_time_never_awaits_approval(jobs, job_cap, made):
    """22: without `ask`, a job never waits for approval."""
    job = create(jobs, job_body(job_cap, 1), made)
    assert job.get("paused_reason") != "awaiting_approval"
    assert get_job(jobs, job["id"]).get("paused_reason") != "awaiting_approval"


# --- saved segments across a restart (§5.2.2) -----------------------------------


def test_restart_keeps_done_segments(jobs, job_cap, held_jobs, made):
    """16: after a restart the host either resumes the job to completed, or
    marks it failed with internal/host_restarted (§5.2.2). Either way, the
    segments done before the restart keep their results unchanged. Only the
    results are compared, so a host that renders a segment again with the
    same result isn't caught. The stub host keeps no jobs across a restart,
    so against it only the failed branch runs."""
    if not held_jobs.offers(RESTART):
        pytest.skip("host offers no restart test-mode control")
    job = create(jobs, job_body(job_cap, 4), made)
    held_jobs.step_job(job["id"], 2)
    pre = get_job(jobs, job["id"])
    assert pre["state"] not in ENDED, (
        f"the job must still be unfinished before the restart, or the restart tests nothing; got {pre['state']!r}"
    )
    before = {}
    for key in ("part-0", "part-1"):
        r = jobs.get(f"{JOBS}/{job['id']}/segments/{key}")
        assert r.status == 200, f"{key} is done, so it has a result: {r.describe()}"
        before[key] = r.json()
    held_jobs.restart()
    held_jobs.release_jobs()  # so a host that resumes the job can finish it
    job = wait_ended(jobs, job["id"], timeout=30.0)
    assert job["state"] in ENDED, (
        f"after the restart the job didn't end within 30 s: it is still {job['state']!r}"
    )
    if job["state"] == "failed":
        err = job.get("error") or {}
        assert err.get("type") == "internal" and (err.get("oml") or {}).get("reason") == "host_restarted", (
            f"§5.2.2: a host that can't keep jobs marks them failed with internal/host_restarted, got {err!r}"
        )
    else:
        assert job["state"] == "completed", f"a resumed job runs to completed, got {job['state']!r}"
    for key, result in before.items():
        r = jobs.get(f"{JOBS}/{job['id']}/segments/{key}")
        assert r.status == 200, f"§5.2.2: {key} was done before the restart and keeps its result: {r.describe()}"
        assert r.json() == result, f"§5.2.2: {key}'s result changed after the restart"
