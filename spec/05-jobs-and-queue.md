# 5. Jobs and queue semantics, as seen by apps

> **Status: v0.1 draft.** This file says what an app can observe and rely on. How a host schedules work inside is its own business, within the rules here.

## 5.1 Every request is queued

A host has limited memory and compute, and serves its own user and several apps. So every request, short or long, passes through the host's queue.

- **Order is not first-come, first-served.** A host MAY run its own user's work first, MAY group requests that use the same model, and MAY run long jobs only when the computer is idle. Apps MUST NOT assume a fixed order.
- **Fair turns.** Among apps whose work the host treats alike, a host SHOULD give each app a fair share of turns, so one busy app can't starve another.
- **Urgency hint.** An app MAY send `OML-Priority: interactive` when a person is waiting for the answer, or `OML-Priority: background` when no one is. The host MAY use it; it is a hint, not a right. A host SHOULD watch for an app that marks everything `interactive` and MAY stop honouring its hints.
- **Maximum wait.** An app MAY send `OML-Max-Wait: <milliseconds>`. If the host estimates a longer wait before work would start, it MUST answer `queue_busy` at once ([00-overview.md §0.6](00-overview.md#06-requirement-words)), with the position and estimate, instead of holding the request. If the work would not start at once and the host has no estimate, it MUST answer `queue_busy` with `estimated_wait_ms` `null`. A host that would start the work at once runs it, estimate or not.

## 5.2 Jobs

A **job** is work too long to hold one request open for: a full audiobook chapter, a podcast episode, a song. Jobs belong to the `long-render` capability (and `music`, which is jobs only). A job:

- is **split into segments**, each rendered and saved on its own;
- **outlives the request** that created it and the app's connection: the app can disconnect and come back for results;
- has **progress**, **cancel** and **results**.

### 5.2.1 Creating a job

`POST /oml/v0/jobs`

```json
{
  "capability": "assistant",
  "model": "assistant",
  "kind": "chat",
  "title": "Notebook digest",
  "segments": [
    { "key": "nb1-p1", "input": { "messages": [ { "role": "user", "content": "Summarise these notes: …" } ] } },
    { "key": "nb1-p2", "input": { "messages": [ { "role": "user", "content": "Summarise these notes: …" } ] } }
  ],
  "options": { "background": true }
}
```

- `capability` is the capability whose work runs (it must be in the `for` list of a granted `long-render`, or be `music`). `model` follows [04-api.md §4.2](04-api.md#42-models-and-capabilities).
- `kind` is `speech`, `transcription`, `chat`, `image` or `music`. Each segment's `input` takes the same fields as the matching single request ([04-api.md](04-api.md)), without `model` and `stream`.
- `key` is the app's own id for the segment, unique in the job: 1 to 128 characters from `A-Z a-z 0-9 . _ -`, so it can be used in a URL path as is. It lets the app match results to its own source, and re-render one part by sending a new job with only the changed segments.
- `output.format`, optional, asks for the format of the segments' results where the job's kind has a choice of format, with the values its single request takes (for example a speech job's audio format, as `response_format` in [04-api.md §4.7](04-api.md#47-audio)). A host that offers no choice of format for the job's kind answers `unsupported_parameter`, with `param` `output`.
- `options.background: true` asks the host to run the job while no app is connected, if the grant's `long-render` allows `background`; if it doesn't, the job is `outside_grant`, with `param` `options.background`. It doesn't let a job start sooner than the grant's `long_jobs_window` allows: where the person chooses for each job (`ask`, §5.4), a background job waits for their answer like any other.
- `options.wake: true` asks the host to wake the app when the job ends or waits for the person's approval (§5.5). It needs the wake hook in the grant; without it, the job is `outside_grant`, with `param` `options.wake`. Without `options.wake`, no wake-up is sent for the job.
- The host answers `202 Accepted` with the job (§5.2.2). A host MUST check the whole job against the grant and limits before accepting it, and MUST reject it at once rather than fail it later for a reason it could already see.

### 5.2.2 Job and segment states

`GET /oml/v0/jobs/{id}` returns:

```json
{
  "id": "job_01J…",
  "state": "running",
  "created_at": "2026-12-17T20:00:00Z",
  "progress": { "segments_total": 40, "segments_done": 12, "fraction": 0.3 },
  "estimate": { "start_ms": 0, "finish_ms": 1260000, "basis": "measured" },
  "paused_reason": null,
  "segments": [ { "key": "nb1-p1", "state": "done", "result": "/oml/v0/jobs/job_01J…/segments/nb1-p1" } ]
}
```

| Job `state` | Meaning |
|---|---|
| `queued` | Accepted, not started. |
| `running` | At least one segment is being worked on. |
| `paused` | Not running for a stated `paused_reason`: `on_battery`, `user`, `scheduled` (waiting for the idle or night window the user set), `awaiting_approval` (waiting for the person on the host to choose when it runs, §5.4 `ask`), `host_busy`, `host_offline_resumed` (it was interrupted and is waiting to resume). |
| `completed` | Every segment is `done`. |
| `failed` | It stopped; `error` says why. Segments already `done` keep their results. |
| `cancelled` | Cancelled by the app or by the user on the host (`cancelled_by`). Done segments keep their results until deleted. |

Segments are `queued`, `running`, `done`, `failed` (with an error) or `skipped` (after cancel).

**Saved segments.** A host MUST save each finished segment's result before marking it `done`. A host that survives a restart with the job MUST resume from the segments not yet `done`, and MUST NOT render a `done` segment again. A host that can't keep jobs across a restart MUST mark them `failed`, with `error.type` `internal` and `error.oml.reason` `host_restarted`, rather than lose them silently.

**Estimates.** `estimate.start_ms` and `finish_ms` are the host's best estimate from now, and `basis` is `measured` (from timings on this machine) or `rough`. When the host has no reasonable estimate it MUST send `null`, not a guess presented as an estimate. `basis` MUST be `null` when every estimate it describes is `null`, and MUST NOT be `null` otherwise. The same holds for `estimated_wait_ms` and `basis` in queue feedback (§5.3).

### 5.2.3 Progress, cancel and pause

- `GET /oml/v0/jobs/{id}/events` streams server-sent events: `state`, `segment` (a segment changed state) and `progress`, until the job ends or the stream is closed. Closing the stream does not cancel the job.
- Each event's `data` is JSON: for `state`, the `Job` (§5.2.2); for `segment`, the segment, as in the job's `segments`; for `progress`, an object with the job's `progress` and `estimate`.
- `GET /oml/v0/jobs` lists this grant's jobs.
- `POST /oml/v0/jobs/{id}/cancel` stops the job: queued segments become `skipped`, and a running segment stops as soon as the model allows.
- The **user** can pause, resume or cancel any job on the host. Apps can't override that.

### 5.2.4 Results and retention

- `GET /oml/v0/jobs/{id}/segments/{key}` returns the segment's result: audio in the requested format, the JSON response for `chat` or `transcription`, or the image.
- Only a `done` segment has a result. For a segment in any other state, or a `key` the job doesn't have, the host answers `job_not_found`. The job (§5.2.2) tells the app why there is no result.
- `DELETE /oml/v0/jobs/{id}` cancels the job if needed and deletes its results.
- A host keeps results for **at least the retention period it states** in `GET /oml/v0/host` (`job_result_retention_seconds`), which MUST be at least 24 hours, counted from when the job ends. After that it MAY delete them.
- An app learns that a job has ended by listening to its events while connected, by polling, or, if it has the wake hook, from a wake-up (§5.5).

## 5.3 Queue feedback

`GET /oml/v0/queue` returns this app's own queued and running work, never other apps' or the host user's:

```json
{
  "items": [
    { "kind": "request", "id": "req_9c1", "position": 2, "estimated_wait_ms": 8000, "basis": "measured" },
    { "kind": "job", "id": "job_01J…", "position": 5, "estimated_wait_ms": null, "basis": null, "paused_reason": "scheduled" }
  ],
  "host_state": "busy"
}
```

- `position` is how many units of work the host expects to run before this one. It MAY change in either direction (for example when the host's own user starts something).
- `host_state` is `idle`, `busy` or `paused`. `paused_reason` takes the same values as for jobs (§5.2.2).
- A host MAY round positions and estimates, so that they reveal less about when the host's own user is active ([06-security-and-privacy.md §6.7](06-security-and-privacy.md#67-resources-and-side-channels)).
- The same feedback can come during a streamed request as SSE comments ([04-api.md §4.4](04-api.md#44-streaming)).

## 5.4 Per-app limits

The user sets limits per app at pairing and can change them later. A host MUST enforce, at least:

| Limit | Meaning |
|---|---|
| `requests_per_minute` | Short requests started per minute. |
| `max_concurrent_requests` | Short requests in flight at once. |
| `max_queued_jobs` | Jobs queued or running at once. |
| `max_job_segments`, `max_job_hours` | Size of one job. |
| `long_jobs_window` | When long jobs may run: `any_time`, `idle_only`, a daily time window in the host's local time, a list of `idle_only` and time windows (any of them), or `ask`. |
| `run_on_battery` | Whether this app's long jobs run on battery power (default `false`). |

**Asking for each job.** With `long_jobs_window` `ask`, the host accepts a job (`202`, after the checks in §5.2.1) and then asks the person on the host when it may run: now, in a window, or when the computer is idle. Until they answer, the job is `paused` with `paused_reason` `awaiting_approval`; once they choose a later time it is `scheduled`. If they refuse, the job ends `cancelled`, with `cancelled_by` `user`. An app SHOULD tell its user that the job is waiting for approval on the host, not that it is paused. How long a host lets a job wait for an answer is up to the host; it MAY cancel it in the same way. The app learns the answer from the job's state, in the `state` event (§5.2.3) and from `GET /oml/v0/jobs/{id}`: the new `paused_reason`, and, once a later time is chosen, `estimate.start_ms`.

The grant (`GET /oml/v0/grant`) shows the current values. Exceeding a limit gives:

- `requests_per_minute` or `max_concurrent_requests`: `rate_limited`, with `oml.limit` naming the limit and `retry_after_ms` where known;
- `max_queued_jobs`: `queue_full`, with `retry_after_ms` where known;
- `max_job_segments` or `max_job_hours`: `outside_grant`, with `oml.limit` naming the limit and `param` `segments`, for either limit. A job over these limits can never run as it is, so a later retry doesn't help: the app must make the job smaller, or ask its user to change the limit.

## 5.5 Waking an app (optional)

A phone app is often not running when a long job ends. The **wake hook** lets a host tell it, without the host ever talking to a phone platform's push service. It is optional for hosts and apps; an app without it polls or listens while connected (§5.2.4).

**Who is involved.** The app's developer runs a **wake server** that holds the app's push credentials. The host sends the wake server a request; the wake server sends the device a silent push; the app wakes, connects to the host as usual and reads its jobs (`GET /oml/v0/jobs`). OML needs no central service.

**Setting it up.**

- The app asks for the hook in its manifest, with the wake server's URL ([03-manifest.md §3.7](03-manifest.md#37-the-wake-hook)). The person turns it on or leaves it off at approval; it is off unless they turn it on. The grant's `wake` shows whether it is on.
- Once it is on, the app sets or replaces its token with `PUT /oml/v0/grant/wake`:

  ```json
  { "token": "wk_Qm9vdGgtc3RyZWV0LXRva2VuLWV4YW1wbGU" }
  ```

  and removes it with `DELETE /oml/v0/grant/wake`. Both answer `204`. Without the hook in the grant, both are `outside_grant`, with `param` `wake`.
- **The app** chooses the token. It MUST hold at least 128 random bits and MUST be unique to this grant. It lets the wake server find the device, and says nothing about the host or the person.
- **The host** checks only its form: 22 to 128 characters from `A-Z a-z 0-9 _ -`. A token of another form is `invalid_request`. The host can't check how random it is.
- **The token is a bearer value with no expiry.** Whoever holds it can ask the wake server to wake that device, until the app replaces or removes it. An app SHOULD set a new token after each wake-up it receives, and a wake server SHOULD rate-limit wake-ups per token.
- A job asks for a wake-up with `options.wake: true` (§5.2.1). Until the app has set a token, nothing is sent.

**What a wake-up contains.** The host sends `POST` to the wake server's URL with exactly this body, `Content-Type: application/json`:

```json
{ "oml_wake": 1, "token": "wk_Qm9vdGgtc3RyZWV0LXRva2VuLWV4YW1wbGU" }
```

No job id, no status, no title, no counts and no content. The app learns everything from the host once connected.

**When a host sends one.** When a job that asked for it ends (`completed`, `failed` or `cancelled`), or moves to `paused` with `paused_reason` `awaiting_approval` (§5.4). Never while the app is connected and listening to that job's events. A host:

- MAY delay a wake-up by up to 5 minutes, and SHOULD join wake-ups for the same grant that fall in that time into one, so that the timing reveals less about when the host is busy;
- MUST send at most one wake-up per grant per minute;
- MUST send nothing after the grant is revoked or ended, or after the person turns the hook off, and MUST delete the token then.

**Sending it safely.** The request goes to a URL an app supplied, so a host treats it like any request to an outside address:

- `https` only, with the certificate checked; no redirects followed;
- the URL's host MUST resolve only to public addresses, never to loopback, private, unique local or link-local addresses or the host's own, checked when connecting, so that the hook can't be used to reach devices on the person's network;
- the fixed body above, a short timeout, at most 3 attempts with backoff, and the response body ignored;
- through the same proxy the host uses for its other outbound requests, if the person set one. The host still checks the address before sending: it resolves the URL's host itself and MUST NOT send if any address is not public, or if the URL's host is an address that is not public. The proxy makes the final connection, so a person who sets a proxy trusts it, as for their other requests, not to connect elsewhere.

**What it costs privacy.** The wake server learns the host's public address and roughly when work for the app changed state, never what the work was ([06-security-and-privacy.md §6.8](06-security-and-privacy.md#68-network-exposure-and-tracking)). That is why the hook is optional, off by default, shown at approval, and delayed and joined as above.
