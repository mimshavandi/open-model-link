# Test plan: the Jobs profile

**Status: all four steps have landed** (`tests/host/test_jobs.py`). What stays uncovered is listed below, under "Not covered". The spec questions found while planning are settled in the spec, and the tests follow it. This plan says what the suite will check, what it needs from a host to do so, and in which steps the work lands.

Spec: [05-jobs-and-queue.md](../../spec/05-jobs-and-queue.md) §5.2 and §5.4, the Jobs row of [07-conformance.md §7.1](../../spec/07-conformance.md), and `schemas/openapi.yaml` (`JobRequest`, `Job`, `Estimate`, `Limits`).

## Principles
- **Jobs of kind `chat` only.** They are the cheapest work every Jobs host can run, and the stub's echo model can render them. Other kinds (`speech`, `transcription`, `image`, `music`) belong to the Audio and Media plans.
- **No waiting on real time.** A job's progress is driven by test-mode controls, not by sleeping, so a run is fast and gives the same result every time. Where a control is missing, the test is skipped with the reason, as for `queue-hold` today.
- **Only what the text says.** Where the spec doesn't say what a host must do, the test is not written, and the question goes to the README's "Spec questions found" (see the end of this plan).

## What the fixture needs
Two new optional roles in `fixtures/grants.json`. Tests that need a role skip when the fixture doesn't have it.

| Role | Must have | Used for |
|---|---|---|
| `jobs` | A chat capability with a bound model, and a `long-render` whose `for` names it, with `background: true`. Limits: `long_jobs_window` `any_time`, small `max_queued_jobs` (2), `max_job_segments` (4) and `max_job_hours`, `run_on_battery: true`. | Creating, events, cancel, results, limits. |
| `jobs-ask` | The same capabilities, with `long_jobs_window` `ask`. | Asking for each job (§5.4). |

`primary` keeps no `long-render`, so a job from `primary` tests `outside_grant` for a grant without it.

`run_on_battery: true` keeps a test laptop on battery from pausing the jobs (`on_battery`) and failing tests for a reason that has nothing to do with them.

## The test-mode controls it needs
They follow the existing ones (README, "Test-mode controls"): optional, under `/oml-test/v0/` on the loopback address, listed in `GET /oml-test/v0/controls`, and never present outside test mode.

| Control | Request | Effect |
|---|---|---|
| `job-hold` | `POST /oml-test/v0/job-hold` | From now on, no segment of any app's job starts. Jobs stay `queued`, or `running` with their finished segments done. |
| | `POST /oml-test/v0/job-step` with `{"job_id": "…", "segments": 1}` | While held, let exactly that many of the job's segments run to `done`, then hold again. `204` once they are done. |
| | `DELETE /oml-test/v0/job-hold` | Release: segments run as usual. |
| `job-approval` | `POST /oml-test/v0/job-approval` with `{"job_id": "…", "choice": "now"}`, or `"later"` with `"start_in_ms": 3600000`, or `"refuse"` | Act as the person on the host answering an `ask` (§5.4). `204`, or `404` if the job isn't waiting for approval. |
| `job-user` | `POST /oml-test/v0/job-user` with `{"job_id": "…", "action": "pause"}` (`resume`, `cancel`) | Act as the user pausing, resuming or cancelling a job on the host (§5.2.3). |
| `restart` (optional) | `POST /oml-test/v0/restart` | Stop and restart the host's job runner as after a crash, keeping what the host would keep across a real restart. `204` once it accepts requests again. |

`job-approval` is the control `ask` needs: without it, a job under `ask` can never leave `awaiting_approval` in a test.

## What the suite will check

### Creating a job (§5.2.1)
1. `POST /oml/v0/jobs` with two chat segments, from `jobs`: `202`, a valid `Job`, `state` `queued` or `running`, two segments with the sent keys.
2. By capability id and by model id (04 §4.2), as for chat.
3. **Whole-job checks before `202`**, each answered at once, with no job created (`GET /oml/v0/jobs` unchanged):
   - from `primary`, which has no `long-render`: `outside_grant`;
   - `capability` not in the `long-render`'s `for`: `outside_grant`;
   - a segment `input` with an unknown field: `unsupported_parameter`, with `param` as its path (`segments[1].input.…`);
   - a segment `input` with `model` or `stream`, which job inputs don't take: `unsupported_parameter`;
   - a duplicate segment `key`, or a key outside `A-Z a-z 0-9 . _ -` or longer than 128 characters: `invalid_request`;
   - more segments than `max_job_segments`: `outside_grant`, with `oml.limit` and `param` `segments` (05 §5.4);
   - more jobs than `max_queued_jobs`: `queue_full` (05 §5.4);
   - `options.background` where the grant's `long-render` doesn't allow it: `outside_grant`, with `param` `options.background` (05 §5.2.1). The `jobs` role has a second, foreground-only `long-render` for this.
4. The order of checks (04 §4.9) for jobs: `invalid_request` before `outside_grant` before `unsupported_parameter`, including a job over `max_job_segments`.

### States, progress and estimates (§5.2.2)
5. With `job-hold`: the job stays `queued`. Each `job-step` moves one segment to `done` and raises `progress.segments_done`. The job ends `completed` when every segment is `done`.
6. Every `Job` the host returns validates against the schema, including `Estimate`'s rule that `basis` is `null` exactly when both estimates are `null`.
7. `GET /oml/v0/jobs` lists the job for `jobs` and not for `other` (per-grant), and `GET /oml/v0/jobs/{id}` from `other` is `job_not_found`.

### Events (§5.2.3)
8. `GET /oml/v0/jobs/{id}/events` is `text/event-stream`. Driven by `job-step`, it sends a `segment` event per finished segment and a `state` event when the job ends, then closes. Each event's data is checked against its schema: `Job` for `state`, `JobSegment` for `segment`, and `JobProgressEvent` for `progress` (05 §5.2.3).
9. **Closing the stream doesn't cancel the job**: close it while held, then release and step, and the job still completes.

### Cancel and user actions (§5.2.3)
10. `POST /oml/v0/jobs/{id}/cancel` with one segment done and one queued: `200`, `state` `cancelled`, `cancelled_by` `app`; the done segment stays `done` with its result, the queued one becomes `skipped`.
11. With `job-user`: `pause` gives `paused`/`user`, `resume` brings it back, `cancel` gives `cancelled` with `cancelled_by` `user`. The app can't resume a job the user paused: there is no endpoint for it, so nothing to test beyond the state.

### Results and retention (§5.2.4)
12. `GET /oml/v0/jobs/{id}/segments/{key}` for a `done` chat segment returns the JSON a single chat completion returns (04 §4.5), validated against `ChatCompletion`.
13. For a segment not yet `done`, and an unknown key: `job_not_found` (05 §5.2.4).
14. `GET /oml/v0/host` states `job_result_retention_seconds` of at least 86400. The suite can't wait 24 hours, so it checks the stated value and that a result is still there at the end of the run.
15. `DELETE /oml/v0/jobs/{id}`: `204`; then `GET` is `job_not_found`, and so is its result.

### Saved segments (§5.2.2), with the optional `restart` control
16. With two of four segments done, `restart`: the job either resumes and doesn't render the done ones again, or is `failed` with `error.type` `internal` and `error.oml.reason` `host_restarted`. The job must still be unfinished before the restart. Afterwards it must end within 30 s, and the done segments' results must be unchanged. Only the results are compared, so a re-render that gives the same result isn't caught. The stub host keeps no jobs across a restart, so it covers only the failed branch, not resuming to completed.

### Asking for each job (§5.4 `ask`), with `jobs-ask` and `job-approval`
17. A job from `jobs-ask`: `202`, then `paused` with `paused_reason` `awaiting_approval`, and it doesn't start while unanswered, even with `background: true`.
18. `choice: now`: it leaves `awaiting_approval` and runs to `completed`.
19. `choice: later`: it becomes `paused`/`scheduled`, and not `awaiting_approval`. `estimate.start_ms` shows the chosen time (05 §5.4); since a host MAY round estimates, only that it is a positive number is checked.
20. `choice: refuse`: it ends `cancelled` with `cancelled_by` `user`, and has no done segments.
21. After the person answers, a `state` event arrives. The test reads the stream from the answer on, so a snapshot the host may or may not send when the stream opens doesn't count (05 §5.2.3 doesn't say either way). Event data is checked in test 8.
22. A job from `jobs` (`any_time`) is never `awaiting_approval`.

### `max_job_hours` and the host's state (§5.2.2, §5.4), step 4
These need host state the suite can't reach through the protocol, so each uses a control that sets it: `job-estimate` (the host's estimate of a job's length), `job-window` (every `idle_only` and daily window open or closed now), `power` (battery or mains) and `host-busy` (the host pauses long jobs for its own work). Each is set back to the host's own state with `DELETE`. Three more optional roles hold the limits: `jobs-idle` (`idle_only`), `jobs-window` (a daily window), both with `run_on_battery` `true`, and `jobs-battery` (`any_time`, `run_on_battery` `false`).

23. With an estimate over `max_job_hours`: `outside_grant`, `oml.limit` `max_job_hours`, `param` `segments`, no job created. With an estimate within it, the job is accepted.
24. With the window closed, a job from `jobs-idle` or `jobs-window` is accepted and is `paused`/`scheduled`, with no segment done; a job from `jobs` meanwhile completes. Once the window opens, it completes.
25. On battery, a job from `jobs-battery` is `paused`/`on_battery`, with no segment done; a job from `jobs` meanwhile completes. On mains, it completes.
26. With `job-hold`: a `jobs-battery` job with one of two segments done; on battery it is `paused`/`on_battery`, and after the hold is released it still has one segment done. On mains, it completes.
27. With the host busy, a new job is `paused`/`host_busy`, with no segment done; once free, it completes. The control makes the host pause, so this checks how the state is shown, not when a host pauses.

### Not covered, with the reason
- `host_offline_resumed`: a host may resume an interrupted job without showing it, so no test can require it, and the stub keeps no jobs across a restart.
- `background` with no app connected: the loopback binding has no connection to close. Each exchange is one TCP connection already, so "no app connected" is only the time between requests, and that can be tested only loosely (test 9 comes close).
- Kinds other than `chat`: in the Audio and Media plans.

## Spec questions found while planning
Four questions came up while planning: what each event's data holds, which error answers a job over a size limit, what the result of a segment that isn't done answers, and `background: true` when the grant's `long-render` doesn't allow it. They are settled in the spec (05 §5.2.1, §5.2.3, §5.2.4 and §5.4), and the tests follow it.

## Steps
Each step is one PR, with the stub host made to pass its own tests.

1. **Fixture and stub jobs.** The `jobs` role, and a job runner in the stub host: chat kind, echo model, segments in memory, `job-hold` and `job-step`. Tests 1–10 and 12–15.
2. **User actions and `ask`.** The `jobs-ask` role, `job-user` and `job-approval` in the stub. Tests 11 and 17–22.
3. **Restart.** The `restart` control, which the stub meets by failing its jobs with `host_restarted`, since it keeps nothing across a restart. Test 16.
4. **Limits and host state.** The `jobs-idle`, `jobs-window` and `jobs-battery` roles; `job-estimate`, `job-window`, `power` and `host-busy` in the stub. Tests 23–27.

The skeleton entries in `test_profiles_not_yet_covered.py` come out as each step covers them, and the README's coverage table and control table grow with them.
